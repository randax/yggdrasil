//! The local Shard cache and artifact retrieval.

mod errors;
mod eviction;
mod fts;
mod graph;
mod manifest;

pub use errors::{
    CacheArtifactTooLarge, CacheCapacityUnavailable, RevisionMissing, SchemaOutdated,
};

use std::sync::Arc;

use anyhow::Context;
use futures::StreamExt;
use object_store::{ObjectStore, ObjectStoreExt};
use sha2::{Digest, Sha256};

use crate::cache::{self, CacheCapacity, CacheKey, DiskLru, Flights, MemoryLru, Pins};
use crate::digest::digest_file;
use crate::manifest::Manifest;
use crate::metrics::{self, Metrics};
use errors::SegmentNeedsManifestRefresh;
use eviction::remove_eviction_paths;

/// The query side's local Shard tier (RFC 0001 §6): graph segments are
/// materialized once into `dir` under their checksum and reused for
/// every later query, so warm queries never touch object storage.
///
/// Segments are immutable by checksum. Manifests normally stay cached by
/// key, but same-revision repair may replace one; a missing or mismatched
/// cold, not-yet-process-verified segment evicts the cached manifest and
/// retries once against storage.
/// Pointer swaps are picked up because the *caller* resolves the current
/// revision per query and only then asks this cache.
pub struct ShardCache {
    store: Arc<dyn ObjectStore>,
    dir: std::path::PathBuf,
    /// Manifests by manifest key. A std (not tokio) Mutex: these locks
    /// only ever guard map lookups and inserts, never I/O or `.await`.
    manifests: Arc<std::sync::Mutex<MemoryLru<String, Arc<Manifest>>>>,
    /// Checksums whose on-disk file this process has already verified.
    verified: Arc<std::sync::Mutex<std::collections::HashSet<CacheKey>>>,
    lru: Arc<std::sync::Mutex<DiskLru>>,
    flights: Arc<Flights>,
    pins: Arc<Pins>,
    maintenance: Arc<tokio::sync::Mutex<()>>,
    capacity: CacheCapacity,
    metrics: Metrics,
}

impl ShardCache {
    pub fn new(store: Arc<dyn ObjectStore>, dir: impl Into<std::path::PathBuf>) -> Self {
        Self::with_capacity(store, dir, CacheCapacity::DEFAULT)
    }

    /// Build a cache with an explicit non-zero on-disk byte capacity.
    pub fn with_capacity(
        store: Arc<dyn ObjectStore>,
        dir: impl Into<std::path::PathBuf>,
        capacity: CacheCapacity,
    ) -> Self {
        Self::with_metrics_and_capacity(store, dir, Metrics::unregistered(), capacity)
    }

    /// Build a cache using the supplied hit, miss, and eviction collectors.
    pub fn with_metrics(
        store: Arc<dyn ObjectStore>,
        dir: impl Into<std::path::PathBuf>,
        metrics: Metrics,
    ) -> Self {
        Self::with_metrics_and_capacity(store, dir, metrics, CacheCapacity::DEFAULT)
    }

    /// Build a metrics-instrumented cache with an explicit byte capacity.
    pub fn with_metrics_and_capacity(
        store: Arc<dyn ObjectStore>,
        dir: impl Into<std::path::PathBuf>,
        metrics: Metrics,
        capacity: CacheCapacity,
    ) -> Self {
        let dir = dir.into();
        let (mut lru, startup_evictions, stale_paths) = DiskLru::scan(&dir, capacity);
        for (path, artifact) in stale_paths {
            if let Err(error) = cache::remove_cached_path(&path) {
                let remaining = error.remaining_path().to_path_buf();
                let bytes =
                    cache::measure_paths(std::slice::from_ref(&remaining)).unwrap_or(u64::MAX);
                lru.track_stale(remaining, bytes, artifact);
            }
        }
        for mut eviction in startup_evictions {
            let removed = remove_eviction_paths(&mut eviction).is_ok();
            if removed {
                metrics.capacity_eviction(eviction.key.artifact);
            } else {
                lru.restore_failed_eviction(eviction);
            }
        }
        Self {
            store,
            dir,
            manifests: Arc::new(std::sync::Mutex::new(MemoryLru::new(
                capacity.manifest_entries(),
            ))),
            verified: Default::default(),
            lru: Arc::new(std::sync::Mutex::new(lru)),
            flights: Default::default(),
            pins: Default::default(),
            maintenance: Arc::new(tokio::sync::Mutex::new(())),
            capacity,
            metrics,
        }
    }
}

impl ShardCache {
    /// Process verification is only a hashing shortcut. The filesystem
    /// remains authoritative because operators and external cleaners may
    /// remove cache files while the server is running.
    async fn is_verified(
        &self,
        key: &CacheKey,
        required_path: &std::path::Path,
    ) -> anyhow::Result<bool> {
        let remembered = self
            .verified
            .lock()
            .expect("shard cache lock poisoned")
            .contains(key);
        if !remembered {
            return Ok(false);
        }
        match tokio::fs::try_exists(required_path).await {
            Ok(true) => {
                self.lru
                    .lock()
                    .expect("shard cache lock poisoned")
                    .touch(key);
                Ok(true)
            }
            Ok(false) => {
                self.forget_verified(key);
                Ok(false)
            }
            Err(error) => Err(error).context("checking a verified Shard-cache artifact"),
        }
    }

    fn forget_verified(&self, key: &CacheKey) {
        self.verified
            .lock()
            .expect("shard cache lock poisoned")
            .remove(key);
    }
}

impl ShardCache {
    /// Ensure the content-addressed cache file `local` holds the bytes
    /// whose sha256 is `sha`, fetching `object_key` from storage and
    /// verifying it whenever the local copy is absent or no longer matches.
    /// A segment storage no longer holds surfaces as [`RevisionMissing`].
    /// Fetch chunks are hashed and written directly to a staging file. The
    /// per-checksum single-flight normally leaves one writer; the atomic
    /// rename and destination verification remain the final correctness
    /// fence across processes.
    async fn fetch_verify_into(
        &self,
        revision: &str,
        sha: &str,
        local: &std::path::Path,
        object_key: String,
        artifact: metrics::Artifact,
    ) -> anyhow::Result<()> {
        let what = artifact.description();
        let on_disk = match digest_file(local).await {
            Ok(digest) => {
                if digest == sha {
                    self.metrics.hit(artifact);
                    true
                } else {
                    self.metrics.miss(artifact);
                    self.metrics.eviction(artifact);
                    false
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.metrics.miss(artifact);
                false
            }
            Err(e) => return Err(e).with_context(|| format!("reading the cached {what}")),
        };
        if on_disk {
            return Ok(());
        }
        let fetched = match self.store.get(&object_key.as_str().into()).await {
            Ok(get) => get,
            // A manifest without its segment: the revision is being (or
            // was partially) GC'd — gone for the caller's purposes, same
            // as a missing manifest.
            Err(object_store::Error::NotFound { .. }) => {
                return Err(anyhow::Error::new(SegmentNeedsManifestRefresh {
                    revision: revision.to_string(),
                    message: format!("the {what} for {revision} is missing from object storage"),
                    missing: true,
                }));
            }
            Err(e) => return Err(e).with_context(|| format!("fetching the {what}")),
        };
        tokio::fs::create_dir_all(&self.dir)
            .await
            .context("creating the shard cache directory")?;
        // Write-then-rename so a crash mid-write leaves a stray temp file,
        // never a checksum-named file with wrong contents. The temp name
        // is unique per attempt — pid alone would let two tasks racing the
        // same cold revision share (and tear) one staging file.
        static ATTEMPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let file_name = local
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("segment");
        let tmp = self.dir.join(format!(
            "{file_name}.tmp-{}-{}",
            std::process::id(),
            ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut cleanup = cache::CleanupPath::new(tmp.clone());
        let staged = async {
            use tokio::io::AsyncWriteExt;

            let mut file = tokio::fs::File::create(&tmp)
                .await
                .with_context(|| format!("staging the {what} into the cache"))?;
            let mut digest = Sha256::new();
            let mut stream = fetched.into_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.with_context(|| format!("fetching the {what}"))?;
                digest.update(&chunk);
                file.write_all(&chunk)
                    .await
                    .with_context(|| format!("staging the {what} into the cache"))?;
            }
            file.flush()
                .await
                .with_context(|| format!("staging the {what} into the cache"))?;
            drop(file);
            Ok::<String, anyhow::Error>(hex::encode(digest.finalize()))
        }
        .await;
        let digest = match staged {
            Ok(digest) => digest,
            Err(error) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(error);
            }
        };
        if digest != sha {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(anyhow::Error::new(SegmentNeedsManifestRefresh {
                revision: revision.to_string(),
                message: format!(
                    "the {what} for {revision} does not match its manifest \
                     (manifest says sha256 {sha}, storage holds {digest}); refusing to serve it"
                ),
                missing: false,
            }));
        }
        if let Err(e) = tokio::fs::rename(&tmp, local).await {
            // On platforms where rename cannot replace (Windows), the
            // loser of a cold-fetch race lands here with the winner's
            // identical, verified bytes already committed. That is only
            // success if the destination actually holds the expected
            // bytes — a stale mismatched file (the very thing this fetch
            // replaces) must not be blessed by a failed rename.
            let committed = match digest_file(local).await {
                Ok(digest) => digest == sha,
                Err(_) => false,
            };
            let _ = tokio::fs::remove_file(&tmp).await;
            if !committed {
                return Err(e).with_context(|| format!("committing the {what} into the cache"));
            }
        } else {
            cleanup.disarm();
        }
        Ok(())
    }
}

fn checksum_from_cache_path(path: &std::path::Path, suffix: &str) -> anyhow::Result<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(suffix))
        .filter(|sha| sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_string)
        .context("a materialized Shard-cache path is not content-addressed")
}

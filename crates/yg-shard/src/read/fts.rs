//! Fetching, verifying, unpacking, and pinning cached full-text segments.

use anyhow::Context;

use super::errors::{CacheCapacityUnavailable, SegmentNeedsManifestRefresh, public_segment_error};
use super::manifest::checked_segment_sha;
use super::{ShardCache, checksum_from_cache_path};
use crate::cache::{self, CacheKey, LeasedPath};
use crate::fts::{self, FTS_SEGMENT_FILE};
use crate::manifest::fts_segment_key;
use crate::metrics;

#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
struct FtsUnpackTestSeam {
    repo_id: i64,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[cfg(test)]
static FTS_UNPACK_TEST_SEAM: std::sync::Mutex<Option<Arc<FtsUnpackTestSeam>>> =
    std::sync::Mutex::new(None);

impl ShardCache {
    /// Local path of the unpacked full-text segment directory for a
    /// revision — the tantivy index the `search` Verb opens. Like
    /// [`Self::graph_path`], the packed artifact is fetched only when the
    /// local tier can't answer and is verified against its manifest
    /// checksum before use; here it is additionally unpacked into a
    /// checksum-named directory, derived fresh from the verified archive.
    ///
    /// A revision that was never published (or has been GC'd) fails with
    /// [`crate::RevisionMissing`].
    pub async fn fts_path(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<std::path::PathBuf> {
        match self.fts_path_once(repo_id, revision).await {
            Err(error)
                if error
                    .downcast_ref::<SegmentNeedsManifestRefresh>()
                    .is_some() =>
            {
                self.forget_manifest(repo_id, revision);
                self.fts_path_once(repo_id, revision)
                    .await
                    .map_err(public_segment_error)
            }
            result => result,
        }
    }

    /// Resolve and pin an unpacked FTS segment until its consumer opens it.
    pub async fn leased_fts_path(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<LeasedPath> {
        self.leased_fts_path_inner(repo_id, revision, true).await
    }

    /// Resolve FTS without waiting for another artifact pinned by this same
    /// operation; used when a caller already holds a graph lease.
    pub async fn leased_fts_path_without_wait(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<LeasedPath> {
        self.leased_fts_path_inner(repo_id, revision, false).await
    }

    async fn leased_fts_path_inner(
        &self,
        repo_id: i64,
        revision: &str,
        wait_for_capacity: bool,
    ) -> anyhow::Result<LeasedPath> {
        loop {
            let path = match self.fts_path(repo_id, revision).await {
                Ok(path) => path,
                Err(error)
                    if wait_for_capacity
                        && error.downcast_ref::<CacheCapacityUnavailable>().is_some() =>
                {
                    let generation = error
                        .downcast_ref::<CacheCapacityUnavailable>()
                        .expect("the capacity error was just matched")
                        .release_generation;
                    self.pins.wait_for_lease_release(generation).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let key = CacheKey {
                sha: checksum_from_cache_path(&path, ".fts")?,
                artifact: metrics::Artifact::Fts,
            };
            let lease = match self.pins.try_pin(key) {
                Ok(lease) => lease,
                Err(generation) => {
                    self.pins.wait_for_eviction(generation).await;
                    continue;
                }
            };
            if tokio::fs::try_exists(&path)
                .await
                .context("checking a leased fts segment")?
            {
                return Ok(LeasedPath { path, lease });
            }
            drop(lease);
        }
    }

    async fn fts_path_once(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<std::path::PathBuf> {
        let manifest = self.manifest(repo_id, revision).await?;
        let sha = checked_segment_sha(&manifest, revision, FTS_SEGMENT_FILE)?;
        let archive_path = self.dir.join(format!("{sha}.tar"));
        let unpacked = self.dir.join(format!("{sha}.fts"));
        let key = CacheKey {
            sha: sha.clone(),
            artifact: metrics::Artifact::Fts,
        };

        // Warm: this process already verified the archive and unpacked it.
        if self.is_verified(&key, &archive_path).await?
            && tokio::fs::try_exists(&unpacked)
                .await
                .context("checking the unpacked fts segment")?
        {
            self.metrics.hit(metrics::Artifact::Fts);
            return Ok(unpacked);
        }
        let task_cache = self.detached_task_handle();
        let task_revision = revision.to_string();
        tokio::spawn(async move {
            task_cache
                .materialize_fts(repo_id, task_revision, sha, key, archive_path, unpacked)
                .await
        })
        .await
        .context("FTS materialization task panicked")?
    }

    /// Own all work after the first possible cache-file commit. The caller
    /// awaits this detached task, so dropping a cold request cannot strand a
    /// committed archive or unpacked directory outside LRU accounting.
    async fn materialize_fts(
        &self,
        repo_id: i64,
        revision: String,
        sha: String,
        key: CacheKey,
        archive_path: std::path::PathBuf,
        unpacked: std::path::PathBuf,
    ) -> anyhow::Result<std::path::PathBuf> {
        let gate = self.flights.gate(&sha);
        let _flight = gate.lock().await;
        if self.is_verified(&key, &archive_path).await?
            && tokio::fs::try_exists(&unpacked)
                .await
                .context("checking the unpacked fts segment")?
        {
            self.metrics.hit(metrics::Artifact::Fts);
            return Ok(unpacked);
        }

        // The packed archive, fetched and checksum-verified through the
        // shared dance. The unpacked directory is content-addressed by the
        // same sha (it is only ever created by an atomic rename of a
        // fully-unpacked temp dir), so an existing one is by definition the
        // correct content — there is nothing to invalidate on a refetch,
        // and deleting it would yank it out from under a concurrent reader.
        self.fetch_verify_into(
            &revision,
            &sha,
            &archive_path,
            fts_segment_key(repo_id, &revision),
            metrics::Artifact::Fts,
        )
        .await?;

        #[cfg(test)]
        let unpack_test_seam = {
            FTS_UNPACK_TEST_SEAM
                .lock()
                .expect("FTS unpack test seam lock poisoned")
                .clone()
        };
        #[cfg(test)]
        if let Some(seam) = unpack_test_seam.filter(|seam| seam.repo_id == repo_id) {
            seam.entered.notify_one();
            seam.release.notified().await;
        }

        // Unpack the verified archive into its directory if absent.
        let unpack_result = match tokio::fs::try_exists(&unpacked)
            .await
            .context("checking the unpacked fts segment")
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                let dir_root = self.dir.clone();
                let target = unpacked.clone();
                let sha_for_tmp = sha.clone();
                let archive = archive_path.clone();
                // Untarring is blocking fs work; keep it off the runtime threads.
                tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                    static ATTEMPT: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    let tmp = dir_root.join(format!(
                        "{sha_for_tmp}.fts.tmp-{}-{}",
                        std::process::id(),
                        ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    ));
                    let mut cleanup = cache::CleanupPath::new(tmp.clone());
                    // A previous crashed unpack may have left this temp dir.
                    let _ = std::fs::remove_dir_all(&tmp);
                    // Clean the temp dir on any failure (a partial unpack, a
                    // rename race) so a failed attempt never leaks it.
                    let unpack_and_commit = || -> anyhow::Result<()> {
                        fts::unpack_fts_file(&archive, &tmp)?;
                        match std::fs::rename(&tmp, &target) {
                            Ok(()) => Ok(()),
                            // Another task unpacked the same revision first —
                            // its directory is the complete one; ours is
                            // redundant.
                            Err(_) if target.exists() => Ok(()),
                            Err(e) => {
                                Err(e).context("committing the unpacked fts segment into the cache")
                            }
                        }
                    };
                    let result = unpack_and_commit();
                    if result.is_err() || tmp.exists() {
                        let _ = std::fs::remove_dir_all(&tmp);
                    } else {
                        cleanup.disarm();
                    }
                    result
                })
                .await
                .context("fts segment unpack task panicked")
                .and_then(|result| result)
            }
            Err(error) => Err(error),
        };

        let mut committed_paths = vec![archive_path];
        if unpacked.is_dir() {
            committed_paths.push(unpacked.clone());
        }
        self.record_verified(key, committed_paths).await?;
        unpack_result?;
        Ok(unpacked)
    }

    fn detached_task_handle(&self) -> Self {
        Self {
            store: self.store.clone(),
            dir: self.dir.clone(),
            manifests: self.manifests.clone(),
            verified: self.verified.clone(),
            lru: self.lru.clone(),
            flights: self.flights.clone(),
            pins: self.pins.clone(),
            maintenance: self.maintenance.clone(),
            capacity: self.capacity,
            metrics: self.metrics.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fts::SearchDoc;
    use crate::graph::{Graph, Node, NodeKind, SYNTACTIC_PASS};
    use crate::manifest::{
        Counts, Manifest, SCHEMA_VERSION, Segment, manifest_key, syntactic_revision,
    };
    use crate::publish::write_shard;
    use object_store::ObjectStoreExt;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    fn test_commit(digit: char) -> yg_oid::ObjectId {
        yg_oid::ObjectId::try_from(digit.to_string().repeat(40)).unwrap()
    }

    #[tokio::test]
    async fn cancelled_fts_unpack_finishes_accounting_committed_paths() {
        let store = Arc::new(object_store::memory::InMemory::new());
        let published = write_shard(
            store.clone().as_ref(),
            71,
            &test_commit('c'),
            Graph {
                nodes: vec![Node::file("cancelled.rs")],
                edges: Vec::new(),
            },
            vec![SearchDoc {
                node_id: "file:cancelled.rs".into(),
                kind: NodeKind::File,
                name: Some("cancelled.rs".into()),
                path: Some("cancelled.rs".into()),
                content: "fn materialize_even_if_the_request_goes_away() {}".into(),
            }],
        )
        .await
        .expect("publish cancellation fixture");
        let directory = tempfile::tempdir().expect("cache directory");
        let cache = Arc::new(ShardCache::new(store, directory.path()));
        let seam = Arc::new(FtsUnpackTestSeam {
            repo_id: 71,
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        *FTS_UNPACK_TEST_SEAM
            .lock()
            .expect("FTS unpack test seam lock poisoned") = Some(seam.clone());

        let task_cache = cache.clone();
        let revision = published.revision;
        let request = tokio::spawn(async move { task_cache.fts_path(71, revision.as_str()).await });
        seam.entered.notified().await;
        let archive = std::fs::read_dir(directory.path())
            .expect("read cache directory")
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|extension| extension == "tar"))
            .expect("the archive is committed before unpack begins");
        let sha = checksum_from_cache_path(&archive, ".tar").expect("content-addressed archive");

        request.abort();
        let _ = request.await;
        *FTS_UNPACK_TEST_SEAM
            .lock()
            .expect("FTS unpack test seam lock poisoned") = None;
        seam.release.notify_one();

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let accounted = cache
                    .verified
                    .lock()
                    .expect("shard cache lock poisoned")
                    .contains(&CacheKey {
                        sha: sha.clone(),
                        artifact: metrics::Artifact::Fts,
                    });
                let removed = !archive.exists();
                if accounted || removed {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("detached FTS materialization must finish accounting or cleanup");

        if archive.exists() {
            assert!(
                directory.path().join(format!("{sha}.fts")).is_dir(),
                "an accounted successful materialization includes the unpacked index"
            );
        }
    }

    #[tokio::test]
    async fn failed_fts_unpack_accounts_the_committed_archive() {
        let store = Arc::new(object_store::memory::InMemory::new());
        let repo_id = 72;
        let commit = test_commit('f');
        let revision = syntactic_revision(&commit);
        let invalid_archive = b"checksum-valid bytes that are not a tar archive".to_vec();
        let sha = hex::encode(Sha256::digest(&invalid_archive));
        let manifest = Manifest {
            schema_version: SCHEMA_VERSION,
            commit,
            pass: SYNTACTIC_PASS.into(),
            counts: Counts { nodes: 0, edges: 0 },
            segments: BTreeMap::from([(
                FTS_SEGMENT_FILE.into(),
                Segment {
                    sha256: sha.clone(),
                    bytes: invalid_archive.len() as u64,
                },
            )]),
        };
        store
            .put(
                &fts_segment_key(repo_id, revision.as_str()).into(),
                invalid_archive.into(),
            )
            .await
            .expect("put invalid FTS fixture");
        store
            .put(
                &manifest_key(repo_id, revision.as_str()).into(),
                serde_json::to_vec(&manifest)
                    .expect("serialize manifest")
                    .into(),
            )
            .await
            .expect("put manifest fixture");

        let directory = tempfile::tempdir().expect("cache directory");
        let cache = ShardCache::new(store, directory.path());
        cache
            .fts_path(repo_id, revision.as_str())
            .await
            .expect_err("an invalid tar cannot materialize an FTS index");

        let archive = directory.path().join(format!("{sha}.tar"));
        assert!(archive.is_file(), "the committed archive remains on disk");
        assert!(
            cache
                .verified
                .lock()
                .expect("shard cache lock poisoned")
                .contains(&CacheKey {
                    sha: sha.clone(),
                    artifact: metrics::Artifact::Fts,
                }),
            "the failed materialization's committed archive is LRU-accounted"
        );
        assert!(!directory.path().join(format!("{sha}.fts")).exists());
        assert!(
            std::fs::read_dir(directory.path())
                .expect("read cache directory")
                .flatten()
                .all(|entry| !entry.file_name().to_string_lossy().contains(".fts.tmp-")),
            "failed unpack staging is removed"
        );
    }
}

//! Shard cache eviction and artifact accounting.

use std::sync::Arc;

use anyhow::Context;

use super::ShardCache;
use super::errors::{CacheArtifactTooLarge, CacheCapacityUnavailable};
use crate::cache::{self, CacheCapacity, CacheKey, DiskLru, MemoryLru, Pins};
use crate::manifest::Manifest;
use crate::metrics::Metrics;

impl ShardCache {
    pub(super) async fn record_verified(
        &self,
        key: CacheKey,
        paths: Vec<std::path::PathBuf>,
    ) -> anyhow::Result<()> {
        let maintenance = self.maintenance.clone();
        let context = CommitContext {
            lru: self.lru.clone(),
            verified: self.verified.clone(),
            manifests: self.manifests.clone(),
            pins: self.pins.clone(),
            metrics: self.metrics.clone(),
            capacity: self.capacity,
        };
        tokio::spawn(async move {
            let maintenance = maintenance.lock_owned().await;
            tokio::task::spawn_blocking(move || {
                let _maintenance = maintenance;
                let artifact_bytes =
                    cache::measure_paths(&paths).context("measuring a Shard-cache artifact")?;
                commit_record(&context, key, paths, artifact_bytes)
            })
            .await
            .context("Shard-cache commit task panicked")?
        })
        .await
        .context("Shard-cache record task panicked")?
    }
}

struct EvictionMarker {
    pins: Arc<Pins>,
    key: CacheKey,
}

impl EvictionMarker {
    fn begin(pins: Arc<Pins>, key: &CacheKey) -> Option<Self> {
        pins.begin_eviction(key).then(|| Self {
            pins,
            key: key.clone(),
        })
    }
}

impl Drop for EvictionMarker {
    fn drop(&mut self) {
        self.pins.finish_eviction(&self.key);
    }
}

struct CommitContext {
    lru: Arc<std::sync::Mutex<DiskLru>>,
    verified: Arc<std::sync::Mutex<std::collections::HashSet<CacheKey>>>,
    manifests: Arc<std::sync::Mutex<MemoryLru<String, Arc<Manifest>>>>,
    pins: Arc<Pins>,
    metrics: Metrics,
    capacity: CacheCapacity,
}

fn commit_record(
    context: &CommitContext,
    key: CacheKey,
    paths: Vec<std::path::PathBuf>,
    artifact_bytes: u64,
) -> anyhow::Result<()> {
    if artifact_bytes > context.capacity.bytes() {
        let eviction = cache::Evicted::new(key, paths, artifact_bytes);
        remove_eviction(
            &context.lru,
            &context.verified,
            &context.manifests,
            &context.pins,
            &context.metrics,
            eviction,
        )?;
        return Err(anyhow::Error::new(CacheArtifactTooLarge {
            artifact_bytes,
            capacity: context.capacity,
        }));
    }

    let (pinned, release_generation) = context.pins.pinned();
    let evictions = context
        .lru
        .lock()
        .expect("shard cache lock poisoned")
        .record(key.clone(), paths, artifact_bytes, &pinned);
    let evicted_current = evictions.iter().any(|eviction| eviction.key == key);
    let mut capacity_unavailable = false;
    let mut first_error = None;

    for eviction in evictions {
        let Some(_marker) = EvictionMarker::begin(context.pins.clone(), &eviction.key) else {
            context
                .lru
                .lock()
                .expect("shard cache lock poisoned")
                .restore(eviction);
            capacity_unavailable = true;
            continue;
        };
        if let Err(error) = remove_marked_eviction(
            &context.lru,
            &context.verified,
            &context.manifests,
            &context.metrics,
            eviction,
        ) {
            first_error.get_or_insert(error);
        }
    }

    if first_error.is_some() || capacity_unavailable {
        if let Some(current) = context
            .lru
            .lock()
            .expect("shard cache lock poisoned")
            .take(&key)
            && let Err(error) = remove_eviction(
                &context.lru,
                &context.verified,
                &context.manifests,
                &context.pins,
                &context.metrics,
                current,
            )
        {
            first_error.get_or_insert(error);
        }
        if let Some(error) = first_error {
            return Err(error.context("evicting a capacity-limited Shard-cache artifact"));
        }
        return Err(anyhow::Error::new(CacheCapacityUnavailable {
            artifact_bytes,
            capacity: context.capacity,
            release_generation,
        }));
    }

    if evicted_current {
        return Err(anyhow::Error::new(CacheCapacityUnavailable {
            artifact_bytes,
            capacity: context.capacity,
            release_generation,
        }));
    }
    context
        .verified
        .lock()
        .expect("shard cache lock poisoned")
        .insert(key);
    Ok(())
}

fn remove_eviction(
    lru: &std::sync::Mutex<DiskLru>,
    verified: &std::sync::Mutex<std::collections::HashSet<CacheKey>>,
    manifests: &std::sync::Mutex<MemoryLru<String, Arc<Manifest>>>,
    pins: &Arc<Pins>,
    metrics: &Metrics,
    eviction: cache::Evicted,
) -> anyhow::Result<()> {
    let Some(_marker) = EvictionMarker::begin(pins.clone(), &eviction.key) else {
        lru.lock()
            .expect("shard cache lock poisoned")
            .restore(eviction);
        anyhow::bail!("a Shard-cache artifact became pinned while it was being evicted");
    };
    remove_marked_eviction(lru, verified, manifests, metrics, eviction)
}

fn remove_marked_eviction(
    lru: &std::sync::Mutex<DiskLru>,
    verified: &std::sync::Mutex<std::collections::HashSet<CacheKey>>,
    manifests: &std::sync::Mutex<MemoryLru<String, Arc<Manifest>>>,
    metrics: &Metrics,
    mut eviction: cache::Evicted,
) -> anyhow::Result<()> {
    let removal = remove_eviction_paths(&mut eviction);
    verified
        .lock()
        .expect("shard cache lock poisoned")
        .remove(&eviction.key);
    manifests
        .lock()
        .expect("shard cache lock poisoned")
        .retain(|_, manifest| {
            !manifest
                .segments
                .values()
                .any(|segment| segment.sha256 == eviction.key.sha)
        });
    if let Err(error) = removal {
        lru.lock()
            .expect("shard cache lock poisoned")
            .restore_failed_eviction(eviction);
        return Err(error);
    }
    if eviction.displaced_cached_entry() {
        metrics.capacity_eviction(eviction.key.artifact);
    }
    Ok(())
}

pub(super) fn remove_eviction_paths(eviction: &mut cache::Evicted) -> anyhow::Result<()> {
    let mut first_error = None;
    for path in &mut eviction.paths {
        if let Err(error) = cache::remove_cached_path(path) {
            *path = error.remaining_path().to_path_buf();
            first_error.get_or_insert(error);
        }
    }
    match first_error {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

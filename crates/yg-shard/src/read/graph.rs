//! Fetching, verifying, and pinning cached graph segments.

use anyhow::Context;

use super::errors::{CacheCapacityUnavailable, SegmentNeedsManifestRefresh, public_segment_error};
use super::manifest::checked_segment_sha;
use super::{ShardCache, checksum_from_cache_path};
use crate::cache::{CacheKey, LeasedPath};
use crate::manifest::{GRAPH_SEGMENT_FILE, graph_segment_key};
use crate::metrics;

impl ShardCache {
    /// Local path of the verified graph segment for a revision, fetching
    /// from object storage only when the local tier can't answer: a warm
    /// revision costs no storage round-trips at all, and a cached file
    /// whose checksum no longer matches its name is refetched, not
    /// trusted.
    ///
    /// A revision that was never published (or has been GC'd) fails
    /// with [`crate::RevisionMissing`].
    pub async fn graph_path(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<std::path::PathBuf> {
        match self.graph_path_once(repo_id, revision).await {
            Err(error)
                if error
                    .downcast_ref::<SegmentNeedsManifestRefresh>()
                    .is_some() =>
            {
                self.forget_manifest(repo_id, revision);
                self.graph_path_once(repo_id, revision)
                    .await
                    .map_err(public_segment_error)
            }
            result => result,
        }
    }

    /// Resolve and pin a graph segment until its consumer has opened it.
    pub async fn leased_graph_path(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<LeasedPath> {
        loop {
            let path = match self.graph_path(repo_id, revision).await {
                Ok(path) => path,
                Err(error) if error.downcast_ref::<CacheCapacityUnavailable>().is_some() => {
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
                sha: checksum_from_cache_path(&path, ".sqlite")?,
                artifact: metrics::Artifact::Graph,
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
                .context("checking a leased graph segment")?
            {
                return Ok(LeasedPath { path, lease });
            }
            drop(lease);
        }
    }

    async fn graph_path_once(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<std::path::PathBuf> {
        let manifest = self.manifest(repo_id, revision).await?;
        let sha = checked_segment_sha(&manifest, revision, GRAPH_SEGMENT_FILE)?;
        let path = self.dir.join(format!("{sha}.sqlite"));
        let key = CacheKey {
            sha: sha.clone(),
            artifact: metrics::Artifact::Graph,
        };
        if self.is_verified(&key, &path).await? {
            self.metrics.hit(metrics::Artifact::Graph);
            return Ok(path);
        }
        let gate = self.flights.gate(&sha);
        let _flight = gate.lock().await;
        if self.is_verified(&key, &path).await? {
            self.metrics.hit(metrics::Artifact::Graph);
            return Ok(path);
        }
        self.fetch_verify_into(
            revision,
            &sha,
            &path,
            graph_segment_key(repo_id, revision),
            metrics::Artifact::Graph,
        )
        .await?;
        self.record_verified(key, vec![path.clone()]).await?;
        Ok(path)
    }
}

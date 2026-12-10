//! Fetching, validating, and caching Shard manifests.

use std::sync::Arc;

use anyhow::Context;
use object_store::ObjectStoreExt;

use super::ShardCache;
use super::errors::{RevisionMissing, SchemaOutdated};
use crate::manifest::{Manifest, SCHEMA_VERSION, manifest_key};
use crate::metrics;

impl ShardCache {
    pub(super) fn forget_manifest(&self, repo_id: i64, revision: &str) {
        self.manifests
            .lock()
            .expect("shard cache lock poisoned")
            .remove(&manifest_key(repo_id, revision));
    }

    /// A revision's manifest, normally fetched once per process. A
    /// same-revision repair can replace it, so segment retrieval evicts
    /// and refetches this entry once when stored bytes are missing or no
    /// longer match. Fetched manifests get the same fail-closed scrutiny
    /// as [`crate::published_shard`]:
    /// the revision id asserts (commit, pass, schema), and a manifest
    /// that disagrees — bucket aliasing across deployments, a manual
    /// repair gone wrong — must not be served as this revision.
    ///
    /// A manifest from another schema version is refused with a typed
    /// [`SchemaOutdated`] — but only after it is cached: it honestly
    /// describes its (older) revision and is immutable, so caching it
    /// means a stale revision read during a deploy rollout costs one
    /// object-store fetch total, not one per query. The gate runs on
    /// both the cache-hit and fresh-fetch paths, so a warm entry can
    /// never smuggle an unreadable artifact past it.
    pub(super) async fn manifest(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<Arc<Manifest>> {
        let key = manifest_key(repo_id, revision);
        let cached = self
            .manifests
            .lock()
            .expect("shard cache lock poisoned")
            .get(&key);
        let manifest = match cached {
            Some(manifest) => {
                self.metrics.hit(metrics::Artifact::Manifest);
                manifest
            }
            None => {
                self.metrics.miss(metrics::Artifact::Manifest);
                self.fetch_and_cache_manifest(&key, revision).await?
            }
        };
        // Gate after the cache lookup so cache hits are screened too:
        // this binary cannot read another schema version's segment, and
        // saying so here beats the v-mismatched SQL inside the segment
        // saying it cryptically.
        if manifest.schema_version != SCHEMA_VERSION {
            return Err(anyhow::Error::new(SchemaOutdated {
                revision: revision.to_string(),
                schema_version: manifest.schema_version,
            }));
        }
        Ok(manifest)
    }

    /// Fetch a manifest from object storage, validate it agrees with its
    /// revision id, and cache it. A disagreeing manifest (corruption,
    /// bucket aliasing) is never cached — it bails. An honest manifest
    /// is cached even if its schema is outdated; the schema gate lives
    /// in [`Self::manifest`], applied to every read.
    async fn fetch_and_cache_manifest(
        &self,
        key: &str,
        revision: &str,
    ) -> anyhow::Result<Arc<Manifest>> {
        // Fetched outside the lock: a slow fetch of one revision must
        // not stall cached lookups of others. Racing duplicate fetches
        // of one immutable manifest are harmless.
        let bytes = match self.store.get(&key.into()).await {
            Ok(get) => get
                .bytes()
                .await
                .with_context(|| format!("fetching the manifest for revision {revision}"))?,
            Err(object_store::Error::NotFound { .. }) => {
                return Err(anyhow::Error::new(RevisionMissing {
                    revision: revision.to_string(),
                }));
            }
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("fetching the manifest for revision {revision}"));
            }
        };
        let manifest: Manifest =
            serde_json::from_slice(&bytes).context("parsing the fetched manifest")?;
        if manifest_disagrees_with_revision(&manifest, revision) {
            anyhow::bail!(
                "the manifest at {key} does not describe revision {revision} \
                 (it says commit {}, pass {}, schema v{}); refusing to trust it",
                manifest.commit,
                manifest.pass,
                manifest.schema_version
            );
        }
        let manifest = Arc::new(manifest);
        self.manifests
            .lock()
            .expect("shard cache lock poisoned")
            .insert(key.to_string(), manifest.clone());
        Ok(manifest)
    }
}

/// Whether a fetched manifest contradicts what its revision id asserts.
/// Checked by *recomposing* — minting the revision a manifest with these
/// fields would get and comparing — never by parsing the revision apart,
/// so the check can't drift from the minting grammar (a pass name
/// containing `-` parses ambiguously but recomposes exactly).
fn manifest_disagrees_with_revision(manifest: &Manifest, revision: &str) -> bool {
    let recomposed = format!(
        "{}-{}-v{}",
        manifest.commit, manifest.pass, manifest.schema_version
    );
    recomposed != revision
}

/// The validated sha256 of a manifest's named segment — confirmed to be a
/// checksum (64 hex chars) before it is ever joined onto a cache path, so
/// a doctored manifest (`../`, an absolute path) can't escape the cache
/// directory through the join.
pub(super) fn checked_segment_sha(
    manifest: &Manifest,
    revision: &str,
    file: &str,
) -> anyhow::Result<String> {
    let segment = manifest
        .segments
        .get(file)
        .with_context(|| format!("the manifest for {revision} records no {file} segment"))?;
    let sha = segment.sha256.clone();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!(
            "the manifest for {revision} records {sha:?} as a segment checksum, \
             which is not a sha256 digest; refusing to trust it"
        );
    }
    Ok(sha)
}

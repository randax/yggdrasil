//! Publishing, verifying, and deleting Shards in object storage.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Context;
use object_store::aws::AmazonS3Builder;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload};

use crate::digest::{digest_off_thread, sha256_hex};
use crate::fts::{FTS_SEGMENT_FILE, SearchDoc};
use crate::graph::{Graph, SYNTACTIC_PASS};
use crate::history_storage::{HistoryFactsId, write_history_facts};
use crate::manifest::{
    Counts, GRAPH_SEGMENT_FILE, Manifest, SCHEMA_VERSION, Segment, fts_segment_key,
    graph_segment_key, manifest_key, syntactic_revision,
};
use crate::write::{PreparedShard, prepare_shard, read_graph_counts};
use yg_oid::ObjectId;
use yg_revision::Revision;

/// A Shard that made it to object storage, ready to be recorded in the
/// control plane. Commit and pass aren't carried: both entry points
/// fail closed unless the manifest matches the commit the caller asked
/// about and [`SYNTACTIC_PASS`], so the caller already holds them.
#[derive(Debug, Clone)]
pub struct PublishedShard {
    pub revision: Revision,
    pub manifest_key: String,
    pub node_count: i64,
    pub edge_count: i64,
}

/// Delete every object of a superseded Shard revision — the whole
/// `shards/<repo_id>/<revision>/` prefix (manifest + segments) — when the
/// GC sweep reclaims it (issue #9). Prefix matching is path-segment
/// aware, so one revision's directory never sweeps another's. Idempotent:
/// an object already gone is success, so a sweep retried after a partial
/// delete finishes cleanly. Listing surfaces no objects for a revision
/// already fully deleted, which is also success.
pub async fn delete_shard(
    store: &dyn ObjectStore,
    repo_id: i64,
    revision: &str,
) -> anyhow::Result<()> {
    use futures::{StreamExt, TryStreamExt};
    let prefix = object_store::path::Path::from(format!("shards/{repo_id}/{revision}/"));
    let manifest = object_store::path::Path::from(manifest_key(repo_id, revision));

    delete_if_present(store, &manifest)
        .await
        .context("deleting the Shard manifest before its segments")?;
    let manifest_for_filter = manifest.clone();
    let locations = store
        .list(Some(&prefix))
        .map_err(|error| object_store::Error::Generic {
            store: "Shard object listing",
            source: Box::new(error),
        })
        .map_ok(|object| object.location)
        .try_filter(move |location| futures::future::ready(location != &manifest_for_filter))
        .boxed();
    store
        .delete_stream(locations)
        .filter_map(|deleted| async {
            match deleted {
                Ok(path) => Some(Ok(path)),
                Err(object_store::Error::NotFound { .. }) => None,
                Err(e) => Some(Err(e)),
            }
        })
        .try_for_each(|_| futures::future::ready(Ok(())))
        .await
        .with_context(|| format!("deleting Shard objects under {prefix}"))?;

    // A publisher that started before the reclaiming control-plane row
    // became visible may have recreated the manifest while segment
    // deletion was in flight. Remove it once more before the row is
    // reaped: either the racing completion is requeued, or it begins
    // after this fence and publishes a complete artifact after cleanup.
    delete_if_present(store, &manifest)
        .await
        .context("fencing a racing Shard manifest after segment deletion")?;
    Ok(())
}

async fn delete_if_present(
    store: &dyn ObjectStore,
    location: &object_store::path::Path,
) -> object_store::Result<()> {
    use object_store::ObjectStoreExt;
    match store.delete(location).await {
        Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
        Err(error) => Err(error),
    }
}

/// S3-compatible object storage holding the Shards (ADR 0005).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectStoreConfig {
    pub endpoint: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
    /// Key prefix every object lands under — empty means the bucket
    /// root. Lets deployments share a bucket, and gives each e2e test
    /// database its own key namespace so identical fixture commits can
    /// never read each other's Shards.
    pub key_prefix: String,
}

impl ObjectStoreConfig {
    pub fn connect(&self) -> anyhow::Result<Arc<dyn ObjectStore>> {
        let s3 = AmazonS3Builder::new()
            .with_endpoint(&self.endpoint)
            .with_bucket_name(&self.bucket)
            .with_access_key_id(&self.access_key)
            .with_secret_access_key(&self.secret_key)
            .with_region(&self.region)
            .with_allow_http(true)
            .build()
            .context("configuring object store client")?;
        Ok(if self.key_prefix.is_empty() {
            Arc::new(s3)
        } else {
            Arc::new(object_store::prefix::PrefixStore::new(
                s3,
                self.key_prefix.as_str(),
            ))
        })
    }
}

/// Cheap reachability check that distinguishes "bucket missing or
/// unreachable" from "bucket empty": a delimited list succeeds on an
/// empty bucket but errors when the bucket doesn't exist. Every process
/// that touches Shards probes at boot — [`ObjectStoreConfig::connect`]
/// never goes near the network, so a misconfigured endpoint otherwise
/// boots cleanly and fails every job instead.
pub async fn probe_object_store(store: &dyn ObjectStore) -> anyhow::Result<()> {
    store.list_with_delimiter(None).await?;
    Ok(())
}

/// The Shard already published for `commit` at the current schema
/// version, if any — read back from its manifest, so the returned counts
/// describe the artifact actually in storage, not whatever a fresh run
/// of the pass would produce.
///
/// Syntactic-pass only, like [`write_shard`]: M1's precise pass brings
/// its own entry points rather than a pass parameter guessed at now.
pub async fn published_shard(
    store: &dyn ObjectStore,
    repo_id: i64,
    commit: &ObjectId,
) -> anyhow::Result<Option<PublishedShard>> {
    let revision = syntactic_revision(commit);
    let manifest_key = manifest_key(repo_id, revision.as_str());
    let bytes = match store.get(&manifest_key.as_str().into()).await {
        Ok(get) => get
            .bytes()
            .await
            .context("reading the published manifest")?,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(e) => return Err(e).context("checking for an already-published Shard"),
    };
    let manifest: Manifest =
        serde_json::from_slice(&bytes).context("parsing the published manifest")?;
    // Fail closed: the revision id asserts (commit, pass, schema), and a
    // manifest that disagrees — bucket aliasing across deployments, a
    // manual repair gone wrong — must not have its contents recorded as
    // this revision's.
    if &manifest.commit != commit
        || manifest.pass != SYNTACTIC_PASS
        || manifest.schema_version != SCHEMA_VERSION
    {
        anyhow::bail!(
            "the published manifest at {manifest_key} does not describe this revision \
             (it says commit {}, pass {}, schema v{}); refusing to trust it",
            manifest.commit,
            manifest.pass,
            manifest.schema_version
        );
    }
    // Same fail-closed stance for shape: write_shard always records the
    // graph segment, so a manifest without it describes an artifact the
    // layout says cannot exist (a half-copied bucket, a manual repair).
    // Trusting it would surface as a missing segment at first read,
    // far from the cause — and the deterministic revision plus
    // create-only puts mean nothing would ever repair it.
    for required in [GRAPH_SEGMENT_FILE, FTS_SEGMENT_FILE] {
        if !manifest.segments.contains_key(required) {
            anyhow::bail!(
                "the published manifest at {manifest_key} records no {required} segment; \
                 refusing to trust it"
            );
        }
    }
    for file in manifest.segments.keys() {
        let key = object_store::path::Path::from(format!("shards/{repo_id}/{revision}/{file}"));
        match object_store::ObjectStoreExt::head(store, &key).await {
            Ok(_) => {}
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("checking published segment {file}"));
            }
        }
    }
    Ok(Some(PublishedShard {
        revision,
        manifest_key,
        node_count: manifest.counts.nodes,
        edge_count: manifest.counts.edges,
    }))
}

/// Publish prepared segments for `commit` of repo `repo_id`: the graph
/// segment, the full-text segment, optional history facts, then the manifest.
/// The manifest goes last — its presence marks a complete Shard, so a write
/// that dies half-way leaves garbage, never a torn artifact. Published Shards are immutable: every put
/// is create-only (If-None-Match), so even a stale lease holder racing a fresh
/// one can never overwrite published objects, and an already-published
/// revision is returned as-is.
pub async fn publish_shard(
    store: &dyn ObjectStore,
    repo_id: i64,
    commit: &ObjectId,
    prepared: PreparedShard,
) -> anyhow::Result<PublishedShard> {
    let revision = syntactic_revision(commit);
    let manifest_key = manifest_key(repo_id, revision.as_str());
    let graph_key = object_store::path::Path::from(graph_segment_key(repo_id, revision.as_str()));
    let fts_key = object_store::path::Path::from(fts_segment_key(repo_id, revision.as_str()));
    let PreparedShard {
        graph_bytes,
        graph_segment: local_segment,
        fts_bytes,
        fts_segment: local_fts_segment,
        counts: local_counts,
        history_facts,
    } = prepared;
    let create_only = PutOptions {
        mode: PutMode::Create,
        ..Default::default()
    };
    let (segment, counts) = match store
        .put_opts(
            &graph_key,
            PutPayload::from(graph_bytes),
            create_only.clone(),
        )
        .await
    {
        Ok(_) => (local_segment, local_counts),
        // Another publisher beat us to the segment. When its manifest
        // landed too, the published Shard is the whole answer — done,
        // without re-reading the artifact. Otherwise the manifest is
        // ours to write, and it must describe what storage actually
        // holds — a racing worker on a different build (mixed images
        // mid-deploy) may have written subtly different bytes — so
        // digest AND counts come from the stored artifact.
        Err(object_store::Error::AlreadyExists { .. }) => {
            if let Some(published) = published_shard(store, repo_id, commit).await? {
                return Ok(published);
            }
            let stored = store
                .get(&graph_key)
                .await
                .context("reading the segment another publisher just wrote")?
                .bytes()
                .await
                .context("reading the segment another publisher just wrote")?;
            tokio::task::spawn_blocking(move || -> anyhow::Result<(Segment, Counts)> {
                let segment = Segment {
                    sha256: sha256_hex(&stored),
                    bytes: stored.len() as u64,
                };
                let counts = read_graph_counts(&stored)
                    .context("counting the segment another publisher just wrote")?;
                Ok((segment, counts))
            })
            .await
            .context("segment inspection task panicked")??
        }
        Err(e) => return Err(e).context("uploading the graph segment"),
    };

    // The full-text segment, same create-only race handling: a publisher
    // that lost the put defers to the published Shard, or — manifest not
    // yet written — digests the bytes storage actually holds (a racing
    // worker on a different build writes a different, but equally valid,
    // tantivy index).
    let fts_segment = match store
        .put_opts(&fts_key, PutPayload::from(fts_bytes), create_only.clone())
        .await
    {
        Ok(_) => local_fts_segment,
        Err(object_store::Error::AlreadyExists { .. }) => {
            if let Some(published) = published_shard(store, repo_id, commit).await? {
                return Ok(published);
            }
            let stored = store
                .get(&fts_key)
                .await
                .context("reading the full-text segment another publisher just wrote")?
                .bytes()
                .await
                .context("reading the full-text segment another publisher just wrote")?;
            let bytes = stored.len() as u64;
            let (_, sha256) = digest_off_thread(stored).await?;
            Segment { sha256, bytes }
        }
        Err(e) => return Err(e).context("uploading the full-text segment"),
    };

    if let Some(facts) = history_facts {
        let id = HistoryFactsId {
            repo_id,
            revision: revision.clone(),
            head: commit.clone(),
        };
        write_history_facts(store, id, facts).await?;
    }

    let manifest = Manifest {
        schema_version: SCHEMA_VERSION,
        commit: commit.clone(),
        pass: SYNTACTIC_PASS.to_string(),
        counts,
        segments: BTreeMap::from([
            (GRAPH_SEGMENT_FILE.to_string(), segment),
            (FTS_SEGMENT_FILE.to_string(), fts_segment),
        ]),
    };
    match store
        .put_opts(
            &manifest_key.as_str().into(),
            PutPayload::from(serde_json::to_vec_pretty(&manifest)?),
            create_only,
        )
        .await
    {
        Ok(_) => {}
        // A racing publisher committed the manifest first: defer to the
        // published artifact.
        Err(object_store::Error::AlreadyExists { .. }) => {
            return published_shard(store, repo_id, commit)
                .await?
                .context("the manifest vanished or one of its listed segments is missing");
        }
        Err(e) => return Err(e).context("uploading the manifest"),
    }

    Ok(PublishedShard {
        revision,
        manifest_key,
        node_count: counts.nodes,
        edge_count: counts.edges,
    })
}

/// Build and publish a syntactic-pass Shard. Callers that serialize only the
/// publication phase should use [`prepare_shard`] before taking their fence,
/// then call [`publish_shard`] while it is held.
pub async fn write_shard(
    store: &dyn ObjectStore,
    repo_id: i64,
    commit: &ObjectId,
    graph: Graph,
    search_docs: Vec<SearchDoc>,
) -> anyhow::Result<PublishedShard> {
    let prepared = prepare_shard(graph, search_docs).await?;
    publish_shard(store, repo_id, commit, prepared).await
}

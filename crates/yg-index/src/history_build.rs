//! Select a complete-history base from the current revision, or walk afresh.

use std::path::Path;

use anyhow::Context;
use object_store::ObjectStore;
use yg_control::{ControlPlane, LeasedIndex};
use yg_oid::ObjectId;
use yg_shard::{Graph, HistoryFacts, HistoryFactsId};

use crate::Metrics;
use crate::history::{
    graph_from_facts, is_ancestor, is_complete_mirror, merge_facts, walk_history,
};
use crate::metrics::WalkMode;

pub(crate) struct HistoryBuild {
    pub graph: Graph,
    pub reusable_facts: Option<HistoryFacts>,
}

/// What a history build reads: the job and its locked mirror, the
/// current revision's stored facts, and where walks are counted.
pub(crate) struct HistorySource<'a> {
    pub control: &'a ControlPlane,
    pub store: &'a dyn ObjectStore,
    pub metrics: &'a Metrics,
    pub job: &'a LeasedIndex,
    pub mirror: &'a Path,
}

/// Called under the mirror lock and within the history stage. A partial
/// history can be projected and served but must never seed a later walk.
pub(crate) async fn build_history(
    source: &HistorySource<'_>,
    commit: &ObjectId,
) -> anyhow::Result<HistoryBuild> {
    let HistorySource {
        metrics,
        job,
        mirror,
        ..
    } = *source;
    let complete = job.fetch_depth.is_none() && is_complete_mirror(mirror).await;
    let incremental = if complete {
        match try_incremental(source, commit).await {
            Ok(facts) => facts,
            Err(error) => {
                tracing::warn!(slug = %job.slug, %error, "incremental history unavailable; walking full history");
                None
            }
        }
    } else {
        tracing::info!(slug = %job.slug, "depth override or incomplete mirror; walking history without storing facts");
        None
    };

    let facts = match incremental {
        Some(facts) => facts,
        None => {
            let facts = walk_history(mirror, commit, None).await?;
            metrics.record_history_walk(WalkMode::Full, facts.commits().len());
            facts
        }
    };
    tokio::task::spawn_blocking(move || HistoryBuild {
        graph: graph_from_facts(&facts),
        reusable_facts: complete.then_some(facts),
    })
    .await
    .context("history graph task panicked")
}

/// A disappearing base (e.g. superseded and collected during this job)
/// is harmless: the caller can always walk the new head from scratch.
/// Re-indexing the current revision's own commit is simply an empty range.
async fn try_incremental(
    source: &HistorySource<'_>,
    commit: &ObjectId,
) -> anyhow::Result<Option<HistoryFacts>> {
    let repo_id = source.job.repo_id;
    let Some(current) = source.control.current_shard(repo_id).await? else {
        return Ok(None);
    };
    let base_id = HistoryFactsId {
        repo_id,
        revision: current.revision,
        head: current.commit,
    };
    let Some(base) = yg_shard::read_history_facts(source.store, &base_id).await? else {
        tracing::info!(repo_id, revision = %base_id.revision, "no stored history facts; walking full history");
        return Ok(None);
    };
    let previous = &base_id.head;
    if !is_ancestor(source.mirror, previous, commit).await {
        tracing::info!(repo_id, %previous, %commit, "previous head is not a known ancestor; walking full history");
        return Ok(None);
    }
    let range = walk_history(source.mirror, commit, Some(previous)).await?;
    source
        .metrics
        .record_history_walk(WalkMode::Incremental, range.commits().len());
    let merged = tokio::task::spawn_blocking(move || merge_facts(base, range))
        .await
        .context("merging history facts")?;
    Ok(Some(merged))
}

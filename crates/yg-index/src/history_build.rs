//! Select a complete-history base from the current revision, or walk afresh.

use std::path::Path;

use anyhow::Context;
use object_store::ObjectStore;
use yg_control::{ControlPlane, LeasedIndex};
use yg_shard::{CommitSha, Graph, HistoryFacts};

use crate::history::{
    graph_from_facts, is_ancestor, is_complete_mirror, merge_facts, walk_history,
};
use crate::{Metrics, WalkMode};

pub(crate) struct HistoryBuild {
    pub graph: Graph,
    pub reusable_facts: Option<HistoryFacts>,
}

/// Called under the mirror lock and within the history stage. A partial
/// history can be projected and served but must never seed a later walk.
pub(crate) async fn build_history(
    control: &ControlPlane,
    store: &dyn ObjectStore,
    metrics: &Metrics,
    job: &LeasedIndex,
    mirror: &Path,
    commit: &CommitSha,
) -> anyhow::Result<HistoryBuild> {
    let complete = job.fetch_depth.is_none() && is_complete_mirror(mirror).await;
    let incremental = if complete {
        match try_incremental(control, store, metrics, job.repo_id, mirror, commit).await {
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
            metrics.record_history_walk(WalkMode::Full, facts.commits.len());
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
async fn try_incremental(
    control: &ControlPlane,
    store: &dyn ObjectStore,
    metrics: &Metrics,
    repo_id: i64,
    mirror: &Path,
    commit: &CommitSha,
) -> anyhow::Result<Option<HistoryFacts>> {
    let Some(current) = control.current_shard(repo_id).await? else {
        return Ok(None);
    };
    let previous = CommitSha::try_from(current.commit_sha.as_str())?;
    let Some(base) =
        yg_shard::read_history_facts(store, repo_id, &current.revision, &previous).await?
    else {
        tracing::info!(repo_id, revision = %current.revision, "no stored history facts; walking full history");
        return Ok(None);
    };
    if &previous == commit {
        metrics.record_history_walk(WalkMode::Reused, 0);
        return Ok(Some(base));
    }
    if !is_ancestor(mirror, &previous, commit).await {
        tracing::info!(repo_id, %previous, %commit, "previous head is not a known ancestor; walking full history");
        return Ok(None);
    }
    let range = walk_history(mirror, commit, Some(&previous)).await?;
    metrics.record_history_walk(WalkMode::Incremental, range.commits.len());
    let merged = tokio::task::spawn_blocking(move || merge_facts(base, range))
        .await
        .context("merging history facts")?;
    Ok(Some(merged))
}

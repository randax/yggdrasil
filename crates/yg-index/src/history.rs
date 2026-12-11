//! Git history ingestion: unfiltered facts, canonical graph derivation and
//! projection onto the current tree.

mod facts;
mod graph;
mod walk;

#[cfg(test)]
mod tests;

use std::path::Path;

use anyhow::Context;
use yg_oid::ObjectId;
use yg_shard::Graph;

pub(crate) use facts::merge_facts;
pub(crate) use graph::{graph_from_facts, merge_history};
pub(crate) use walk::{is_ancestor, is_complete_mirror, walk_history};

/// Walk every commit reachable from `commit` and derive the history graph
/// (RFC 0001 §4): Commit and Contributor nodes, AUTHORED and TOUCHES edges.
/// The caller holds the mirror lock to prevent a concurrent prune.
pub async fn extract_history(git_dir: &Path, commit: &str) -> anyhow::Result<Graph> {
    let commit = ObjectId::try_from(commit)?;
    let facts = walk_history(git_dir, &commit, None).await?;
    tokio::task::spawn_blocking(move || graph_from_facts(&facts))
        .await
        .context("history graph task panicked")
}

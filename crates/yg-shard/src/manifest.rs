//! Shard manifests, schema versions, and artifact keys.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use yg_oid::ObjectId;
use yg_revision::Revision;

use crate::fts::FTS_SEGMENT_FILE;
use crate::graph::SYNTACTIC_PASS;

/// Version of the Shard layout (graph tables + manifest shape). Part of
/// every revision id: bumping it re-indexes the world rather than mixing
/// layouts under one revision.
///
/// It also stands in for the pass implementation: a change to what the
/// syntactic pass extracts must bump it, or already-published revisions
/// keep their old artifacts (re-publishing an existing revision is a
/// no-op by design).
///
/// v2: indexes on edges(src) and edges(dst) — the read path's neighbor
/// and summary lookups are index seeks instead of table scans.
/// v3: edges carry a nullable location (`<path>:<line>:<col>`, 1-based)
/// — the call site of a CALLS edge, the import spec of an IMPORTS edge
/// (RFC 0001 §5: "locations where applicable").
/// v4: a Shard carries a full-text segment ([`FTS_SEGMENT_FILE`]) beside
/// the graph — the tantivy index the lexical `search` Verb reads.
/// v5: the git-history layer — Commit and Contributor node kinds, TOUCHES
/// (Commit→File) and AUTHORED (Contributor→Commit) edges, and a nullable
/// `committed_at` on nodes (set on Commits, for the `history` Verb's
/// newest-first ordering and `since` filter).
/// v6: the syntactic grammar pack adds TypeScript, JavaScript, Python,
/// Rust, and Java Symbols plus DEFINES/IMPORTS/CALLS facts.
/// v7: code-aware body and path tokenization, exact raw Symbol names,
/// per-repo normalized search ranking, and graph edge integrity constraints.
///
/// Bumping this changes every revision id (see
/// [`syntactic_revision_suffix`]): readers refuse artifacts from other
/// schema versions ([`crate::SchemaOutdated`]), and worker boot queues a
/// re-index for every repo still pointing at an outdated revision.
pub const SCHEMA_VERSION: u32 = 7;

/// The manifest written beside every Shard's segments: enough to verify
/// and describe the artifact without opening it.
#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    /// The commit this Shard indexes.
    pub commit: ObjectId,
    /// Indexing pass that produced it: `syntactic` (M0) or `precise` (M1).
    pub pass: String,
    pub counts: Counts,
    /// Checksums and sizes per segment file, keyed by file name.
    pub segments: BTreeMap<String, Segment>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Counts {
    pub nodes: i64,
    pub edges: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Segment {
    pub sha256: String,
    pub bytes: u64,
}

/// The revision id the syntactic pass publishes for a commit.
/// Deterministic on purpose: re-indexing the same commit derives the same
/// revision, which is what makes re-indexing idempotent.
pub fn syntactic_revision(commit: &ObjectId) -> Revision {
    Revision::for_commit(commit, SYNTACTIC_PASS, SCHEMA_VERSION)
}

/// The pass+schema suffix every current syntactic revision id ends with
/// — what worker boot hands the control plane to find repos whose
/// current Shard predates this binary's schema.
pub fn syntactic_revision_suffix() -> String {
    format!("-{SYNTACTIC_PASS}-v{SCHEMA_VERSION}")
}

/// Object key of a revision's manifest — the one definition of the
/// Shard layout (RFC 0001 §6), shared by the writer, the reader, and
/// anything that needs to plant or inspect a Shard.
pub fn manifest_key(repo_id: i64, revision: &str) -> String {
    format!("shards/{repo_id}/{revision}/manifest.json")
}

/// File name of the graph segment inside a Shard — the key under
/// [`Manifest::segments`] and the last component of
/// [`graph_segment_key`].
pub const GRAPH_SEGMENT_FILE: &str = "graph.sqlite";

/// Object key of a revision's graph segment, beside its manifest.
pub fn graph_segment_key(repo_id: i64, revision: &str) -> String {
    format!("shards/{repo_id}/{revision}/{GRAPH_SEGMENT_FILE}")
}

/// Object key of a revision's full-text segment, beside its manifest —
/// the packed tantivy index the lexical `search` Verb reads.
pub fn fts_segment_key(repo_id: i64, revision: &str) -> String {
    format!("shards/{repo_id}/{revision}/{FTS_SEGMENT_FILE}")
}

/// Object key of a revision's private history facts. Unlike the segments,
/// this object is not a manifest entry and is never opened by Shard readers.
pub fn history_facts_key(repo_id: i64, revision: &Revision) -> String {
    format!("shards/{repo_id}/{revision}/history.json.zst")
}

//! Shard read/write, cache tier, formats.
//!
//! A Shard is the immutable per-repo index artifact (RFC 0001 §6): a
//! graph segment, a full-text segment, and a manifest, written to object
//! storage under `shards/<repo-id>/<revision>/` and never mutated
//! afterwards.

mod artifact;
mod cache;
mod digest;
mod fts;
mod graph;
pub mod graph_schema;
mod history_facts;
mod history_storage;
mod manifest;
pub mod metrics;
mod publish;
mod read;
mod repo_path;
mod write;

pub use artifact::PinnedArtifact;
pub use cache::{CacheCapacity, CacheLease, LeasedPath};
pub use history_facts::{CommitFact, HistoryFacts};
pub use history_storage::{HistoryFactsId, read_history_facts};
pub use metrics::Metrics;
pub use repo_path::{InvalidRepoPath, RepoPath};

pub use fts::{
    FTS_SEGMENT_FILE, FtsIndex, LocalHit, LocalSymbol, LocalSymbolId, LocalSymbolPath,
    QueryMalformed, SearchDoc, SearchParams, UnaddressableSymbolName, build_fts, open_fts, search,
    snippets_for, symbols_named, unpack_fts,
};

pub use graph::{
    Edge, EdgeKind, Graph, Node, NodeKind, Provenance, SYNTACTIC_MATCH, SYNTACTIC_PASS,
};
pub use manifest::{
    Counts, GRAPH_SEGMENT_FILE, Manifest, SCHEMA_VERSION, Segment, fts_segment_key,
    graph_segment_key, history_facts_key, manifest_key, syntactic_revision,
    syntactic_revision_suffix,
};
pub use publish::{
    ObjectStoreConfig, PublishedShard, delete_shard, probe_object_store, publish_shard,
    published_shard, write_shard,
};
pub use read::{
    CacheArtifactTooLarge, CacheCapacityUnavailable, RevisionMissing, SchemaOutdated, ShardCache,
};
pub use write::{PreparedShard, prepare_shard};

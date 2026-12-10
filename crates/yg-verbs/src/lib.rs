//! Verb engine: pure functions over Shard reads (RFC 0001 §9).
//!
//! Verbs answer over one repo's graph segment, already resolved and
//! cached by the caller (yg-api owns the control-plane lookup): functions
//! here take an open read-only connection plus a parsed [`VerbId`] and
//! never touch the network.
//!
//! External node ids are globally unique (RFC 0001 §5) by embedding the
//! repo qualifier — the Forge root sans scheme joined with the slug —
//! between the kind prefix and the Shard-internal remainder:
//!
//! ```text
//! repo:github.com/acme/widgets
//! file:github.com/acme/widgets:cmd/main.go
//! sym:github.com/acme/widgets:cmd/main.go#Hello
//! pkg:github.com/acme/widgets:golang.org/x/net/html
//! ```
//!
//! Shards store the repo-relative form (`file:cmd/main.go`,
//! `sym:cmd/main.go#Hello`); this crate owns the translation.
//!
//! The [`engine`] module is the one entry point transports call: it
//! owns cursor semantics, limit validation, Shard resolution (via
//! [`engine::ShardResolver`]), and the blocking-execution contract.
//! Graph SQL here is assembled from [`yg_shard::graph_schema`] — the
//! writer's own table and column names — so writer/reader drift is a
//! compile error, not a runtime surprise.

pub mod admin;
pub mod cursor;
pub mod engine;
mod fuzzy;
mod history;
mod id;
mod limits;
pub mod metrics;
mod neighbors;
mod node;
mod request;
mod response;
mod search;
pub mod status;
mod tools;

pub use cursor::{CursorCodec, CursorError, CursorSecret, CursorSecretError};
pub use engine::{
    Engine, HistoryCommitView, HistoryResponse, NeighborsResponse, PinnedShard, ResolveError,
    ResolvedFts, ResolvedFuzzyShard, ResolvedShard, ShardResolver, VerbError,
};
pub use fuzzy::{
    AddressedResponse, AmbiguousNodeAddress, AmbiguousResolution, FuzzyNodeAddress,
    MAX_ADDRESS_CANDIDATES, NoSuchSymbol, NoSuchSymbolKind, NodeCandidate,
};
pub use metrics::Metrics;
pub use search::{
    RepoQualifier, SEARCH_MODE_VALUES, SearchHit, SearchNodeName, SearchPath, SearchResponse,
    SearchSnippet, SearchTarget, SearchTargetProvenance, SearchWireResponse, ShardRevision,
};
pub use yg_shard::{EdgeKind, Provenance};

pub use history::{HistoryAuthor, HistoryCommit, HistoryOptions, HistoryPage, history};
pub use id::{VerbId, addressable_qualifier};
pub use limits::{
    DEFAULT_HISTORY_LIMIT, DEFAULT_NEIGHBORS_DEPTH, DEFAULT_NEIGHBORS_LIMIT, DEFAULT_SEARCH_LIMIT,
    MAX_HISTORY_LIMIT, MAX_NEIGHBORS_DEPTH, MAX_NEIGHBORS_EDGES_PER_NODE,
    MAX_NEIGHBORS_EDGES_PER_PAGE, MAX_NEIGHBORS_LIMIT, MAX_SEARCH_LIMIT, MAX_TRAVERSAL_EDGES,
    MIN_NEIGHBORS_DEPTH, MIN_PAGE_LIMIT,
};
pub use neighbors::{Direction, GraphEdge, NeighborsOptions, NeighborsPage, neighbors};
pub use node::{EdgeKindSummary, EdgeSummary, NodeResponse, node};
pub use request::{HistoryRequest, NeighborsRequest, NodeRequest, SearchRequest, TraversalShape};
pub use response::{NodeView, ResponseNodeKind};
pub use tools::{VERB_TOOLS, Verb, VerbTool, verb_tool};

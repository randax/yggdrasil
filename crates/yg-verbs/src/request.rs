//! Wire request types shared by Verb transports.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{CursorInput, RepoQualifier, SearchPath};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NodeRequest {
    /// Node id, or a bare symbol name matched byte-for-byte and case-sensitively.
    /// Names shared by too many declarations are un-addressable.
    pub id: String,
    /// Repo qualifier when `id` is a bare symbol name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoQualifier>,
    /// Optional repository-relative path fragment narrowing a bare name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<SearchPath>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NeighborsRequest {
    #[serde(flatten)]
    pub shape: TraversalShape,
    /// Page size in nodes: 1 to 1000, default 100.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Resume where the previous page's next_cursor left off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<CursorInput>,
}

/// The traversal-defining half of a `neighbors` request: origin and
/// filters, exactly as the client spelled them.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TraversalShape {
    /// Node id to traverse from, or a bare symbol name matched byte-for-byte
    /// and case-sensitively. Names shared by too many declarations are
    /// un-addressable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Repo qualifier when `id` is a bare symbol name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoQualifier>,
    /// Optional repository-relative path fragment narrowing a bare name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<SearchPath>,
    /// Which edge direction to follow: in, out, or both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    /// Edge kinds to follow, e.g. DEFINES or CALLS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_kinds: Option<Vec<String>>,
    /// Traversal depth.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchRequest {
    /// Search query; required on a fresh search, replaced by cursor on resume.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Node kinds to search, e.g. Symbol or File.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<String>>,
    /// Repo qualifiers to search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repos: Option<Vec<String>>,
    /// Search mode; lexical is available in this release.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Hits per page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Resume where the previous page's next_cursor left off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<CursorInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HistoryRequest {
    /// File or Symbol node id, or a bare symbol name matched byte-for-byte and
    /// case-sensitively. Names shared by too many declarations are
    /// un-addressable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Repo qualifier when `id` is a bare symbol name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoQualifier>,
    /// Optional repository-relative path fragment narrowing a bare name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<SearchPath>,
    /// RFC3339 timestamp or YYYY-MM-DD lower bound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Commits per page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Resume where the previous page's next_cursor left off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<CursorInput>,
}

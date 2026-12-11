use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::CursorVerb;
use crate::{
    DEFAULT_NEIGHBORS_DEPTH, Direction, HistoryRequest, RepoQualifier, SearchPath, SearchRequest,
    SearchTarget, ShardRevision, TraversalShape,
};

/// A pinned request shape and the position from which it can resume.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "verb", content = "position", rename_all = "snake_case")]
pub enum CursorState {
    Neighbors(NeighborsCursor),
    History(HistoryCursor),
    Search(SearchCursor),
}

impl CursorState {
    pub(super) fn verb(&self) -> CursorVerb {
        match self {
            Self::Neighbors(_) => CursorVerb::Neighbors,
            Self::History(_) => CursorVerb::History,
            Self::Search(_) => CursorVerb::Search,
        }
    }
}

/// The traversal's revision, original address and filters, and last node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeighborsCursor {
    pub(crate) repo_id: i64,
    pub(crate) rev: ShardRevision,
    pub(crate) shape: TraversalShape,
    pub(crate) after_depth: u32,
    pub(crate) after: String,
}

impl NeighborsCursor {
    pub(crate) fn agrees_with(&self, req: &TraversalShape) -> bool {
        fn direction(raw: Option<&str>) -> Option<Direction> {
            raw.map_or(Some(Direction::default()), |raw| Direction::parse(raw).ok())
        }

        let shape = &self.shape;
        req.id
            .as_ref()
            .is_none_or(|id| Some(id) == shape.id.as_ref())
            && req
                .repo
                .as_ref()
                .is_none_or(|repo| Some(repo) == shape.repo.as_ref())
            && req
                .path
                .as_ref()
                .is_none_or(|path| Some(path) == shape.path.as_ref())
            && req.direction.as_deref().is_none_or(|raw| {
                Direction::parse(raw)
                    .is_ok_and(|requested| Some(requested) == direction(shape.direction.as_deref()))
            })
            && req.edge_kinds.as_deref().is_none_or(|kinds| {
                shape
                    .edge_kinds
                    .as_deref()
                    .is_some_and(|stored| str_set(kinds) == str_set(stored))
            })
            && req
                .depth
                .is_none_or(|depth| depth == shape.depth.unwrap_or(DEFAULT_NEIGHBORS_DEPTH))
    }
}

/// The history's revision, original address and time floor, and last commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryCursor {
    pub(crate) repo_id: i64,
    pub(crate) rev: ShardRevision,
    pub(crate) id: String,
    pub(crate) repo: Option<RepoQualifier>,
    pub(crate) path: Option<SearchPath>,
    /// The normalized `since` floor (Unix seconds).
    pub(crate) since: Option<i64>,
    pub(crate) after_committed_at: i64,
    pub(crate) after_sha: String,
}

impl HistoryCursor {
    pub(crate) fn agrees_with(&self, req: &HistoryRequest, since: Option<i64>) -> bool {
        req.id.as_deref().is_none_or(|id| id == self.id)
            && req
                .repo
                .as_ref()
                .is_none_or(|repo| Some(repo) == self.repo.as_ref())
            && req
                .path
                .as_ref()
                .is_none_or(|path| Some(path) == self.path.as_ref())
            && since.is_none_or(|since| Some(since) == self.since)
    }
}

/// The query, filters, pinned fan-out set, and number of returned hits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchCursor {
    pub(crate) query: String,
    pub(crate) kinds: Option<Vec<SearchKind>>,
    pub(crate) mode: SearchMode,
    pub(crate) targets: Vec<SearchTarget>,
    pub(crate) offset: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SearchMode {
    Lexical,
}

impl SearchMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Lexical => "lexical",
        }
    }
}

/// A node-kind spelling validated by the search vocabulary gate.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct SearchKind(pub(crate) String);

impl SearchCursor {
    pub(crate) fn agrees_with(&self, req: &SearchRequest) -> bool {
        req.query
            .as_deref()
            .is_none_or(|query| query.trim() == self.query)
            && req
                .mode
                .as_deref()
                .is_none_or(|mode| mode == self.mode.as_str())
            && req.kinds.as_deref().is_none_or(|kinds| {
                str_set(kinds)
                    == self
                        .kinds
                        .iter()
                        .flatten()
                        .map(|kind| kind.0.as_str())
                        .collect()
            })
            && req.repos.as_deref().is_none_or(|repos| {
                str_set(repos)
                    == self
                        .targets
                        .iter()
                        .map(|target| target.qualifier().as_str())
                        .collect()
            })
    }
}

fn str_set(items: &[String]) -> HashSet<&str> {
    items.iter().map(String::as_str).collect()
}

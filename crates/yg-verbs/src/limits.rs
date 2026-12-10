//! Shared limits and defaults for Verb requests and traversal.

pub const DEFAULT_NEIGHBORS_DEPTH: u32 = 1;
pub const MIN_NEIGHBORS_DEPTH: u32 = 1;
pub const MAX_NEIGHBORS_DEPTH: u32 = 3;
pub const DEFAULT_NEIGHBORS_LIMIT: usize = 100;
pub const MIN_PAGE_LIMIT: usize = 1;
pub const MAX_NEIGHBORS_LIMIT: usize = 1000;
/// Maximum incident edges loaded for one node during a neighborhood traversal.
pub const MAX_NEIGHBORS_EDGES_PER_NODE: usize = 1000;
/// Maximum graph edges returned in one neighborhood page.
pub const MAX_NEIGHBORS_EDGES_PER_PAGE: usize = 10_000;
/// Maximum edges examined while discovering nodes for one neighborhood page.
pub const MAX_TRAVERSAL_EDGES: usize = 10_000;
pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 100;
pub const DEFAULT_HISTORY_LIMIT: usize = 50;
pub const MAX_HISTORY_LIMIT: usize = 1000;
pub const SEARCH_MODE_VALUES: &[&str] = &["lexical", "semantic", "hybrid"];

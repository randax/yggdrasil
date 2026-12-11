//! Helpers shared by the tests of the pass and of its extraction cache.

use std::path::Path;

use yg_shard::{Graph, SearchDoc};

use super::{parse, resolve};
use crate::extraction_cache::DirectoryCache;
use crate::metrics::ExtractionCounts;

/// Run both phases over `root` with the extraction cache at `cache`.
pub(crate) fn cached_pass(root: &Path, cache: &Path) -> (Graph, Vec<SearchDoc>, ExtractionCounts) {
    let mut cache = DirectoryCache::new(cache.to_path_buf());
    let output = resolve(parse(root, &mut cache).unwrap());
    (output.graph, output.search_docs, output.extractions)
}

pub(crate) fn assert_docs_equal(actual: &[SearchDoc], expected: &[SearchDoc]) {
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual.node_id, expected.node_id);
        assert_eq!(actual.kind, expected.kind);
        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.path, expected.path);
        assert_eq!(actual.content, expected.content);
    }
}

use std::path::Path;

use yg_shard::EdgeKind;

use super::test_support::{assert_docs_equal, cached_pass};
use super::{LANGUAGE_PACKS, syntactic_pass};
use crate::extraction_cache::LanguagePackId;
use crate::metrics::ExtractionCounts;

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, contents) in files {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, contents).unwrap();
    }
}

#[test]
fn cold_and_warm_extractions_produce_identical_outputs() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    write_files(
        tree.path(),
        &[
            ("a.go", include_str!("corpus/go.txt")),
            ("a.ts", include_str!("corpus/typescript.txt")),
            ("a.tsx", include_str!("corpus/tsx.txt")),
            ("a.js", include_str!("corpus/javascript.txt")),
            ("a.py", include_str!("corpus/python.txt")),
            ("a.rs", include_str!("corpus/rust.txt")),
            ("A.java", include_str!("corpus/java.txt")),
            ("README.md", "text only"),
        ],
    );
    let (expected_graph, expected_docs) = syntactic_pass(tree.path()).unwrap();
    let (cold_graph, cold_docs, cold_counts) = cached_pass(tree.path(), cache.path());
    let (warm_graph, warm_docs, warm_counts) = cached_pass(tree.path(), cache.path());
    assert_eq!(
        cold_counts,
        ExtractionCounts {
            parsed: 7,
            cached: 0
        }
    );
    assert_eq!(
        warm_counts,
        ExtractionCounts {
            parsed: 0,
            cached: 7
        }
    );
    assert_eq!(expected_graph, cold_graph);
    assert_eq!(cold_graph, warm_graph);
    assert_docs_equal(&expected_docs, &cold_docs);
    assert_docs_equal(&cold_docs, &warm_docs);
}

#[test]
fn moved_blob_reuses_facts_but_resolves_at_its_new_path() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    write_files(
        tree.path(),
        &[
            (
                "old/caller.go",
                "package demo\nfunc Caller() { target() }\n",
            ),
            ("old/target.go", "package demo\nfunc target() {}\n"),
            (
                "new/target.go",
                "package demo\nfunc target() { println(1) }\n",
            ),
        ],
    );
    let (_, _, cold_counts) = cached_pass(tree.path(), cache.path());
    assert_eq!(
        cold_counts,
        ExtractionCounts {
            parsed: 3,
            cached: 0
        }
    );
    std::fs::rename(
        tree.path().join("old/caller.go"),
        tree.path().join("new/moved.go"),
    )
    .unwrap();
    let (graph, docs, counts) = cached_pass(tree.path(), cache.path());
    assert_eq!(
        counts,
        ExtractionCounts {
            parsed: 0,
            cached: 3
        }
    );
    let (expected_graph, expected_docs) = syntactic_pass(tree.path()).unwrap();
    assert_eq!(graph, expected_graph);
    assert_docs_equal(&docs, &expected_docs);
    assert!(graph.edges.iter().any(|edge| edge.kind == EdgeKind::Calls
        && edge.src == "sym:new/moved.go#Caller"
        && edge.dst == "sym:new/target.go#target"
        && edge.location.as_deref() == Some("new/moved.go:2:17")));
    assert!(
        !graph
            .nodes
            .iter()
            .any(|node| node.path.as_deref() == Some("old/caller.go"))
    );
}

#[test]
fn language_packs_do_not_share_identical_bytes() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let source = "function target() {}";
    write_files(tree.path(), &[("a.ts", source), ("a.js", source)]);
    let (_, _, counts) = cached_pass(tree.path(), cache.path());
    assert_eq!(
        counts,
        ExtractionCounts {
            parsed: 2,
            cached: 0
        }
    );
    assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 2);
    let (_, _, counts) = cached_pass(tree.path(), cache.path());
    assert_eq!(
        counts,
        ExtractionCounts {
            parsed: 0,
            cached: 2
        }
    );
}

/// Each pack's version corpus and the digest of the facts its current
/// `extractor_version` extracts from it.
const EXTRACTION_DIGESTS: [(LanguagePackId, &[u8], &str); 7] = [
    (
        LanguagePackId::Go,
        include_bytes!("corpus/go.txt"),
        "ed33edb71debfe9b97e75d8ba5ee165c7b794bfd882ebbde3821cd32a6fc4400",
    ),
    (
        LanguagePackId::TypeScript,
        include_bytes!("corpus/typescript.txt"),
        "c303b6c418b664881b8ce74b35d22a8c71c371afeac92275df2dc94051577aa1",
    ),
    (
        LanguagePackId::Tsx,
        include_bytes!("corpus/tsx.txt"),
        "2e0a217923bf71edbaef981f0d07207bf7ff05a6c737934ebb3be8a46f77c78b",
    ),
    (
        LanguagePackId::JavaScript,
        include_bytes!("corpus/javascript.txt"),
        "1c57d28a9d674a62e323d21fc682618b07db5162cd3e2e0025654c7e6d18d241",
    ),
    (
        LanguagePackId::Python,
        include_bytes!("corpus/python.txt"),
        "82143779bd9876f27aaacbd4cae6ba26dbdd91fa1b59208ff8d2173bcd3f8bb2",
    ),
    (
        LanguagePackId::Rust,
        include_bytes!("corpus/rust.txt"),
        "5997a0946da900af74c10b1d2038583e031015c3ca42c7feb7a476252a128a16",
    ),
    (
        LanguagePackId::Java,
        include_bytes!("corpus/java.txt"),
        "6aea34a8e420b088ea2b09b0a0672df2a05de95deecf535bf6b863cb5189f6b4",
    ),
];

#[test]
fn extractor_versions_guard_serialized_facts() {
    use sha2::{Digest, Sha256};

    let changed: Vec<String> = LANGUAGE_PACKS
        .iter()
        .filter_map(|pack| {
            let (_, corpus, expected) = EXTRACTION_DIGESTS
                .iter()
                .find(|(id, _, _)| *id == pack.id)
                .unwrap_or_else(|| panic!("{} has no version corpus", pack.grammar_name));
            let facts = pack
                .load()
                .unwrap()
                .extract("version corpus", corpus)
                .unwrap();
            let digest = hex::encode(Sha256::digest(serde_json::to_vec(&facts).unwrap()));
            (digest != *expected).then(|| {
                format!(
                    "{} (extractor_version {}): {digest}",
                    pack.grammar_name, pack.extractor_version
                )
            })
        })
        .collect();
    assert!(
        changed.is_empty(),
        "extractor output changed — bump extractor_version and update \
         EXTRACTION_DIGESTS for: {changed:#?}"
    );
}

#[test]
fn identical_content_at_multiple_paths_parses_once() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let source = "fn target() {}\nfn target() {}\nfn caller() { target(); }\n";
    write_files(tree.path(), &[("a.rs", source), ("other/b.rs", source)]);
    let (graph, docs, counts) = cached_pass(tree.path(), cache.path());
    assert_eq!(
        counts,
        ExtractionCounts {
            parsed: 1,
            cached: 1
        }
    );
    assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 1);
    let (expected_graph, expected_docs) = syntactic_pass(tree.path()).unwrap();
    assert_eq!(graph, expected_graph);
    assert_docs_equal(&docs, &expected_docs);
}

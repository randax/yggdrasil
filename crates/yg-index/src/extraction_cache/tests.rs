use super::*;
use crate::metrics::ExtractionCounts;
use crate::pass::{PassProgress, timed_syntactic_pass_cached};
use yg_shard::{Graph, SearchDoc};

const SOURCE: &str = "package p\nfunc Alpha() { Bravo() }\nfunc Bravo() {}\n";

fn pass(root: &Path, cache: &Path) -> (Graph, Vec<SearchDoc>, ExtractionCounts) {
    let (graph, docs, _, counts) = timed_syntactic_pass_cached(
        root,
        &PassProgress::default(),
        &mut DirectoryCache::new(cache.to_path_buf()),
    )
    .unwrap();
    (graph, docs, counts)
}

fn single_entry(cache: &Path) -> PathBuf {
    let mut entries = fs::read_dir(cache).unwrap();
    let entry = entries.next().unwrap().unwrap().path();
    assert!(entries.next().is_none());
    entry
}

fn assert_docs_equal(actual: &[SearchDoc], expected: &[SearchDoc]) {
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual.node_id, expected.node_id);
        assert_eq!(actual.kind, expected.kind);
        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.path, expected.path);
        assert_eq!(actual.content, expected.content);
    }
}

#[test]
fn every_key_component_names_a_separate_entry() {
    let tree = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    fs::write(tree.path().join("a.go"), SOURCE).unwrap();
    pass(tree.path(), cache_dir.path());
    let bytes = fs::read(single_entry(cache_dir.path())).unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let original: ExtractionKey = serde_json::from_value(envelope["key"].clone()).unwrap();
    let extraction = codec::read(&bytes, &original).unwrap();

    let mut cache = DirectoryCache::new(cache_dir.path().to_path_buf());
    let content = ContentId::from_bytes(SOURCE.as_bytes());
    let grammar = GrammarVersion::new("runtime", "grammar");
    let base = ExtractionKey::new(content, LanguagePackId::Go, 1, grammar, 1);
    cache.put(&base, &extraction);
    assert!(cache.get(&base).is_some());
    for variant in [
        ExtractionKey::new(
            ContentId::from_bytes(b"different"),
            LanguagePackId::Go,
            1,
            grammar,
            1,
        ),
        ExtractionKey::new(content, LanguagePackId::Python, 1, grammar, 1),
        ExtractionKey::new(content, LanguagePackId::Go, 2, grammar, 1),
        ExtractionKey::new(
            content,
            LanguagePackId::Go,
            1,
            GrammarVersion::new("runtime", "different"),
            1,
        ),
        ExtractionKey::new(
            content,
            LanguagePackId::Go,
            1,
            GrammarVersion::new("different", "grammar"),
            1,
        ),
        ExtractionKey::new(content, LanguagePackId::Go, 1, grammar, 2),
    ] {
        assert_ne!(base.filename().unwrap(), variant.filename().unwrap());
        assert!(cache.get(&variant).is_none(), "{variant:?} must miss");
    }
}

fn offset_after(bytes: &[u8], marker: &[u8]) -> usize {
    bytes
        .windows(marker.len())
        .position(|w| w == marker)
        .unwrap()
        + marker.len()
}

fn changed_field(bytes: &[u8], marker: &[u8]) -> Vec<u8> {
    let offset = offset_after(bytes, marker);
    let mut changed = bytes.to_vec();
    let end = changed[offset..]
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap();
    // Change a numeral without invalidating the JSON or changing its length.
    // For the digest's byte array this also stays in the u8 range.
    let last_digit = &mut changed[offset + end - 1];
    *last_digit = if *last_digit == b'0' { b'1' } else { b'0' };
    changed
}

#[test]
fn damage_never_changes_the_graph_and_the_entry_is_repaired() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    fs::write(tree.path().join("a.go"), SOURCE).unwrap();
    let (expected_graph, expected_docs, initial) = pass(tree.path(), cache.path());
    assert_eq!(
        initial,
        ExtractionCounts {
            parsed: 1,
            cached: 0
        }
    );
    let entry = single_entry(cache.path());
    let bytes = fs::read(&entry).unwrap();

    let mut payload_damage = bytes.clone();
    // Mutate a name in the JSON payload, but leave its digest intact.
    let alpha = offset_after(&bytes, b"\"Alpha") - 1;
    payload_damage[alpha] = b'b';
    let variants = [
        ("truncated", bytes[..bytes.len() / 2].to_vec()),
        ("payload", payload_damage),
        ("digest", changed_field(&bytes, b"\"digest\":[")),
        (
            "embedded key",
            changed_field(&bytes, b"\"extractor_version\":"),
        ),
        ("empty", Vec::new()),
        ("format", changed_field(&bytes, b"\"format\":")),
    ];
    for (label, corrupted) in variants {
        fs::write(&entry, corrupted).unwrap();
        let (graph, docs, counts) = pass(tree.path(), cache.path());
        assert_eq!(
            counts,
            ExtractionCounts {
                parsed: 1,
                cached: 0
            },
            "{label}"
        );
        assert_eq!(graph, expected_graph, "{label}");
        assert_docs_equal(&docs, &expected_docs);
        assert_eq!(fs::read(&entry).unwrap(), bytes, "{label} not repaired");
        let (_, _, counts) = pass(tree.path(), cache.path());
        assert_eq!(
            counts,
            ExtractionCounts {
                parsed: 0,
                cached: 1
            }
        );
    }
}

#[test]
fn sweep_keeps_only_entries_used_by_the_latest_pass() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let first = tree.path().join("a.go");
    let second = tree.path().join("b.go");
    fs::write(&first, SOURCE).unwrap();
    fs::write(&second, "package q\nfunc Other() {}").unwrap();
    pass(tree.path(), cache.path());
    assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 2);
    fs::write(cache.path().join(".old-temp"), "incomplete").unwrap();
    fs::create_dir(cache.path().join("stray")).unwrap();
    fs::remove_file(&first).unwrap();

    let (_, _, counts) = pass(tree.path(), cache.path());
    assert_eq!(
        counts,
        ExtractionCounts {
            parsed: 0,
            cached: 1
        }
    );
    single_entry(cache.path());

    fs::remove_file(&second).unwrap();
    pass(tree.path(), cache.path());
    assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 0);
}

#[test]
fn sweep_tolerates_an_entry_vanishing_after_the_directory_walk() {
    let cache = tempfile::tempdir().unwrap();
    let file = cache.path().join("vanished");
    fs::write(&file, "incomplete").unwrap();
    let stale_entry = fs::read_dir(cache.path()).unwrap().next().unwrap().unwrap();
    fs::remove_file(file).unwrap();
    // This is the same operation sweep uses, with the race forced before
    // checking the file's type or unlinking it.
    remove_entry(&stale_entry).unwrap();
}

#[test]
fn cache_io_failures_only_cost_reparsing() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    fs::write(tree.path().join("a.go"), SOURCE).unwrap();
    let invalid_directory = cache.path().join("not-directory");
    fs::write(&invalid_directory, "damaged cache root").unwrap();

    let (graph, docs, counts) = pass(tree.path(), &invalid_directory);
    let (expected_graph, expected_docs) = crate::pass::syntactic_pass(tree.path()).unwrap();
    assert_eq!(
        counts,
        ExtractionCounts {
            parsed: 1,
            cached: 0
        }
    );
    assert_eq!(graph, expected_graph);
    assert_docs_equal(&docs, &expected_docs);
}

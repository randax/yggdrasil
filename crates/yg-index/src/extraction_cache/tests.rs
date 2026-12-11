use super::*;
use crate::metrics::ExtractionCounts;
use crate::pass::{parse, resolve};
use sha2::Digest;
use yg_shard::{Graph, SearchDoc};

const SOURCE: &str = "package p\nfunc Alpha() { Bravo() }\nfunc Bravo() {}\n";

fn pass(root: &Path, cache: &Path) -> (Graph, Vec<SearchDoc>, ExtractionCounts) {
    let mut cache = DirectoryCache::new(cache.to_path_buf());
    let output = resolve(parse(root, &mut cache).unwrap());
    (output.graph, output.search_docs, output.extractions)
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
    let extraction = codec::decode(&bytes, &original).unwrap();

    let mut cache = DirectoryCache::new(cache_dir.path().to_path_buf());
    let extractor = ExtractorIdentity {
        pack: LanguagePackId::Go,
        extractor_version: 1,
        grammar: GrammarIdentity::new("runtime", "grammar"),
        schema_version: 1,
    };
    let base = ExtractionKey::for_source(&extractor, SOURCE.as_bytes());
    cache.put(&base, &extraction);
    assert!(cache.get(&base).is_some());
    let same_source = |extractor| ExtractionKey::for_source(&extractor, SOURCE.as_bytes());
    for variant in [
        ExtractionKey::for_source(&extractor, b"different"),
        same_source(ExtractorIdentity {
            pack: LanguagePackId::Python,
            ..extractor
        }),
        same_source(ExtractorIdentity {
            extractor_version: 2,
            ..extractor
        }),
        same_source(ExtractorIdentity {
            grammar: GrammarIdentity::new("runtime", "different"),
            ..extractor
        }),
        same_source(ExtractorIdentity {
            grammar: GrammarIdentity::new("different", "grammar"),
            ..extractor
        }),
        same_source(ExtractorIdentity {
            schema_version: 2,
            ..extractor
        }),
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

/// A long-named function is referenced by every call site inside it. The
/// entry must grow with the source, not with name length x call sites.
#[test]
fn an_entry_is_linear_in_its_source() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let name = "F".repeat(2048);
    let calls = "\tcallee_function()\n".repeat(500);
    let source = format!("package p\nfunc {name}() {{\n{calls}}}\nfunc callee_function() {{}}\n");
    fs::write(tree.path().join("a.go"), &source).unwrap();

    let (cold_graph, cold_docs, cold) = pass(tree.path(), cache.path());
    let entry = fs::metadata(single_entry(cache.path())).unwrap().len() as usize;
    assert!(
        entry < 8 * source.len(),
        "a {entry} byte entry for a {} byte source",
        source.len()
    );
    assert!(
        entry < 500 * name.len() / 4,
        "the entry must not repeat the caller's name per call site: {entry} bytes"
    );

    let (warm_graph, warm_docs, warm) = pass(tree.path(), cache.path());
    assert_eq!((cold.parsed, cold.cached), (1, 0));
    assert_eq!((warm.parsed, warm.cached), (0, 1));
    assert_eq!(cold_graph, warm_graph);
    assert_docs_equal(&warm_docs, &cold_docs);
    assert_eq!(
        cold_graph
            .edges
            .iter()
            .filter(|edge| edge.kind == yg_shard::EdgeKind::Calls)
            .count(),
        500
    );
}

#[test]
fn an_entry_over_the_size_cap_is_not_stored_and_is_parsed_again() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    // Nothing but call sites: each costs a few source bytes and a whole
    // JSON fact, the worst ratio a source file can reach.
    let calls = "\tf()\n".repeat(80_000);
    let source = format!("package p\nfunc f() {{\n{calls}}}\n");
    fs::write(tree.path().join("a.go"), &source).unwrap();
    fs::write(tree.path().join("small.go"), SOURCE).unwrap();

    let (cold_graph, cold_docs, cold) = pass(tree.path(), cache.path());
    assert_eq!((cold.parsed, cold.cached), (2, 0));
    let stored = single_entry(cache.path());
    assert!(fs::metadata(&stored).unwrap().len() as usize <= MAX_ENTRY_BYTES);

    let (warm_graph, warm_docs, warm) = pass(tree.path(), cache.path());
    assert_eq!(
        (warm.parsed, warm.cached),
        (1, 1),
        "only the oversized extraction is parsed again"
    );
    assert_eq!(single_entry(cache.path()), stored);
    assert_eq!(cold_graph, warm_graph);
    assert_docs_equal(&warm_docs, &cold_docs);
}

#[test]
fn an_entry_referencing_an_undeclared_symbol_is_a_miss() {
    let tree = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    fs::write(tree.path().join("a.go"), SOURCE).unwrap();
    let (expected_graph, _, _) = pass(tree.path(), cache.path());
    let entry = single_entry(cache.path());
    let bytes = fs::read(&entry).unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let key: ExtractionKey = serde_json::from_value(envelope["key"].clone()).unwrap();

    // Re-encode a payload whose call cites a symbol the file never
    // declared, with a digest that matches: only the reference is wrong.
    let mut payload = envelope["payload"].clone();
    payload["facts"]["Go"]["calls"][0]["caller_id"] = 7.into();
    let payload = serde_json::to_string(&payload).unwrap();
    let digest: [u8; 32] = sha2::Sha256::digest(payload.as_bytes()).into();
    let forged = serde_json::json!({
        "format": envelope["format"],
        "key": envelope["key"],
        "digest": digest,
        "payload": serde_json::value::RawValue::from_string(payload).unwrap(),
    });
    let forged = serde_json::to_vec(&forged).unwrap();
    assert!(codec::decode(&forged, &key).is_err());

    fs::write(&entry, forged).unwrap();
    let (graph, _, counts) = pass(tree.path(), cache.path());
    assert_eq!((counts.parsed, counts.cached), (1, 0));
    assert_eq!(graph, expected_graph);
}

//! Per-file extraction reuse through real sync/index jobs, the exported
//! counters, and the served Verbs. Runs against the dev compose stack.

mod common;

use common::*;
use serde_json::json;

const FIXTURE: &[(&str, &str)] = &[
    (
        "old/moved.go",
        "package lib\n\nfunc MoveTarget() { LocalHelper() }\n",
    ),
    (
        "old/helper.go",
        "package lib\n\nfunc LocalHelper() {}\nfunc Caller() { MoveTarget() }\n",
    ),
    ("new/helper.go", "package lib\n\nfunc LocalHelper() {}\n"),
    (
        "script.py",
        "import math\n\ndef PythonHelper():\n    return math.pi\n",
    ),
    ("main.ts", "function OriginalMarker() {}\n"),
    ("README.md", "This is the cache fixture.\n"),
];

const SOURCE_FILES: u64 = 5;

#[derive(Debug, PartialEq, Eq)]
struct ExtractionCounts {
    parsed: u64,
    cached: u64,
}

async fn extractions(h: &Harness) -> ExtractionCounts {
    let response = reqwest::Client::new()
        .get(format!("{}/metrics", h.base))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let text = response.text().await.unwrap();
    let sample = |source: &str| -> u64 {
        let prefix = format!("yggdrasil_index_file_extractions_total{{source=\"{source}\"}} ");
        text.lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("missing extraction source {source}:\n{text}"))
            .parse()
            .unwrap()
    };
    ExtractionCounts {
        parsed: sample("parsed"),
        cached: sample("cached"),
    }
}

async fn index_head(h: &Harness) {
    let response = post_repo(&h.base, json!({"url": h.fixture_url})).await;
    assert!(response.status().is_success());
    h.sync_and_index().await;
}

async fn assert_node(h: &Harness, id: &str, path: &str) {
    let body = h.verb_ok("node", json!({"id": id})).await;
    assert_eq!(body["node"]["id"], id);
    assert_eq!(body["node"]["path"], path);
}

/// The renamed blob calls a name with declarations in two directories.
/// Moving it must change the chosen declaration as well as its own id
/// and call site's location, even though the extracted facts are reused.
async fn assert_scoped_call(h: &Harness, path: &str, helper: &str) {
    let q = h.qualifier();
    let symbol = format!("sym:{q}:{path}#MoveTarget");
    let target = format!("sym:{q}:{helper}#LocalHelper");
    let body = h
        .verb_ok(
            "neighbors",
            json!({"id": symbol, "direction": "out", "edge_kinds": ["CALLS"]}),
        )
        .await;
    let nodes = body["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1, "{body}");
    assert_eq!(nodes[0]["id"], target);
    let edges = body["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 1, "{body}");
    assert_eq!(edges[0]["src"], symbol);
    assert_eq!(edges[0]["dst"], target);
    assert_eq!(edges[0]["kind"], "CALLS");
    assert_eq!(edges[0]["location"], format!("{path}:3:21"));
}

async fn assert_moved_blob(h: &Harness) {
    let q = h.qualifier();
    let path = "new/renamed.go";
    let file = format!("file:{q}:{path}");
    let symbol = format!("sym:{q}:{path}#MoveTarget");
    assert_node(h, &file, path).await;
    assert_node(h, &symbol, path).await;
    for old_id in [
        format!("file:{q}:old/moved.go"),
        format!("sym:{q}:old/moved.go#MoveTarget"),
    ] {
        let (status, body) = h.verb("node", json!({"id": old_id})).await;
        assert_eq!(status, 404, "old path must disappear: {body}");
    }

    let search = h
        .verb_ok("search", json!({"query": "move target", "limit": 100}))
        .await;
    let hits = search["hits"].as_array().unwrap();
    assert!(hits.iter().any(|hit| hit["id"] == symbol), "{search}");
    assert!(
        hits.iter().all(|hit| hit["path"] != "old/moved.go"),
        "{search}"
    );

    let defines = h
        .verb_ok(
            "neighbors",
            json!({"id": symbol, "direction": "in", "edge_kinds": ["DEFINES"]}),
        )
        .await;
    let nodes = defines["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1, "{defines}");
    assert_eq!(nodes[0]["id"], file);
    let edges = defines["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 1, "{defines}");
    assert_eq!(edges[0]["src"], file);
    assert_eq!(edges[0]["dst"], symbol);
    assert_scoped_call(h, path, "new/helper.go").await;
}

/// Two separately built full-text indexes of the same tree score a
/// document differently in the last float digit, which also reorders
/// near-ties. So a warm answer must hold the same hits as the cold one,
/// each with a score this close, in any order.
const SCORE_TOLERANCE: f64 = 1e-4;

fn hits_by_id(answer: &serde_json::Value) -> Vec<serde_json::Value> {
    let mut hits = answer["hits"].as_array().unwrap().clone();
    hits.sort_by_key(|hit| hit["id"].as_str().unwrap().to_owned());
    hits
}

fn assert_same_search_answer(warm: &serde_json::Value, cold: &serde_json::Value, query: &str) {
    assert!(warm["next_cursor"].is_null(), "{warm}");
    let (warm_hits, cold_hits) = (hits_by_id(warm), hits_by_id(cold));
    assert_eq!(
        warm_hits.len(),
        cold_hits.len(),
        "search differs for {query}"
    );
    for (mut warm_hit, mut cold_hit) in warm_hits.into_iter().zip(cold_hits) {
        let score = |hit: &mut serde_json::Value| {
            let score = hit.as_object_mut().unwrap().remove("score");
            score
                .and_then(|score| score.as_f64())
                .expect("a hit has a score")
        };
        let drift = (score(&mut warm_hit) - score(&mut cold_hit)).abs();
        assert_eq!(warm_hit, cold_hit, "search differs for {query}");
        assert!(
            drift < SCORE_TOLERANCE,
            "score differs for {query}: {warm_hit}"
        );
    }
}

async fn compare_with_cold(warm: &Harness) {
    // Keep the same fixture URL, as incremental_history.rs does, so the
    // external ids have identical qualifiers. A fresh fixture guard
    // supplies an empty worker cache and independent Shard cache; boot
    // also creates a new database and object-store prefix.
    let cold = Harness::boot_around((
        tempfile::tempdir().unwrap(),
        warm.repo_dir.clone(),
        warm.fixture_url.clone(),
    ))
    .await;
    index_head(&cold).await;
    assert_eq!(
        extractions(&cold).await,
        ExtractionCounts {
            parsed: SOURCE_FILES,
            cached: 0,
        }
    );

    for query in [
        "move target",
        "local helper",
        "edited marker",
        "python helper",
        "cache fixture",
    ] {
        let request = json!({"query": query, "limit": 100});
        let expected = cold.verb_ok("search", request.clone()).await;
        assert!(!expected["hits"].as_array().unwrap().is_empty(), "{query}");
        assert!(expected["next_cursor"].is_null(), "{expected}");
        let answer = warm.verb_ok("search", request).await;
        assert_same_search_answer(&answer, &expected, query);
    }

    let q = warm.qualifier();
    for id in [
        format!("file:{q}:new/renamed.go"),
        format!("sym:{q}:new/renamed.go#MoveTarget"),
        format!("sym:{q}:old/helper.go#Caller"),
        format!("sym:{q}:old/helper.go#LocalHelper"),
        format!("sym:{q}:new/helper.go#LocalHelper"),
        format!("sym:{q}:main.ts#EditedMarker"),
        format!("sym:{q}:script.py#PythonHelper"),
        format!("pkg:{q}:math"),
    ] {
        let request = json!({"id": id});
        assert_eq!(
            warm.verb_ok("node", request.clone()).await,
            cold.verb_ok("node", request).await,
            "node differs for {id}"
        );
        for direction in ["in", "out", "both"] {
            let request = json!({"id": id, "direction": direction, "depth": 2, "limit": 1000});
            let expected = cold.verb_ok("neighbors", request.clone()).await;
            assert!(expected["next_cursor"].is_null(), "{expected}");
            assert_eq!(
                warm.verb_ok("neighbors", request).await,
                expected,
                "neighbors differs for {id}, direction {direction}"
            );
        }
    }

    for path in [
        "new/renamed.go",
        "old/helper.go",
        "new/helper.go",
        "main.ts",
        "script.py",
        "README.md",
    ] {
        let request = json!({"id": format!("file:{q}:{path}")});
        let expected = cold.verb_ok("history", request.clone()).await;
        assert!(expected["next_cursor"].is_null(), "{expected}");
        assert_eq!(
            warm.verb_ok("history", request).await,
            expected,
            "history differs for {path}"
        );
    }
}

#[tokio::test]
async fn one_file_edit_and_unchanged_rename_reuse_extractions_and_match_cold_verbs() {
    let warm = Harness::boot_with(FIXTURE).await;
    assert_eq!(
        extractions(&warm).await,
        ExtractionCounts {
            parsed: 0,
            cached: 0
        },
        "both source labels must exist before the first job"
    );
    index_head(&warm).await;
    assert_eq!(
        extractions(&warm).await,
        ExtractionCounts {
            parsed: SOURCE_FILES,
            cached: 0,
        }
    );
    let q = warm.qualifier();
    assert_node(&warm, &format!("sym:{q}:main.ts#OriginalMarker"), "main.ts").await;
    assert_scoped_call(&warm, "old/moved.go", "old/helper.go").await;

    // Committing to the file:// fixture stands in for a push to the
    // Forge. Re-registering drives the next fetch on the same worker.
    std::fs::write(
        warm.repo_dir.join("main.ts"),
        "function EditedMarker() {}\n",
    )
    .unwrap();
    git(&warm.repo_dir, &["add", "main.ts"]);
    git(&warm.repo_dir, &["commit", "-m", "edit one source file"]);
    index_head(&warm).await;
    assert_node(&warm, &format!("sym:{q}:main.ts#EditedMarker"), "main.ts").await;
    assert_eq!(
        extractions(&warm).await,
        ExtractionCounts {
            parsed: SOURCE_FILES + 1,
            cached: SOURCE_FILES - 1,
        },
        "one edited file should parse; every other source should hit"
    );

    git(&warm.repo_dir, &["mv", "old/moved.go", "new/renamed.go"]);
    git(&warm.repo_dir, &["commit", "-m", "move unchanged source"]);
    index_head(&warm).await;
    assert_eq!(
        extractions(&warm).await,
        ExtractionCounts {
            parsed: SOURCE_FILES + 1,
            cached: SOURCE_FILES * 2 - 1,
        },
        "the unchanged rename must not parse any files"
    );
    assert_moved_blob(&warm).await;
    compare_with_cold(&warm).await;
}

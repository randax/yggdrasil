//! Incremental history through real sync/index jobs and the served Verb.
//! Runs against the dev compose stack (see docs/DEVELOPMENT.md).

mod common;

use std::path::Path;

use common::*;
use object_store::ObjectStoreExt;
use serde_json::{Value, json};

#[derive(Debug, PartialEq, Eq)]
struct WalkCounts {
    full: u64,
    incremental: u64,
    reused: u64,
    commits: u64,
}

async fn walks(h: &Harness) -> WalkCounts {
    let response = reqwest::Client::new()
        .get(format!("{}/metrics", h.base))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let text = response.text().await.unwrap();
    let sample = |name: &str| -> u64 {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
            .unwrap_or_else(|| panic!("missing metric {name}:\n{text}"))
            .parse()
            .unwrap()
    };
    WalkCounts {
        full: sample("yggdrasil_index_history_walks_total{mode=\"full\"}"),
        incremental: sample("yggdrasil_index_history_walks_total{mode=\"incremental\"}"),
        reused: sample("yggdrasil_index_history_walks_total{mode=\"reused\"}"),
        commits: sample("yggdrasil_index_history_commits_walked_total"),
    }
}

async fn index_head(h: &Harness, depth: Option<u32>) {
    let response = post_repo(&h.base, json!({"url": h.fixture_url, "depth": depth})).await;
    assert!(response.status().is_success());
    h.sync_and_index().await;
    // run_once reports whether it claimed work, not whether that work
    // succeeded. Require that the new revision actually became current.
    let head = git(&h.repo_dir, &["rev-parse", "HEAD"]);
    let status = admin_status_body(&h.base).await;
    assert_eq!(
        status["repos"][0]["shard"]["revision"],
        yg_shard::syntactic_revision(&head),
        "new head must be indexed: {status}"
    );
}

async fn history(h: &Harness, path: &str) -> Value {
    let body = h
        .verb_ok(
            "history",
            json!({"id": format!("file:{}:{path}", h.qualifier())}),
        )
        .await;
    assert!(
        body["next_cursor"].is_null(),
        "fixture should fit a page: {body}"
    );
    body
}

async fn assert_subjects(h: &Harness, path: &str, expected: &[&str]) {
    let body = history(h, path).await;
    let subjects: Vec<_> = body["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["subject"].as_str().unwrap())
        .collect();
    assert_eq!(subjects, expected, "{path}: {body}");
}

/// Two completely independent deployments, with separate caches,
/// databases and object prefixes, serving the *same* git repository.
/// Keeping its URL unchanged also keeps the external node ids identical.
async fn compare_with_full(incremental: &Harness) {
    let full = Harness::boot_around((
        tempfile::tempdir().unwrap(),
        incremental.repo_dir.clone(),
        incremental.fixture_url.clone(),
    ))
    .await;
    index_head(&full, None).await;
    // The M0 history Verb is file-anchored; a bare repo id has no
    // history query. Compare the complete response for every live file.
    let files = git(&incremental.repo_dir, &["ls-files"]);
    assert!(!files.is_empty());
    for path in files.lines() {
        assert_eq!(
            history(incremental, path).await,
            history(&full, path).await,
            "history differs for {path}"
        );
    }
    let commit_count = git(&full.repo_dir, &["rev-list", "--count", "HEAD"])
        .parse()
        .unwrap();
    assert_eq!(
        walks(&full).await,
        WalkCounts {
            full: 1,
            incremental: 0,
            reused: 0,
            commits: commit_count
        },
        "a new deployment must walk its entire history once"
    );
}

fn commit_at(repo: &Path, when: u64, author: &str, args: &[&str]) {
    let date = format!("{when} +0000");
    git_env(
        repo,
        &[
            ("GIT_AUTHOR_NAME", author),
            ("GIT_AUTHOR_EMAIL", "alice@example.com"),
            ("GIT_AUTHOR_DATE", &date),
            ("GIT_COMMITTER_NAME", author),
            ("GIT_COMMITTER_EMAIL", "alice@example.com"),
            ("GIT_COMMITTER_DATE", &date),
        ],
        args,
    );
}

fn write_and_commit(h: &Harness, contents: &str, when: u64, message: &str) {
    std::fs::write(h.repo_dir.join("main.go"), contents).unwrap();
    git(&h.repo_dir, &["add", "."]);
    commit_at(&h.repo_dir, when, "Alice", &["commit", "-m", message]);
}

async fn boot_initial() -> Harness {
    Harness::boot_around(history_fixture(&[FixtureCommit {
        author: "Alice",
        email: "alice@example.com",
        when: 1_000_000_000,
        message: "initial",
        files: &[("main.go", "package main\nfunc Original() {}\n")],
    }]))
    .await
}

#[tokio::test]
async fn incremental_history_matches_full_after_edits_merges_renames_and_restoration() {
    let h = Harness::boot_around(history_fixture(&[FixtureCommit {
        author: "Alice",
        email: "alice@example.com",
        when: 1_000_000_000,
        message: "initial",
        files: &[
            ("main.go", "package main\nfunc Main() {}\n"),
            ("old.go", "package main\nfunc Renamed() {}\n"),
            ("restore.go", "package main\nfunc Restored() {}\n"),
        ],
    }]))
    .await;
    index_head(&h, None).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 1,
            incremental: 0,
            reused: 0,
            commits: 1
        }
    );

    let repo = &h.repo_dir;
    git(repo, &["branch", "side"]);
    std::fs::write(
        repo.join("main.go"),
        "package main\nfunc Main() { println(1) }\n",
    )
    .unwrap();
    git(repo, &["add", "."]);
    commit_at(
        repo,
        1_000_000_200,
        "Alice Updated",
        &["commit", "-m", "ordinary edit"],
    );
    index_head(&h, None).await;
    assert_subjects(&h, "main.go", &["ordinary edit", "initial"]).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 1,
            incremental: 1,
            reused: 0,
            commits: 2
        }
    );

    // The side branch's newly reachable commit is older than the
    // previously indexed head. Timestamp cutoffs cannot find it.
    git(repo, &["switch", "side"]);
    std::fs::write(repo.join("side.go"), "package main\nfunc Side() {}\n").unwrap();
    git(repo, &["add", "."]);
    commit_at(
        repo,
        1_000_000_100,
        "Alice Older",
        &["commit", "-m", "side branch"],
    );
    git(repo, &["switch", "main"]);
    commit_at(
        repo,
        1_000_000_300,
        "Alice",
        &["merge", "--no-ff", "-m", "merge side", "side"],
    );
    index_head(&h, None).await;
    assert_subjects(&h, "side.go", &["side branch"]).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 1,
            incremental: 2,
            reused: 0,
            commits: 4
        }
    );

    git(repo, &["mv", "old.go", "new.go"]);
    commit_at(repo, 1_000_000_400, "Alice", &["commit", "-m", "rename"]);
    index_head(&h, None).await;
    assert_subjects(&h, "new.go", &["rename"]).await;

    git(repo, &["rm", "restore.go"]);
    commit_at(repo, 1_000_000_500, "Alice", &["commit", "-m", "delete"]);
    index_head(&h, None).await;
    let (status, _) = h
        .verb(
            "history",
            json!({"id": format!("file:{}:restore.go", h.qualifier())}),
        )
        .await;
    assert_eq!(status, 404, "the deleted file is not in the current tree");

    std::fs::write(
        repo.join("restore.go"),
        "package main\nfunc Restored() {}\n",
    )
    .unwrap();
    git(repo, &["add", "."]);
    commit_at(
        repo,
        1_000_000_600,
        "Alice Latest",
        &["commit", "-m", "restore"],
    );
    index_head(&h, None).await;
    assert_subjects(&h, "restore.go", &["restore", "delete", "initial"]).await;
    compare_with_full(&h).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 1,
            incremental: 5,
            reused: 0,
            commits: 7
        },
        "only the seven newly reachable commits were walked across all six builds"
    );
}

#[tokio::test]
async fn a_force_push_walks_the_rewritten_history_in_full() {
    let h = boot_initial().await;
    index_head(&h, None).await;
    let previous = git(&h.repo_dir, &["rev-parse", "HEAD"]);

    git(&h.repo_dir, &["switch", "--orphan", "rewritten"]);
    write_and_commit(
        &h,
        "package main\nfunc Rewritten() {}\n",
        1_000_000_100,
        "rewrite",
    );
    git(&h.repo_dir, &["branch", "-M", "main"]);
    assert_ne!(git(&h.repo_dir, &["rev-parse", "HEAD"]), previous);
    assert_eq!(git(&h.repo_dir, &["rev-list", "--count", "HEAD"]), "1");
    index_head(&h, None).await;
    assert_subjects(&h, "main.go", &["rewrite"]).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 2,
            incremental: 0,
            reused: 0,
            commits: 2
        }
    );
    compare_with_full(&h).await;
}

#[tokio::test]
async fn a_worker_without_the_previous_mirror_continues_from_stored_facts() {
    let h = boot_initial().await;
    index_head(&h, None).await;
    // The first job is settled; evict the worker's entire git cache
    // before fetching the new head, as on a different worker.
    std::fs::remove_dir_all(&h.cache).unwrap();
    write_and_commit(
        &h,
        "package main\nfunc Edited() {}\n",
        1_000_000_100,
        "edit",
    );
    index_head(&h, None).await;
    assert_subjects(&h, "main.go", &["edit", "initial"]).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 1,
            incremental: 1,
            reused: 0,
            commits: 2
        }
    );
}

async fn current_facts_key(h: &Harness) -> object_store::path::Path {
    let pool = sqlx::PgPool::connect(&format!("{DEV_POSTGRES}/{}", h.db_name))
        .await
        .unwrap();
    let (repo_id, revision): (i64, String) = sqlx::query_as(
        "SELECT repos.id, shards.revision FROM repos JOIN shards ON shards.id = repos.current_shard_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    object_store::path::Path::from(yg_shard::history_facts_key(repo_id, &revision))
}

async fn current_facts_present(h: &Harness) -> bool {
    let key = current_facts_key(h).await;
    match h.store.head(&key).await {
        Ok(_) => true,
        Err(object_store::Error::NotFound { .. }) => false,
        Err(error) => panic!("checking {key}: {error}"),
    }
}

#[tokio::test]
async fn removing_the_depth_override_rebuilds_complete_history_before_incremental_walks_resume() {
    let h = boot_initial().await;
    write_and_commit(
        &h,
        "package main\nfunc Second() {}\n",
        1_000_000_100,
        "second",
    );
    index_head(&h, Some(1)).await;
    assert_subjects(&h, "main.go", &["second"]).await;
    assert!(
        !current_facts_present(&h).await,
        "shallow facts are incomplete"
    );

    write_and_commit(
        &h,
        "package main\nfunc Third() {}\n",
        1_000_000_200,
        "third",
    );
    index_head(&h, None).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 2,
            incremental: 0,
            reused: 0,
            commits: 4
        }
    );
    assert!(current_facts_present(&h).await);

    write_and_commit(
        &h,
        "package main\nfunc Fourth() {}\n",
        1_000_000_300,
        "fourth",
    );
    index_head(&h, None).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 2,
            incremental: 1,
            reused: 0,
            commits: 5
        }
    );
    compare_with_full(&h).await;
}

#[tokio::test]
async fn missing_or_corrupt_facts_fall_back_to_full_walks_without_affecting_reads() {
    let h = boot_initial().await;
    index_head(&h, None).await;
    let facts = current_facts_key(&h).await;
    assert!(current_facts_present(&h).await);
    h.store
        .put(&facts, "not valid history facts".into())
        .await
        .unwrap();

    // The auxiliary object is not served or read by Verbs.
    assert_subjects(&h, "main.go", &["initial"]).await;
    write_and_commit(
        &h,
        "package main\nfunc Second() {}\n",
        1_000_000_100,
        "second",
    );
    index_head(&h, None).await;
    assert_subjects(&h, "main.go", &["second", "initial"]).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 2,
            incremental: 0,
            reused: 0,
            commits: 3
        }
    );

    // A missing object, such as a revision built before incremental
    // history was deployed, likewise does not prevent a full walk.
    h.store.delete(&current_facts_key(&h).await).await.unwrap();
    write_and_commit(
        &h,
        "package main\nfunc Third() {}\n",
        1_000_000_200,
        "third",
    );
    index_head(&h, None).await;
    assert_subjects(&h, "main.go", &["third", "second", "initial"]).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 3,
            incremental: 0,
            reused: 0,
            commits: 6
        }
    );

    // The successful full walk replaced the missing base with complete
    // facts; the fallback is not a permanent loss of incrementality.
    write_and_commit(
        &h,
        "package main\nfunc Fourth() {}\n",
        1_000_000_300,
        "fourth",
    );
    index_head(&h, None).await;
    assert_eq!(
        walks(&h).await,
        WalkCounts {
            full: 3,
            incremental: 1,
            reused: 0,
            commits: 7
        }
    );
    compare_with_full(&h).await;
}

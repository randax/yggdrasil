//! Persistent worker-local mirrors through real sync and index jobs.
//! Runs against the dev compose stack (see docs/DEVELOPMENT.md).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;
use serde_json::json;

fn append_symbol(repo: &Path, symbol: &str) {
    std::fs::write(
        repo.join("extra.go"),
        format!("package main\n\nfunc {symbol}() {{}}\n"),
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", symbol]);
}

fn has_object(mirror: &Path, oid: &str) -> bool {
    Command::new("git")
        .arg("--git-dir")
        .arg(mirror)
        .args(["cat-file", "-e", oid])
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .expect("git must be installed")
        .status
        .success()
}

async fn assert_searchable(h: &Harness, symbol: &str) {
    let names = search_hit_names(&h.base, symbol).await;
    assert!(
        names.iter().any(|name| name == symbol),
        "{symbol} must be indexed, got: {names:?}"
    );
}

fn two_versions() -> (tempfile::TempDir, PathBuf, String) {
    history_fixture(&[
        FixtureCommit {
            author: "Alice",
            email: "alice@example.com",
            when: 1_000_000_000,
            message: "old version",
            files: &[("main.go", "package main\n\nfunc OldVersion() {}\n")],
        },
        FixtureCommit {
            author: "Alice",
            email: "alice@example.com",
            when: 1_000_000_100,
            message: "current version",
            files: &[("main.go", "package main\n\nfunc CurrentVersion() {}\n")],
        },
    ])
}

async fn history(h: &Harness) -> serde_json::Value {
    h.verb_ok(
        "history",
        json!({"id": format!("file:{}:main.go", h.qualifier())}),
    )
    .await
}

#[tokio::test]
async fn history_reads_commits_and_trees_without_fetching_old_blobs() {
    let h = Harness::boot_around(two_versions()).await;
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap());
    let mirror = only_mirror(&h.cache);
    let old_blob = git(&h.repo_dir, &["rev-parse", "HEAD^:main.go"]);
    let new_blob = git(&h.repo_dir, &["rev-parse", "HEAD:main.go"]);
    assert!(
        !has_object(&mirror, &old_blob),
        "the clone must omit historical blobs"
    );
    assert!(
        !has_object(&mirror, &new_blob),
        "the clone must omit even the current blob"
    );

    assert!(h.indexer.run_once().await.unwrap());
    assert_searchable(&h, "CurrentVersion").await;
    let body = history(&h).await;
    let commits = body["commits"].as_array().expect("a commits array");
    assert_eq!(
        commits.len(),
        2,
        "history must include both commits: {body}"
    );
    assert_eq!(commits[0]["subject"], "current version");
    assert_eq!(commits[1]["subject"], "old version");
    assert!(
        has_object(&mirror, &new_blob),
        "indexing needs the current tree's blob"
    );
    assert!(
        !has_object(&mirror, &old_blob),
        "history must not download older blobs"
    );

    // The incremental fetch must also omit blobs, not only the initial clone.
    append_symbol(&h.repo_dir, "IncrementalBlob");
    let extra_blob = git(&h.repo_dir, &["rev-parse", "HEAD:extra.go"]);
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap());
    assert!(
        !has_object(&mirror, &extra_blob),
        "incremental fetch must stay blobless"
    );
    assert!(h.indexer.run_once().await.unwrap());
    assert_searchable(&h, "IncrementalBlob").await;
    assert!(has_object(&mirror, &extra_blob));
    assert!(!has_object(&mirror, &old_blob));
}

#[tokio::test]
async fn a_server_without_partial_clone_support_indexes_normally() {
    let fixture = two_versions();
    // Override the fixture's defaults explicitly: even developer-global
    // settings must not accidentally enable filtering in this test.
    git(&fixture.1, &["config", "uploadpack.allowFilter", "false"]);
    git(
        &fixture.1,
        &["config", "uploadpack.allowAnySHA1InWant", "false"],
    );

    let h = Harness::boot_around(fixture).await;
    h.add_repo().await;
    h.sync_and_index().await;
    assert_searchable(&h, "CurrentVersion").await;
    let body = history(&h).await;
    assert_eq!(body["commits"].as_array().unwrap().len(), 2, "{body}");

    let old_blob = git(&h.repo_dir, &["rev-parse", "HEAD^:main.go"]);
    assert!(
        has_object(&only_mirror(&h.cache), &old_blob),
        "an unfiltered clone serves all blobs"
    );

    // The full mirror is also usable on a subsequent fetch.
    append_symbol(&h.repo_dir, "FullMirrorFetch");
    h.add_repo().await;
    h.sync_and_index().await;
    assert_searchable(&h, "FullMirrorFetch").await;
}

fn blob_filter(mirror: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(mirror)
        .args(["config", "--get", "remote.origin.partialclonefilter"])
        .output()
        .expect("git must be installed");
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// A server that filters packs but only serves objects it advertised:
/// what protocol v0/v1 enforces without `uploadpack.allowAnySHA1InWant`.
/// The worker's request for the tree's blobs by id is refused, however
/// often it is retried, so the worker must fetch the branches whole.
#[tokio::test]
async fn a_server_refusing_blob_requests_is_indexed_through_a_full_mirror() {
    let fixture = two_versions();
    git(
        &fixture.1,
        &["config", "uploadpack.allowAnySHA1InWant", "false"],
    );
    let h = Harness::boot_around(fixture).await;
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap());
    let mirror = only_mirror(&h.cache);
    let old_blob = git(&h.repo_dir, &["rev-parse", "HEAD^:main.go"]);
    let new_blob = git(&h.repo_dir, &["rev-parse", "HEAD:main.go"]);
    assert_eq!(blob_filter(&mirror).as_deref(), Some("blob:none"));
    assert!(!has_object(&mirror, &new_blob), "the clone is blobless");
    // file:// would negotiate protocol v2, which serves any object.
    // Pin this mirror's transport to the protocol that enforces the rule.
    git(&mirror, &["config", "protocol.version", "0"]);

    assert!(h.indexer.run_once().await.unwrap());
    assert_searchable(&h, "CurrentVersion").await;
    assert!(has_object(&mirror, &new_blob));
    assert!(
        has_object(&mirror, &old_blob),
        "the fallback fetches the branches with all of their blobs"
    );
    assert_eq!(
        blob_filter(&mirror),
        None,
        "the mirror must stay full on later fetches"
    );

    // The next commit's blobs arrive with the ordinary fetch, so the
    // indexer has nothing left to request.
    append_symbol(&h.repo_dir, "AfterFullFallback");
    let extra_blob = git(&h.repo_dir, &["rev-parse", "HEAD:extra.go"]);
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap());
    assert!(has_object(&mirror, &extra_blob));
    assert!(h.indexer.run_once().await.unwrap());
    assert_searchable(&h, "AfterFullFallback").await;
}

#[tokio::test]
async fn a_missing_mirror_is_rebuilt_on_the_next_fetch() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;
    assert_searchable(&h, "Hello").await;

    std::fs::remove_dir_all(only_mirror(&h.cache)).unwrap();
    append_symbol(&h.repo_dir, "AfterEviction");
    h.add_repo().await;
    h.sync_and_index().await;
    assert_searchable(&h, "AfterEviction").await;
}

#[tokio::test]
async fn a_damaged_object_store_is_rebuilt_on_the_next_fetch() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;
    assert_searchable(&h, "Hello").await;

    // Leave HEAD, refs, objects/ and the pack indices intact, so the
    // mirror looks usable to the cheap skeleton probe.
    let mirror = only_mirror(&h.cache);
    let packs: Vec<_> = std::fs::read_dir(mirror.join("objects/pack"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .collect();
    assert!(!packs.is_empty(), "the mirror must contain packed objects");
    for pack in packs {
        std::fs::remove_file(pack).unwrap();
    }

    append_symbol(&h.repo_dir, "AfterDamage");
    h.add_repo().await;
    h.sync_and_index().await;
    assert_searchable(&h, "AfterDamage").await;
}

#[tokio::test]
async fn a_stale_index_worker_fetches_a_new_head_and_its_blobs() {
    let h = Harness::boot_around(two_versions()).await;
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap());

    // The indexer is on another host with its own mirror, initially empty.
    let second_cache = tempfile::tempdir().unwrap();
    let second = yg_index::IndexWorker::new(
        control_plane(&h.db_name).await,
        h.store.clone(),
        second_cache.path(),
    );
    assert!(second.run_once().await.unwrap());
    assert_searchable(&h, "CurrentVersion").await;

    append_symbol(&h.repo_dir, "OnAnotherWorker");
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap());
    let mirror = only_mirror(second_cache.path());
    let head = git(&h.repo_dir, &["rev-parse", "HEAD"]);
    assert!(!has_object(&mirror, &head), "the second worker is stale");

    assert!(second.run_once().await.unwrap());
    assert_searchable(&h, "OnAnotherWorker").await;
    let new_blob = git(&h.repo_dir, &["rev-parse", "HEAD:extra.go"]);
    let old_blob = git(&h.repo_dir, &["rev-parse", "HEAD^^:main.go"]);
    assert!(has_object(&mirror, &head));
    assert!(has_object(&mirror, &new_blob));
    assert!(
        !has_object(&mirror, &old_blob),
        "self-healing fetch must stay blobless"
    );
}

#[tokio::test]
async fn a_shallow_blobless_mirror_indexes_only_the_requested_history() {
    let h = Harness::boot_around(two_versions()).await;
    let response = post_repo(&h.base, json!({"url": h.fixture_url, "depth": 1})).await;
    assert!(response.status().is_success());
    h.sync_and_index().await;
    assert_searchable(&h, "CurrentVersion").await;

    let body = history(&h).await;
    let commits = body["commits"].as_array().expect("a commits array");
    assert_eq!(commits.len(), 1, "depth=1 must limit history: {body}");
    assert_eq!(commits[0]["subject"], "current version");

    let mirror = only_mirror(&h.cache);
    let old_blob = git(&h.repo_dir, &["rev-parse", "HEAD^:main.go"]);
    let new_blob = git(&h.repo_dir, &["rev-parse", "HEAD:main.go"]);
    assert!(has_object(&mirror, &new_blob));
    assert!(!has_object(&mirror, &old_blob));
}

/// Corrupt the final zlib checksum byte of the single-blob pack so
/// cat-file --batch-check can still see its type and size, but reading
/// its bytes (git archive) fails. The pack's trailing Git checksum
/// occupies one object's hash length.
fn corrupt_blob_pack(mirror: &Path, blob: &str) {
    let pack = std::fs::read_dir(mirror.join("objects/pack"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "idx"))
        .find(|idx| {
            let objects = git(mirror, &["verify-pack", "-v", idx.to_str().unwrap()]);
            objects.lines().any(|line| line.starts_with(blob))
        })
        .expect("the indexed blob must be in a pack")
        .with_extension("pack");
    let mut bytes = std::fs::read(&pack).unwrap();
    let checksum_byte = bytes.len() - blob.len() / 2 - 1;
    bytes[checksum_byte] ^= 0xff;

    // Git creates read-only pack files. Replace this file in the cache,
    // not in the served repository, with its damaged contents.
    std::fs::remove_file(&pack).unwrap();
    std::fs::write(pack, bytes).unwrap();
}

#[tokio::test]
async fn corruption_discovered_by_the_indexer_heals_on_retry() {
    let h = Harness::boot_with(&[("main.go", "package main\n\nfunc OriginalBlob() {}\n")]).await;
    h.add_repo().await;
    h.sync_and_index().await;
    assert_searchable(&h, "OriginalBlob").await;
    let blob = git(&h.repo_dir, &["rev-parse", "HEAD:main.go"]);

    // A new revision has fetched successfully; the unchanged old blob
    // is reused. Damage it only now, so this tests the indexer's path
    // rather than the fetch worker's recovery.
    append_symbol(&h.repo_dir, "AfterIndexRetry");
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap());
    let mirror = only_mirror(&h.cache);
    let head = git(&h.repo_dir, &["rev-parse", "HEAD"]);
    corrupt_blob_pack(&mirror, &blob);
    assert!(
        has_object(&mirror, &head),
        "commit-presence probe still succeeds"
    );

    assert!(h.indexer.run_once().await.unwrap());
    let body = admin_status_body(&h.base).await;
    assert_eq!(
        body["repos"][0]["index"]["state"], "retrying",
        "index must refuse to publish a corrupt checkout: {body}"
    );

    // No new fetch job: the index worker itself must heal the cache
    // before its retry, even though its commit was already present.
    let pool = sqlx::PgPool::connect(&format!("{DEV_POSTGRES}/{}", h.db_name))
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET run_after = now() WHERE kind = 'index'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(h.indexer.run_once().await.unwrap());
    assert_searchable(&h, "AfterIndexRetry").await;
}

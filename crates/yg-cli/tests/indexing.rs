//! Indexing pipeline behavior: the syntactic pass over a synced checkout
//! publishes an immutable Shard and surfaces it in `yg admin status`.
//! Runs against the dev compose stack like e2e.rs (see docs/DEVELOPMENT.md).

mod common;

use common::*;

impl Harness {
    /// The repo's `shard` object from admin status.
    async fn shard_status(&self) -> serde_json::Value {
        admin_status_body(&self.base).await["repos"][0]["shard"].clone()
    }

    /// A pool on the harness database, for SQL-level assertions.
    async fn pool(&self) -> sqlx::PgPool {
        sqlx::PgPool::connect(&format!("{DEV_POSTGRES}/{}", self.db_name))
            .await
            .unwrap()
    }

    /// The recorded Shard's (manifest, graph-segment) keys, read from
    /// the one shards row — asserted single so the pair can never
    /// describe two different Shards. The graph key comes from the
    /// layout's one definition rather than being re-encoded here.
    async fn shard_keys(&self) -> (String, String) {
        let rows: Vec<(i64, String, String)> =
            sqlx::query_as("SELECT repo_id, revision, manifest_key FROM shards")
                .fetch_all(&self.pool().await)
                .await
                .unwrap();
        let [(repo_id, revision, manifest_key)] = rows.as_slice() else {
            panic!("these helpers serve single-shard tests; found {rows:?}");
        };
        (
            manifest_key.clone(),
            yg_shard::graph_segment_key(*repo_id, revision),
        )
    }

    /// The recorded Shard's manifest key (single-shard tests only).
    async fn manifest_key(&self) -> String {
        self.shard_keys().await.0
    }

    /// The recorded Shard's graph-segment key (single-shard tests only).
    async fn graph_key(&self) -> String {
        self.shard_keys().await.1
    }

    /// Raw bytes of one Shard object.
    async fn object_bytes(&self, key: &str) -> Vec<u8> {
        use object_store::ObjectStoreExt;
        self.store
            .get(&object_store::path::Path::from(key))
            .await
            .unwrap_or_else(|e| panic!("shard object {key} must exist: {e}"))
            .bytes()
            .await
            .unwrap()
            .to_vec()
    }
}

#[tokio::test]
async fn indexing_a_synced_go_repo_publishes_a_shard_with_symbols_and_counts() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;

    let shard = h.shard_status().await;
    assert!(
        shard["revision"].as_str().is_some_and(|r| !r.is_empty()),
        "an indexed repo must show its Shard revision, got: {shard}"
    );
    // Code: main.go and README.md are File nodes; Hello and main are
    // Symbols, each defined by main.go — plus the CALLS edge main → Hello
    // (4 nodes, 3 edges). History adds the lone commit and its author
    // (Commit + Contributor nodes), the AUTHORED edge, and a TOUCHES edge
    // to each of the two files (2 nodes, 3 edges).
    assert_eq!(shard["nodes"], 6, "got: {shard}");
    assert_eq!(shard["edges"], 6, "got: {shard}");

    assert!(
        !h.indexer.run_once().await.unwrap(),
        "the index queue must be drained after the one job"
    );
}

#[tokio::test]
async fn the_published_manifest_records_the_full_text_segment() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;

    let manifest_key = h.manifest_key().await;
    let manifest: serde_json::Value =
        serde_json::from_slice(&h.object_bytes(&manifest_key).await).expect("the manifest is JSON");
    let segments = &manifest["segments"];

    // A v4 Shard carries both the graph and the full-text segments.
    assert!(
        segments.get(yg_shard::GRAPH_SEGMENT_FILE).is_some(),
        "the graph segment is recorded: {manifest}"
    );
    let fts = &segments[yg_shard::FTS_SEGMENT_FILE];
    assert!(
        fts["sha256"].as_str().is_some_and(|s| s.len() == 64),
        "the full-text segment is recorded with a checksum: {manifest}"
    );
    assert!(
        fts["bytes"].as_u64().is_some_and(|b| b > 0),
        "the full-text segment has a nonzero size: {manifest}"
    );
}

#[tokio::test]
async fn re_indexing_the_same_commit_is_idempotent() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;
    let first = h.shard_status().await;

    // The repo hasn't moved; a re-add re-syncs the same commit and the
    // pipeline indexes it again.
    h.add_repo().await;
    h.sync_and_index().await;

    let second = h.shard_status().await;
    assert_eq!(
        first, second,
        "re-indexing an unchanged commit must change nothing"
    );

    // Idempotent means no second revision was recorded, not merely that
    // the pointer looks the same.
    let (revisions,): (i64,) = sqlx::query_as("SELECT count(*) FROM shards")
        .fetch_one(&h.pool().await)
        .await
        .unwrap();
    assert_eq!(revisions, 1, "one commit, one Shard revision");
}

#[tokio::test]
async fn a_new_commit_publishes_a_new_revision_and_never_mutates_the_old_shard() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;
    let first = h.shard_status().await;

    // Pin the first Shard's bytes before the repo moves on.
    let manifest_key = h.manifest_key().await;
    let graph_key = h.graph_key().await;
    let first_manifest = h.object_bytes(&manifest_key).await;
    let first_graph = h.object_bytes(&graph_key).await;

    // The repo grows a function; sync and index pick it up.
    std::fs::write(
        h.repo_dir.join("main.go"),
        "package main\n\nfunc Hello() string {\n\treturn \"hello\"\n}\n\nfunc Bye() string {\n\treturn \"bye\"\n}\n\nfunc main() {\n\tprintln(Hello())\n}\n",
    )
    .unwrap();
    git(&h.repo_dir, &["add", "."]);
    git(&h.repo_dir, &["commit", "-m", "add Bye"]);
    h.add_repo().await;
    h.sync_and_index().await;

    let second = h.shard_status().await;
    assert_ne!(
        second["revision"], first["revision"],
        "a new commit must publish a new Shard revision"
    );
    // Code grows by one Symbol (Bye) and its DEFINES edge: 5 nodes, 4
    // edges. History now spans two commits by the one author (2 Commit +
    // 1 Contributor nodes; 2 AUTHORED edges) with TOUCHES to main.go and
    // README.md from the first commit and main.go from the second (3
    // TOUCHES) — 3 nodes, 5 edges.
    assert_eq!(second["nodes"], 8, "the new Shard sees Bye, got: {second}");
    assert_eq!(second["edges"], 9, "got: {second}");

    // Both revisions are recorded; the old Shard's objects are untouched.
    let (revisions,): (i64,) = sqlx::query_as("SELECT count(*) FROM shards")
        .fetch_one(&h.pool().await)
        .await
        .unwrap();
    assert_eq!(revisions, 2, "every published revision stays recorded");
    assert_eq!(
        h.object_bytes(&manifest_key).await,
        first_manifest,
        "an existing Shard's manifest must never change"
    );
    assert_eq!(
        h.object_bytes(&graph_key).await,
        first_graph,
        "an existing Shard's graph segment must never change"
    );
}

#[tokio::test]
async fn the_manifest_records_commit_checksums_counts_and_schema_version() {
    use sha2::Digest;

    let h = Harness::boot().await;
    let head = git(&h.repo_dir, &["rev-parse", "HEAD"]);
    h.add_repo().await;
    h.sync_and_index().await;

    let shard = h.shard_status().await;
    let manifest_bytes = h.object_bytes(&h.manifest_key().await).await;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).unwrap();

    assert_eq!(
        manifest["commit"].as_str(),
        Some(head.as_str()),
        "the manifest must name the indexed commit, got: {manifest}"
    );
    assert_eq!(manifest["schema_version"], yg_shard::SCHEMA_VERSION);
    assert_eq!(manifest["pass"], yg_shard::SYNTACTIC_PASS);
    assert_eq!(
        manifest["counts"]["nodes"], shard["nodes"],
        "manifest and status must agree on counts"
    );
    assert_eq!(manifest["counts"]["edges"], shard["edges"]);

    // The recorded checksum must verify the stored segment.
    let segment = &manifest["segments"]["graph.sqlite"];
    let graph_bytes = h.object_bytes(&h.graph_key().await).await;
    assert_eq!(
        segment["sha256"].as_str(),
        Some(hex::encode(sha2::Sha256::digest(&graph_bytes)).as_str()),
        "the manifest checksum must match the stored graph segment"
    );
    assert_eq!(segment["bytes"], graph_bytes.len() as u64);
}

#[tokio::test]
async fn every_edge_row_carries_provenance_and_confidence() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;

    let graph_bytes = h.object_bytes(&h.graph_key().await).await;

    // The graph segment is a queryable SQLite file (RFC 0001 §6).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.sqlite");
    std::fs::write(&path, &graph_bytes).unwrap();
    let graph =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();

    // The schema itself must demand the fields (ADR 0002: carried from
    // day one), not merely happen to fill them.
    let required_not_null: Vec<(String, bool)> = graph
        .prepare("SELECT name, \"notnull\" FROM pragma_table_info('edges') WHERE name IN ('provenance', 'confidence')")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? == 1)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        required_not_null.len(),
        2,
        "edges must have provenance and confidence columns"
    );
    for (column, not_null) in required_not_null {
        assert!(not_null, "{column} must be NOT NULL in the edge schema");
    }

    // And every row must carry meaningful values: a known provenance and
    // a confidence in (0, 1].
    let edges: Vec<(String, String, String, f64)> = graph
        .prepare("SELECT src, dst, provenance, confidence FROM edges")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!edges.is_empty(), "the Go fixture must yield edges");
    for (src, dst, provenance, confidence) in edges {
        // M0 edges are either syntactic (the tree-sitter code graph) or
        // extracted (the git-history TOUCHES/AUTHORED edges, deterministi-
        // cally derived) — never inferred or precise yet.
        assert!(
            provenance == yg_shard::SYNTACTIC_PASS || provenance == "extracted",
            "M0 edge provenance must be syntactic or extracted, \
             got {provenance:?} on {src} → {dst}"
        );
        assert!(
            confidence > 0.0 && confidence <= 1.0,
            "confidence must be in (0, 1], got {confidence} on {src} → {dst}"
        );
    }
}

#[tokio::test]
async fn a_failing_index_job_surfaces_its_error_backs_off_and_recovers() {
    let h = Harness::boot().await;
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap(), "fetch job must run");

    // The worst case: the cache mirror is evicted AND the forge is
    // unreachable, so the worker can neither use nor refetch the mirror.
    std::fs::remove_dir_all(only_mirror(&h.cache)).unwrap();
    let hidden_origin = h.repo_dir.with_file_name("gadgets-offline");
    std::fs::rename(&h.repo_dir, &hidden_origin).unwrap();

    assert!(
        h.indexer
            .run_once()
            .await
            .expect("a failed index run is handled, not an error"),
        "the job must still be claimed"
    );

    let body = admin_status_body(&h.base).await;
    let index = &body["repos"][0]["index"];
    assert_eq!(index["state"], "retrying", "got: {body}");
    assert_eq!(index["attempts"], 1);
    assert!(
        index["last_error"].as_str().is_some_and(|e| !e.is_empty()),
        "the error must say what failed, got: {body}"
    );
    assert_eq!(
        body["repos"][0]["shard"],
        serde_json::Value::Null,
        "no Shard may be published for a failed index"
    );

    assert!(
        !h.indexer.run_once().await.unwrap(),
        "a failed job must not be due again immediately (backoff)"
    );

    // The cause clears (the forge is reachable again); once the backoff
    // elapses, indexing converges on its own by refetching the mirror.
    std::fs::rename(&hidden_origin, &h.repo_dir).unwrap();
    sqlx::query("UPDATE jobs SET run_after = now() WHERE kind = 'index'")
        .execute(&h.pool().await)
        .await
        .unwrap();
    assert!(
        h.indexer.run_once().await.unwrap(),
        "due again after backoff"
    );

    let body = admin_status_body(&h.base).await;
    assert_eq!(body["repos"][0]["index"]["state"], "indexed", "got: {body}");
    assert!(
        body["repos"][0]["shard"]["revision"].as_str().is_some(),
        "recovery must publish the Shard, got: {body}"
    );
}

#[tokio::test]
async fn a_shard_from_an_older_schema_is_requeued_for_reindex_at_worker_boot() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;
    let pool = h.pool().await;

    // A clean index leaves no pending index job.
    let pending = |pool: sqlx::PgPool| async move {
        let (n,): (i64,) =
            sqlx::query_as("SELECT count(*) FROM jobs WHERE kind = 'index' AND state <> 'done'")
                .fetch_one(&pool)
                .await
                .unwrap();
        n
    };
    assert_eq!(pending(pool.clone()).await, 0, "index job settled");

    // Age the current Shard's revision so it no longer ends with this
    // binary's pass+schema suffix — exactly the state a SCHEMA_VERSION
    // bump leaves every previously-published Shard in.
    let aged = sqlx::query("UPDATE shards SET revision = revision || '-pre-deploy'")
        .execute(&pool)
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(aged, 1, "one shard to age");

    // Worker boot notices and queues a re-index — exactly once.
    let queued = h.indexer.requeue_outdated_shards().await.unwrap();
    assert_eq!(queued, 1, "the outdated Shard's repo is queued");
    assert_eq!(pending(pool.clone()).await, 1, "an index job is now due");
    assert_eq!(
        h.indexer.requeue_outdated_shards().await.unwrap(),
        0,
        "a second boot must not double-queue a job already in flight"
    );

    // And the queued job re-indexes to a current-schema Shard.
    assert!(h.indexer.run_once().await.unwrap(), "the re-index runs");
    let revision = h.shard_status().await["revision"]
        .as_str()
        .expect("indexed")
        .to_string();
    assert!(
        revision.ends_with(&yg_shard::syntactic_revision_suffix()),
        "the new Shard carries the current schema suffix, got: {revision}"
    );
    assert_eq!(
        pending(pool).await,
        0,
        "the re-index settled the requeued job"
    );
}

#[tokio::test]
async fn re_indexing_a_published_commit_completes_without_a_checkout() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;

    // The git cache evaporates (cache eviction, fresh worker host) and a
    // new index job arrives for the same, already-published commit. The
    // published Shard answers it — no checkout required.
    std::fs::remove_dir_all(&h.cache).unwrap();
    sqlx::query("INSERT INTO jobs (kind, repo_id) SELECT 'index', id FROM repos")
        .execute(&h.pool().await)
        .await
        .unwrap();

    assert!(
        h.indexer.run_once().await.unwrap(),
        "the re-queued job must be claimed"
    );
    let body = admin_status_body(&h.base).await;
    assert_eq!(
        body["repos"][0]["index"]["state"], "indexed",
        "an already-published revision must complete, not retry, got: {body}"
    );
    assert!(
        body["repos"][0]["shard"]["revision"].as_str().is_some(),
        "got: {body}"
    );
}

#[tokio::test]
async fn an_index_worker_without_the_mirror_fetches_it_itself() {
    let h = Harness::boot().await;
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap(), "fetch job must run");

    // The index job lands on a different worker host: same control plane
    // and object storage, but its own — empty — git cache.
    let other_host_cache = tempfile::tempdir().unwrap();
    let lone_indexer = yg_index::IndexWorker::new(
        control_plane(&h.db_name).await,
        h.store.clone(),
        other_host_cache.path(),
    );
    assert!(
        lone_indexer
            .run_once()
            .await
            .expect("indexing must not error"),
        "the index job must be claimed"
    );

    let body = admin_status_body(&h.base).await;
    assert_eq!(
        body["repos"][0]["index"]["state"], "indexed",
        "a worker without the mirror must fetch it and index, got: {body}"
    );
    // 4 code nodes (2 Files, 2 Symbols) + 2 history nodes (Commit,
    // Contributor).
    assert_eq!(body["repos"][0]["shard"]["nodes"], 6, "got: {body}");
}

#[tokio::test]
async fn a_published_manifest_describing_a_different_commit_fails_closed() {
    use object_store::ObjectStoreExt;

    let h = Harness::boot().await;
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap(), "fetch job must run");

    // Something already squats at this revision's manifest key but
    // describes a different commit — bucket aliasing across deployments,
    // a manual repair gone wrong. Trusting it would record provenance
    // and counts for an artifact this revision never produced.
    let head = git(&h.repo_dir, &["rev-parse", "HEAD"]);
    let (repo_id,): (i64,) = sqlx::query_as("SELECT id FROM repos")
        .fetch_one(&h.pool().await)
        .await
        .unwrap();
    let revision = yg_shard::syntactic_revision(&common::oid(&head));
    let bogus = serde_json::json!({
        "schema_version": yg_shard::SCHEMA_VERSION,
        "commit": "deadbeef00000000000000000000000000000000",
        "pass": yg_shard::SYNTACTIC_PASS,
        "counts": {"nodes": 999, "edges": 999},
        "segments": {}
    });
    h.store
        .put(
            &yg_shard::manifest_key(repo_id, revision.as_str())
                .as_str()
                .into(),
            serde_json::to_vec(&bogus).unwrap().into(),
        )
        .await
        .unwrap();

    assert!(
        h.indexer
            .run_once()
            .await
            .expect("a failed index run is handled, not an error"),
        "the job must still be claimed"
    );
    let body = admin_status_body(&h.base).await;
    assert_eq!(
        body["repos"][0]["shard"],
        serde_json::Value::Null,
        "a manifest that doesn't describe this revision must not be \
         recorded, got: {body}"
    );
    assert!(
        body["repos"][0]["index"]["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("manifest")),
        "the error must point at the manifest, got: {body}"
    );
}

#[tokio::test]
async fn a_published_manifest_missing_its_graph_segment_fails_closed() {
    use object_store::ObjectStoreExt;

    let h = Harness::boot().await;
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap(), "fetch job must run");

    // Right commit, pass, and schema — but no graph segment recorded: a
    // half-copied bucket, or a repair that re-uploaded the manifest
    // without its segment. Trusting it would record a Shard whose only
    // data file doesn't exist, surfacing at first read instead of here.
    let head = git(&h.repo_dir, &["rev-parse", "HEAD"]);
    let (repo_id,): (i64,) = sqlx::query_as("SELECT id FROM repos")
        .fetch_one(&h.pool().await)
        .await
        .unwrap();
    let revision = yg_shard::syntactic_revision(&common::oid(&head));
    let bogus = serde_json::json!({
        "schema_version": yg_shard::SCHEMA_VERSION,
        "commit": head,
        "pass": yg_shard::SYNTACTIC_PASS,
        "counts": {"nodes": 0, "edges": 0},
        "segments": {}
    });
    h.store
        .put(
            &yg_shard::manifest_key(repo_id, revision.as_str())
                .as_str()
                .into(),
            serde_json::to_vec(&bogus).unwrap().into(),
        )
        .await
        .unwrap();

    assert!(
        h.indexer
            .run_once()
            .await
            .expect("a failed index run is handled, not an error"),
        "the job must still be claimed"
    );
    let body = admin_status_body(&h.base).await;
    assert_eq!(
        body["repos"][0]["shard"],
        serde_json::Value::Null,
        "a manifest without its graph segment must not be recorded, got: {body}"
    );
    assert!(
        body["repos"][0]["index"]["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("segment")),
        "the error must point at the missing segment, got: {body}"
    );
}

#[tokio::test]
async fn a_shallow_mirror_that_cannot_reach_the_commit_says_so() {
    let h = Harness::boot().await;
    // Shallow override: the mirror only ever holds the newest commit.
    post_repo(
        &h.base,
        serde_json::json!({"url": h.fixture_url, "depth": 1}),
    )
    .await;
    assert!(h.sync.run_once().await.unwrap(), "fetch job must run");

    // The remote advances — but no new fetch runs — and the cache is
    // evicted. The self-heal fetch can only reach the NEW tip at depth 1;
    // the job's commit is unreachable however often it retries.
    std::fs::write(h.repo_dir.join("extra.go"), "package main\n").unwrap();
    git(&h.repo_dir, &["add", "."]);
    git(&h.repo_dir, &["commit", "-m", "extra"]);
    std::fs::remove_dir_all(&h.cache).unwrap();

    assert!(
        h.indexer
            .run_once()
            .await
            .expect("a failed index run is handled, not an error"),
        "the job must still be claimed"
    );

    let body = admin_status_body(&h.base).await;
    let error = body["repos"][0]["index"]["last_error"]
        .as_str()
        .unwrap_or_default();
    assert!(
        error.contains("after fetching"),
        "the error must say the commit stayed unreachable after the \
         self-heal fetch (not a cryptic git archive failure), got: {body}"
    );
}

#[tokio::test]
async fn a_commit_fetched_mid_index_still_gets_indexed() {
    let h = Harness::boot().await;
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap(), "fetch job must run");

    // A worker claims the index job for the first commit and is slow.
    let control = control_plane(&h.db_name).await;
    let job = control
        .claim_due_index(std::time::Duration::from_secs(60))
        .await
        .unwrap()
        .expect("the queued index job must be claimable");

    // While it grinds, the repo moves on and a fresh fetch lands.
    std::fs::write(
        h.repo_dir.join("extra.go"),
        "package main\n\nfunc Extra() {}\n",
    )
    .unwrap();
    git(&h.repo_dir, &["add", "."]);
    git(&h.repo_dir, &["commit", "-m", "extra"]);
    let new_head = git(&h.repo_dir, &["rev-parse", "HEAD"]);
    h.add_repo().await;
    assert!(h.sync.run_once().await.unwrap(), "second fetch must run");

    // The job carries old failure bookkeeping from earlier attempts.
    sqlx::query("UPDATE jobs SET attempts = 3, last_error = 'old failure' WHERE kind = 'index'")
        .execute(&h.pool().await)
        .await
        .unwrap();

    // The slow worker finishes its (now stale) run and reports it.
    let revision = yg_shard::syntactic_revision(&job.commit);
    let applied = control
        .complete_index(
            &job,
            yg_control::ShardRecord {
                revision: &revision,
                manifest_key: &yg_shard::manifest_key(job.repo_id, revision.as_str()),
                commit_sha: &job.commit,
                provenance_level: yg_shard::SYNTACTIC_PASS,
                node_count: 4,
                edge_count: 2,
            },
        )
        .await
        .unwrap();
    assert!(applied, "the live lease holder's completion must apply");

    // The re-queue is fresh work, not a retry: stale failure bookkeeping
    // must not leak into the status surface or the next backoff.
    let body = admin_status_body(&h.base).await;
    assert_eq!(
        body["repos"][0]["index"]["state"], "queued",
        "a re-queued job must read as queued, got: {body}"
    );
    assert_eq!(body["repos"][0]["index"]["attempts"], 0, "got: {body}");

    // The newer commit must not be lost: indexing converges on it.
    assert!(
        h.indexer.run_once().await.unwrap(),
        "a fetch that landed mid-index must leave index work pending"
    );
    let shard = h.shard_status().await;
    assert!(
        shard["revision"]
            .as_str()
            .is_some_and(|r| r.starts_with(&new_head)),
        "the current Shard must cover the newest synced commit, got: {shard}"
    );
}

/// multi_thread: the yg binary blocks this thread while the in-process
/// server it queries runs on the same test runtime.
#[tokio::test(flavor = "multi_thread")]
async fn yg_admin_status_shows_the_shard_revision_and_counts() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;
    let revision = h.shard_status().await["revision"]
        .as_str()
        .expect("indexed repo has a revision")
        .to_string();

    let status = assert_cmd::Command::cargo_bin("yg")
        .unwrap()
        .env("YG_SERVER", &h.base)
        .env("YG_TOKEN", "ygt_test_token")
        .args(["admin", "status"])
        .assert()
        .success();
    let stdout = String::from_utf8(status.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains(&revision[..12]),
        "the human report must show the Shard revision, got:\n{stdout}"
    );
    assert!(
        stdout.contains("6 nodes") && stdout.contains("6 edges"),
        "the human report must show the graph counts, got:\n{stdout}"
    );
}

/// multi_thread: the yg binary blocks this thread while the in-process
/// HTTP client polls it from the same test runtime.
#[tokio::test(flavor = "multi_thread")]
async fn yg_serve_role_all_indexes_an_added_repo_end_to_end() {
    let (fixture, _repo_dir, fixture_url) = go_fixture_repo();
    let db_name = create_test_db().await;
    let (_server, url) = spawn_yg_serve(&db_name, |cmd| {
        cmd.env("YG_BOOTSTRAP_TOKEN", "ygt_test_token")
            .env("YG_GIT_CACHE", fixture.path().join("git-cache"));
    });

    post_repo(&url, serde_json::json!({"url": fixture_url})).await;

    // The serve process syncs *and indexes* on its own — the issue's
    // demo flow: add a Go repo, watch its Shard appear.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let body = admin_status_body(&url).await;
        let shard = &body["repos"][0]["shard"];
        if shard["revision"].as_str().is_some() {
            // 4 code nodes + 2 history (Commit, Contributor); 3 code edges
            // + AUTHORED + 2 TOUCHES.
            assert_eq!(shard["nodes"], 6, "got: {body}");
            assert_eq!(shard["edges"], 6, "got: {body}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "repo never got indexed; last status: {body}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

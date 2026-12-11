//! MCP Verb failures stay tool results while preserving the engine's
//! client-actionable error categories.

mod common;

use common::*;
use object_store::ObjectStoreExt;
use serde_json::json;

async fn call_tool(h: &Harness, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    call_tool_as(h, TEST_TOKEN, name, arguments).await
}

async fn call_tool_as(
    h: &Harness,
    token: &str,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let response = reqwest::Client::new()
        .post(format!("{}/v1/mcp", h.base))
        .bearer_auth(token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    assert_eq!(status.as_u16(), 200, "MCP returned {status}: {text}");
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("MCP answered non-JSON: {text}"))
}

fn assert_tool_error(body: &serde_json::Value, kind: &str, message_fragment: &str) {
    assert!(
        body.get("error").is_none(),
        "Verb failures are tool results: {body}"
    );
    assert_eq!(body["result"]["isError"], true, "{body}");
    let structured = &body["result"]["structuredContent"];
    assert_eq!(structured["error"]["kind"], kind, "{body}");
    assert!(
        structured["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains(message_fragment)),
        "{body}"
    );
    let text: serde_json::Value = serde_json::from_str(
        body["result"]["content"][0]["text"]
            .as_str()
            .expect("tool error has text content"),
    )
    .expect("tool error text is structured JSON");
    assert_eq!(&text, structured, "text and structured error content agree");
}

#[tokio::test]
async fn verb_tool_errors_preserve_not_found_gone_and_unavailable() {
    let h = Harness::boot().await;
    h.add_repo().await;
    h.sync_and_index().await;

    let not_found = call_tool(
        &h,
        "node",
        json!({"id": "sym:github.com/no/such:main.go#Hello"}),
    )
    .await;
    assert_tool_error(&not_found, "not_found", "no indexed repository");

    let id = format!("file:{}:main.go", h.qualifier());
    let control = control_plane(&h.db_name).await;
    let member = yg_control::MemberName::new("alice").unwrap();
    let token = control
        .issue_member_token(member.clone(), None)
        .await
        .unwrap()
        .token;
    let second_token = control
        .issue_member_token(member, None)
        .await
        .unwrap()
        .token;
    let (status, first) = verb_json(
        post_verb(
            &h.base,
            &token,
            "neighbors",
            json!({ "id": id, "limit": 1, "edge_kinds": ["DEFINES"] }),
        )
        .await,
    )
    .await;
    assert_eq!(status, 200, "{first}");
    let cursor = next_cursor(&first).expect("a second page exists");
    let continuation = json!({"id": id, "cursor": cursor});
    let resumed = call_tool_as(&h, &second_token, "neighbors", continuation.clone()).await;
    assert_eq!(resumed["result"]["isError"], false, "{resumed}");
    let nodes = resumed["result"]["structuredContent"]["nodes"]
        .as_array()
        .expect("a neighbor page contains nodes");
    assert_eq!(nodes.len(), 1);
    assert_ne!(
        nodes[0], first["nodes"][0],
        "a second token can resume the Member's REST cursor through MCP"
    );
    let wrong_requester = call_tool(&h, "neighbors", continuation.clone()).await;

    let pool = sqlx::PgPool::connect(&format!("{DEV_POSTGRES}/{}", h.db_name))
        .await
        .unwrap();
    let (repo_id, commit): (i64, String) = sqlx::query_as("SELECT repo_id, commit_sha FROM shards")
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE shards SET state = 'reclaiming' WHERE repo_id = $1")
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
    let gone = call_tool_as(&h, &second_token, "neighbors", continuation).await;
    assert_tool_error(&gone, "gone", "restart the request without a cursor");
    assert_eq!(wrong_requester, gone);

    let invalid = call_tool(&h, "neighbors", json!({"id": id, "cursor": "garbled"})).await;
    assert_tool_error(&invalid, "bad_request", "invalid cursor");

    let old_revision = format!(
        "{commit}-{}-v{}",
        yg_shard::SYNTACTIC_PASS,
        yg_shard::SCHEMA_VERSION - 1
    );
    let manifest_key = yg_shard::manifest_key(repo_id, &old_revision);
    let manifest = json!({
        "schema_version": yg_shard::SCHEMA_VERSION - 1,
        "commit": commit,
        "pass": yg_shard::SYNTACTIC_PASS,
        "counts": {"nodes": 0, "edges": 0},
        "segments": {}
    });
    h.store
        .put(
            &manifest_key.as_str().into(),
            serde_json::to_vec(&manifest).unwrap().into(),
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE shards SET revision = $1, manifest_key = $2, state = 'published' WHERE repo_id = $3",
    )
        .bind(&old_revision)
        .bind(&manifest_key)
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();

    let unavailable = call_tool(&h, "node", json!({"id": id})).await;
    assert_tool_error(&unavailable, "unavailable", "try again shortly");
}

#[tokio::test]
async fn ambiguous_fuzzy_address_is_a_successful_mcp_tool_result() {
    let h = Harness::boot_with(&[
        ("alpha/service.go", "package alpha\n\nfunc Resolve() {}\n"),
        ("beta/service.go", "package beta\n\nfunc Resolve() {}\n"),
    ])
    .await;
    h.add_repo().await;
    h.sync_and_index().await;
    let repo = h.qualifier();

    let ambiguous = call_tool(&h, "node", json!({"id": "Resolve", "repo": repo})).await;

    assert!(ambiguous.get("error").is_none(), "{ambiguous}");
    assert_eq!(ambiguous["result"]["isError"], false, "{ambiguous}");
    let structured = &ambiguous["result"]["structuredContent"];
    assert_eq!(structured["resolution"], "ambiguous", "{ambiguous}");
    assert_eq!(
        structured["candidates"]
            .as_array()
            .expect("ambiguous result has candidates")
            .len(),
        2
    );
    assert_eq!(structured["total_matches"].as_u64(), Some(2));
}

#[tokio::test]
async fn no_such_symbol_mcp_error_preserves_typed_fuzzy_detail() {
    let h =
        Harness::boot_with(&[("alpha/service.go", "package alpha\n\nfunc Resolve() {}\n")]).await;
    h.add_repo().await;
    h.sync_and_index().await;
    let repo = h.qualifier();

    let missing = call_tool(&h, "node", json!({"id": "Missing", "repo": repo})).await;

    assert_tool_error(&missing, "not_found", "no such symbol");
    assert_eq!(
        missing["result"]["structuredContent"]["error"]["detail"],
        json!({
            "kind": "no_such_symbol",
            "address": {
                "name": "Missing",
                "repo": repo,
            }
        }),
        "{missing}"
    );
}

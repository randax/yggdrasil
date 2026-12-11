use std::{
    collections::{HashMap, hash_map::Entry},
    sync::Mutex,
    time::{Duration, Instant},
};

use super::*;
use crate::{ShardRevision, VerbError};

const TEST_LIFETIME: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub(crate) struct MemoryCursorStore {
    rows: Mutex<HashMap<[u8; 32], Row>>,
}

struct Row {
    binding: CursorBinding,
    state: CursorState,
    expires_at: Instant,
}

impl CursorStore for MemoryCursorStore {
    fn mint<'a>(
        &'a self,
        requester: &'a Requester,
        state: CursorState,
    ) -> CursorStoreFuture<'a, CursorHandle> {
        Box::pin(async move {
            let handle = CursorHandle::generate()?;
            let mut rows = self.rows.lock().unwrap();
            let Entry::Vacant(row) = rows.entry(handle.digest()) else {
                anyhow::bail!("cursor handle collision")
            };
            row.insert(Row {
                binding: binding(requester, state.verb()),
                state,
                expires_at: Instant::now() + TEST_LIFETIME,
            });
            Ok(handle)
        })
    }

    fn resume_neighbors<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, NeighborsCursor> {
        Box::pin(self.resume_state(
            requester,
            CursorVerb::Neighbors,
            input,
            |state| match state {
                CursorState::Neighbors(cursor) => Some(cursor.clone()),
                _ => None,
            },
        ))
    }

    fn resume_history<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, HistoryCursor> {
        Box::pin(
            self.resume_state(requester, CursorVerb::History, input, |state| match state {
                CursorState::History(cursor) => Some(cursor.clone()),
                _ => None,
            }),
        )
    }

    fn resume_search<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, SearchCursor> {
        Box::pin(
            self.resume_state(requester, CursorVerb::Search, input, |state| match state {
                CursorState::Search(cursor) => Some(cursor.clone()),
                _ => None,
            }),
        )
    }
}

impl MemoryCursorStore {
    async fn resume_state<T>(
        &self,
        requester: &Requester,
        verb: CursorVerb,
        input: Option<CursorInput>,
        project: fn(&CursorState) -> Option<T>,
    ) -> Result<Option<T>, VerbError> {
        resume(input, async move |handle| {
            let binding = binding(requester, verb);
            let rows = self.rows.lock().unwrap();
            Ok(rows
                .get(&handle.digest())
                .filter(|row| row.binding == binding && row.expires_at > Instant::now())
                .and_then(|row| project(&row.state)))
        })
        .await
    }
}

#[test]
fn handle_parse_requires_canonical_base64url() {
    let handle = CursorHandle::generate().unwrap();
    let text = handle.to_string();
    assert_eq!(text.len(), HANDLE_LENGTH);
    assert_eq!(text.parse(), Ok(handle));
    assert_eq!(
        serde_json::from_str::<CursorHandle>(&format!("\"{text}\"")).unwrap(),
        handle
    );

    for invalid in [
        "",
        "v1.payload.signature",
        "AAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAB",
        "AAAAAAAAAAAAAAAAAAAA+/ ",
        "AAAAAAAAAAAAAAAAAAAAA=",
        "+AAAAAAAAAAAAAAAAAAAAA",
        "/AAAAAAAAAAAAAAAAAAAAA",
    ] {
        assert_eq!(
            invalid.parse::<CursorHandle>(),
            Err(InvalidCursor),
            "{invalid:?}"
        );
    }
}

#[test]
fn store_contract_mints_distinct_replayable_bound_handles() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        let store = MemoryCursorStore::default();
        let original = Requester::BootstrapAdmin;
        let state = CursorState::History(HistoryCursor {
            repo_id: 1,
            rev: ShardRevision::new("revision".to_string()),
            id: "file:github.com/acme/widgets:main.go".to_string(),
            repo: None,
            path: None,
            since: Some(100),
            after_committed_at: 200,
            after_sha: "abc".to_string(),
        });
        let handle = store.mint(&original, state.clone()).await.unwrap();
        let next = store.mint(&original, state).await.unwrap();
        assert_ne!(handle, next);
        for _ in 0..2 {
            let cursor = store
                .resume_history(&original, Some(handle.into()))
                .await
                .unwrap()
                .expect("expected a history cursor");
            assert_eq!(cursor.rev.as_str(), "revision");
            assert_eq!(cursor.since, Some(100));
            assert_eq!(cursor.after_sha, "abc");
        }

        let member = Requester::Member(yg_control::MemberName::new("bootstrap_admin").unwrap());
        assert!(matches!(
            store.resume_history(&member, Some(handle.into())).await,
            Err(VerbError::ExpiredCursor)
        ));
        assert!(matches!(
            store.resume_neighbors(&original, Some(handle.into())).await,
            Err(VerbError::ExpiredCursor)
        ));
        let unknown = CursorHandle::generate().unwrap();
        assert!(matches!(
            store.resume_history(&original, Some(unknown.into())).await,
            Err(VerbError::ExpiredCursor)
        ));
        store
            .rows
            .lock()
            .unwrap()
            .get_mut(&handle.digest())
            .unwrap()
            .expires_at = Instant::now();
        assert!(matches!(
            store.resume_history(&original, Some(handle.into())).await,
            Err(VerbError::ExpiredCursor)
        ));
        assert!(
            store
                .resume_history(&original, Some(next.into()))
                .await
                .unwrap()
                .is_some()
        );
    });
}

#[test]
fn neighbors_shape_accepts_omissions_and_equivalent_spellings() {
    let cursor = NeighborsCursor {
        repo_id: 1,
        rev: ShardRevision::new("revision".to_string()),
        shape: crate::TraversalShape {
            id: "Hello".to_string(),
            repo: Some(crate::RepoQualifier::new(
                "github.com/acme/widgets".to_string(),
            )),
            path: Some(crate::SearchPath::new("src/".to_string())),
            direction: None,
            edge_kinds: Some(vec!["CALLS".to_string(), "DEFINES".to_string()]),
            depth: None,
        },
        after_depth: 1,
        after: "x".to_string(),
    };
    let mut request = cursor.shape.clone();
    request.repo = None;
    request.path = None;
    request.direction = Some("both".to_string());
    request.edge_kinds = Some(vec!["DEFINES".to_string(), "CALLS".to_string()]);
    request.depth = Some(1);
    assert!(cursor.agrees_with(&request));

    request.direction = Some("out".to_string());
    assert!(!cursor.agrees_with(&request));
    request.direction = None;
    request.path = Some(crate::SearchPath::new("tests/".to_string()));
    assert!(!cursor.agrees_with(&request));
    request.path = None;
    request.id = "World".to_string();
    assert!(!cursor.agrees_with(&request));
}

fn target(repo_id: i64, qualifier: &str) -> crate::search::SearchTarget {
    crate::search::SearchTarget::new(
        repo_id,
        crate::RepoQualifier::new(qualifier.to_string()),
        ShardRevision::new("revision".to_string()),
    )
}

fn search_request() -> crate::SearchRequest {
    crate::SearchRequest {
        query: None,
        kinds: None,
        repos: None,
        mode: None,
        limit: None,
        cursor: None,
    }
}

fn strings(items: &[&str]) -> Option<Vec<String>> {
    Some(items.iter().map(|item| item.to_string()).collect())
}

#[test]
fn search_shape_accepts_omissions_and_equivalent_spellings() {
    let cursor = SearchCursor {
        query: "rate limit".to_string(),
        kinds: Some(vec![yg_shard::NodeKind::Symbol, yg_shard::NodeKind::File]),
        mode: SearchMode::Lexical,
        targets: vec![target(1, "forge/acme/a"), target(2, "forge/acme/b")],
        offset: 10,
    };
    assert!(cursor.agrees_with(&search_request()));

    let mut request = search_request();
    request.query = Some("  rate limit ".to_string());
    request.kinds = strings(&["File", "Symbol", "File"]);
    request.repos = strings(&["forge/acme/b", "forge/acme/a", "forge/acme/b"]);
    request.mode = Some("lexical".to_string());
    assert!(cursor.agrees_with(&request));

    for contradict in [
        |request: &mut crate::SearchRequest| request.query = Some("other".to_string()),
        |request: &mut crate::SearchRequest| request.mode = Some("semantic".to_string()),
        |request: &mut crate::SearchRequest| request.kinds = strings(&["File"]),
        |request: &mut crate::SearchRequest| request.repos = strings(&["forge/acme/a"]),
    ] {
        let mut changed = search_request();
        contradict(&mut changed);
        assert!(!cursor.agrees_with(&changed), "{changed:?}");
    }
}

#[test]
fn an_explicit_kinds_list_contradicts_an_unfiltered_search() {
    let cursor = SearchCursor {
        query: "rate limit".to_string(),
        kinds: None,
        mode: SearchMode::Lexical,
        targets: vec![target(1, "forge/acme/a")],
        offset: 1,
    };
    let mut request = search_request();
    request.kinds = strings(&[]);
    assert!(!cursor.agrees_with(&request));
    request.kinds = strings(&["File"]);
    assert!(!cursor.agrees_with(&request));
}

#[test]
fn history_shape_accepts_omitted_address_and_since() {
    let cursor = HistoryCursor {
        repo_id: 1,
        rev: ShardRevision::new("revision".to_string()),
        id: "Hello".to_string(),
        repo: Some(crate::RepoQualifier::new("forge/acme/a".to_string())),
        path: Some(crate::SearchPath::new("src/".to_string())),
        since: Some(100),
        after_committed_at: 200,
        after_sha: "abc".to_string(),
    };
    let request = |id: &str, repo: Option<&str>, path: Option<&str>| crate::HistoryRequest {
        id: id.to_string(),
        repo: repo.map(|repo| crate::RepoQualifier::new(repo.to_string())),
        path: path.map(|path| crate::SearchPath::new(path.to_string())),
        since: None,
        limit: None,
        cursor: None,
    };
    assert!(cursor.agrees_with(&request("Hello", None, None), None));
    assert!(cursor.agrees_with(
        &request("Hello", Some("forge/acme/a"), Some("src/")),
        Some(100)
    ));

    assert!(!cursor.agrees_with(&request("World", None, None), None));
    assert!(!cursor.agrees_with(&request("Hello", Some("forge/acme/b"), None), None));
    assert!(!cursor.agrees_with(&request("Hello", None, Some("tests/")), None));
    assert!(!cursor.agrees_with(&request("Hello", None, None), Some(101)));
}

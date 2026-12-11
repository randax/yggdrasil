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

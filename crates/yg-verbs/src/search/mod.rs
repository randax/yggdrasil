//! Engine-owned orchestration for the `search` Verb.

use std::sync::Arc;

use yg_control::Requester;

use crate::cursor::{CursorState, CursorStore, SearchCursor, SearchMode};
use crate::engine::{ShardResolver, VerbError};
use crate::{DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT, MIN_PAGE_LIMIT, SearchRequest};

mod fanout;
mod hydrate;
mod merge;
mod types;

pub use types::{
    RepoQualifier, SearchHit, SearchNodeName, SearchPath, SearchSnippet, SearchTarget,
    SearchTargetProvenance, SearchWireResponse, ShardRevision,
};

/// The modes `search` advertises in its input schema: exactly the ones
/// it accepts. Semantic and hybrid join the list when embeddings ship.
pub const SEARCH_MODE_VALUES: &[&str] = &["lexical"];

/// The deepest a search cursor may page and each repository may rank.
const MAX_SEARCH_WINDOW: usize = 1000;

/// The most repositories one search may fan out over.
const MAX_SEARCH_TARGETS: usize = 1000;

/// Maximum number of repository indexes opened and ranked at once.
const MAX_CONCURRENT_SEARCH_FANOUT: usize = 8;

/// Run `search` end to end behind the engine seam.
pub(crate) async fn search<R: ShardResolver + 'static>(
    resolver: Arc<R>,
    cursors: &dyn CursorStore,
    requester: Requester,
    req: SearchRequest,
) -> Result<SearchWireResponse, VerbError> {
    let cursor = cursors.resume_search(&requester, req.cursor).await?;
    if cursor
        .as_ref()
        .is_some_and(|cursor| !cursor.agrees_with(&req))
    {
        return Err(VerbError::ExpiredCursor);
    }
    let limit = req
        .limit
        .map_or(DEFAULT_SEARCH_LIMIT, |limit| limit as usize);
    if !(MIN_PAGE_LIMIT..=MAX_SEARCH_LIMIT).contains(&limit) {
        return Err(VerbError::BadRequest(format!(
            "limit must be between {MIN_PAGE_LIMIT} and {MAX_SEARCH_LIMIT}, got {limit}"
        )));
    }

    let (cursor, target_provenance) = match cursor {
        Some(cursor) => (cursor, SearchTargetProvenance::ResumedFromCursor),
        None => (
            prepare_fresh_search(resolver.as_ref(), req).await?,
            SearchTargetProvenance::FreshlyEnumerated,
        ),
    };
    let SearchCursor {
        query,
        kinds,
        mode,
        targets,
        offset,
    } = cursor;
    let page_limit = merge::clamped_page_limit(offset, limit);
    if targets.is_empty() {
        return Ok(SearchWireResponse {
            hits: vec![],
            next_cursor: None,
        });
    }

    let mut ranked = fanout::rank_targets(
        resolver.clone(),
        targets.clone(),
        query.clone(),
        kinds.clone(),
        target_provenance,
    )
    .await?;
    let all = ranked
        .iter_mut()
        .flat_map(|repo| std::mem::take(&mut repo.hits))
        .collect();
    let (mut page, has_more) = merge::merge_paginate(all, offset, page_limit);
    let page_repos = hydrate::retain_page_repos(ranked, &page);
    hydrate::hydrate_snippets(resolver, page_repos, target_provenance, &query, &mut page).await;

    let next_cursor = if has_more && offset + page_limit < MAX_SEARCH_WINDOW {
        let state = CursorState::Search(SearchCursor {
            query,
            kinds,
            mode,
            targets,
            offset: offset + page_limit,
        });
        Some(
            cursors
                .mint(&requester, state)
                .await
                .map_err(VerbError::Internal)?,
        )
    } else {
        None
    };
    Ok(SearchWireResponse {
        hits: page,
        next_cursor,
    })
}

async fn prepare_fresh_search(
    resolver: &impl ShardResolver,
    req: SearchRequest,
) -> Result<SearchCursor, VerbError> {
    let query = match req.query.as_deref().map(str::trim) {
        Some(query) if !query.is_empty() => query.to_string(),
        _ => {
            return Err(VerbError::BadRequest(
                "search needs a non-empty query".to_string(),
            ));
        }
    };
    // Query text is stored in JSONB, which cannot represent a NUL character.
    if query.contains('\0') {
        return Err(VerbError::BadRequest(
            "search query must not contain a NUL character".to_string(),
        ));
    }
    let targets = fanout::resolve_search_targets(resolver, req.repos.as_deref()).await?;
    let mode = req.mode.as_deref().unwrap_or("lexical");
    let Some(mode) = accepted_mode(mode) else {
        return Err(VerbError::BadRequest(format!(
            "search mode {mode:?} is not available; only \"lexical\" is supported (semantic and hybrid arrive with embeddings)"
        )));
    };
    let kinds = fanout::parse_search_kinds(req.kinds.as_deref()).map_err(VerbError::BadRequest)?;
    Ok(SearchCursor {
        query,
        kinds,
        mode,
        targets: fanout::dedup_targets(targets),
        offset: 0,
    })
}

/// The mode a spelling names, if `search` accepts it.
fn accepted_mode(mode: &str) -> Option<SearchMode> {
    match mode {
        "lexical" => Some(SearchMode::Lexical),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_advertised_modes_are_exactly_the_accepted_ones() {
        let unadvertised = ["semantic", "hybrid", "future-mode"];
        for mode in SEARCH_MODE_VALUES.iter().copied().chain(unadvertised) {
            assert_eq!(
                SEARCH_MODE_VALUES.contains(&mode),
                accepted_mode(mode).is_some(),
                "{mode}"
            );
        }
    }

    struct EmptyResolver;

    impl ShardResolver for EmptyResolver {
        async fn resolve(
            &self,
            _: &str,
            _: Option<crate::PinnedShard>,
        ) -> Result<crate::ResolvedShard, crate::ResolveError> {
            Err(crate::ResolveError::UnknownRepo)
        }

        async fn resolve_search_target(
            &self,
            _: &RepoQualifier,
        ) -> Result<SearchTarget, crate::ResolveError> {
            Err(crate::ResolveError::UnknownRepo)
        }

        async fn indexed_search_targets(&self) -> Result<Vec<SearchTarget>, crate::ResolveError> {
            Ok(vec![])
        }

        async fn resolve_fts(
            &self,
            _: &SearchTarget,
            provenance: SearchTargetProvenance,
        ) -> Result<crate::ResolvedFts, crate::ResolveError> {
            assert_eq!(provenance, SearchTargetProvenance::ResumedFromCursor);
            Err(crate::ResolveError::RevisionMissing(anyhow::anyhow!(
                "cursor target vanished"
            )))
        }
    }

    #[test]
    fn search_rejects_queries_that_postgres_cannot_store() {
        let req = serde_json::from_value(serde_json::json!({ "query": "term\0" })).unwrap();
        let outcome = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(prepare_fresh_search(&EmptyResolver, req));
        assert!(matches!(outcome, Err(VerbError::BadRequest(message)) if message.contains("NUL")));
    }

    #[test]
    fn vanished_cursor_target_expires_the_cursor() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let store = crate::cursor::MemoryCursorStore::default();
            let requester = Requester::BootstrapAdmin;
            let handle = store
                .mint(
                    &requester,
                    CursorState::Search(SearchCursor {
                        query: "query".to_string(),
                        kinds: None,
                        mode: SearchMode::Lexical,
                        targets: vec![SearchTarget::new(
                            1,
                            RepoQualifier::new("vanished".to_string()),
                            ShardRevision::new("revision".to_string()),
                        )],
                        offset: 0,
                    }),
                )
                .await
                .expect("mint");
            let outcome = search(
                Arc::new(EmptyResolver),
                &store,
                requester,
                SearchRequest {
                    query: None,
                    kinds: None,
                    repos: None,
                    mode: None,
                    limit: None,
                    cursor: Some(handle.into()),
                },
            )
            .await;
            assert!(matches!(outcome, Err(VerbError::ExpiredCursor)));
        });
    }
}

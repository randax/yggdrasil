//! The `search` Verb endpoint, kept as a thin transport over the engine.

use std::sync::Arc;

use crate::AppState;
use crate::error::ApiError;
use crate::wire::{Wire, WireJson};
use axum::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use yg_control::Requester;

/// `POST /v1/verbs/search` (RFC 0001 §7): lexical search over indexed repos.
pub(crate) async fn verb_search(
    State(state): State<Arc<AppState>>,
    Extension(requester): Extension<Requester>,
    WireJson(req): WireJson<yg_verbs::SearchRequest>,
) -> Result<Response, ApiError> {
    let response = state.search(requester, req).await?;
    Ok(Wire(response).into_response())
}

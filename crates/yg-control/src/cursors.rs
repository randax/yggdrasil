//! Postgres persistence for short-lived Verb continuations.

use serde::{Serialize, de::DeserializeOwned};
use sqlx::types::Json;

use crate::{ControlPlane, Requester};

const CURSOR_LIFETIME_SECONDS: f64 = 3600.0;

fn requester_columns(requester: &Requester) -> (&'static str, Option<&str>) {
    match requester {
        Requester::BootstrapAdmin => ("bootstrap_admin", None),
        Requester::Member(member) => ("member", Some(member.as_str())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewFingerprint(&'static str);

impl ViewFingerprint {
    /// Until Member views are implemented, all callers can see every indexed repo.
    pub const fn all_indexed_repositories() -> Self {
        Self("all_indexed_repositories")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorVerb {
    Neighbors,
    History,
    Search,
}

impl CursorVerb {
    fn as_str(self) -> &'static str {
        match self {
            Self::Neighbors => "neighbors",
            Self::History => "history",
            Self::Search => "search",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorBinding {
    pub requester: Requester,
    pub view: ViewFingerprint,
    pub verb: CursorVerb,
}

#[derive(Debug, thiserror::Error)]
pub enum CursorReadError {
    #[error("stored cursor state could not be decoded")]
    InvalidState,
    #[error(transparent)]
    Database(sqlx::Error),
}

impl ControlPlane {
    /// Insert a continuation. A digest collision leaves the old row intact.
    pub async fn insert_cursor<T: Serialize + Sync>(
        &self,
        digest: &[u8; 32],
        binding: &CursorBinding,
        state: &T,
    ) -> Result<bool, sqlx::Error> {
        let (kind, member) = requester_columns(&binding.requester);
        let inserted = sqlx::query(
            "INSERT INTO cursors
                 (handle_sha256, requester_kind, member, view_fingerprint, verb, state, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, now() + make_interval(secs => $7))
             ON CONFLICT (handle_sha256) DO NOTHING",
        )
        .bind(digest.as_slice())
        .bind(kind)
        .bind(member)
        .bind(binding.view.0)
        .bind(binding.verb.as_str())
        .bind(Json(state))
        .bind(CURSOR_LIFETIME_SECONDS)
        .execute(&self.pool)
        .await?;
        Ok(inserted.rows_affected() == 1)
    }

    /// Read a live continuation only if every binding matches.
    pub async fn resume_cursor<T: DeserializeOwned + Send + Unpin + 'static>(
        &self,
        digest: &[u8; 32],
        binding: &CursorBinding,
    ) -> Result<Option<T>, CursorReadError> {
        let (kind, member) = requester_columns(&binding.requester);
        let state = sqlx::query_scalar::<_, Json<T>>(
            "SELECT state FROM cursors
             WHERE handle_sha256 = $1
               AND requester_kind = $2
               AND member IS NOT DISTINCT FROM $3
               AND view_fingerprint = $4
               AND verb = $5
               AND expires_at > now()",
        )
        .bind(digest.as_slice())
        .bind(kind)
        .bind(member)
        .bind(binding.view.0)
        .bind(binding.verb.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| match error {
            // The sole selected column is the non-null JSONB state.
            sqlx::Error::ColumnDecode { .. } => CursorReadError::InvalidState,
            error => CursorReadError::Database(error),
        })?;
        Ok(state.map(|Json(state)| state))
    }

    /// Sweep continuations that can no longer be resumed.
    pub async fn delete_expired_cursors(&self) -> Result<u64, sqlx::Error> {
        let deleted = sqlx::query("DELETE FROM cursors WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        Ok(deleted.rows_affected())
    }
}

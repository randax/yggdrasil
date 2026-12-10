//! Repository polling, validators, and fetch scheduling.

use crate::ControlPlane;
use crate::forges::ForgeUrl;
use crate::jobs::{JobKind, enqueue_job_unless_in_flight};

/// An opaque HTTP entity tag, preserved byte-for-byte for `If-None-Match`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollEtag(Vec<u8>);

impl PollEtag {
    pub fn new(value: impl Into<Vec<u8>>) -> Self {
        Self(value.into())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl sqlx::Type<sqlx::Postgres> for PollEtag {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <Vec<u8> as sqlx::Type<sqlx::Postgres>>::type_info()
    }

    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
        <Vec<u8> as sqlx::Type<sqlx::Postgres>>::compatible(ty)
    }
}

impl<'row> sqlx::Decode<'row, sqlx::Postgres> for PollEtag {
    fn decode(value: sqlx::postgres::PgValueRef<'row>) -> Result<Self, sqlx::error::BoxDynError> {
        Ok(Self(<Vec<u8> as sqlx::Decode<sqlx::Postgres>>::decode(
            value,
        )?))
    }
}

/// An opaque HTTP `Last-Modified` value, preserved for `If-Modified-Since`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollLastModified(Vec<u8>);

impl PollLastModified {
    pub fn new(value: impl Into<Vec<u8>>) -> Self {
        Self(value.into())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl sqlx::Type<sqlx::Postgres> for PollLastModified {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <Vec<u8> as sqlx::Type<sqlx::Postgres>>::type_info()
    }

    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
        <Vec<u8> as sqlx::Type<sqlx::Postgres>>::compatible(ty)
    }
}

impl<'row> sqlx::Decode<'row, sqlx::Postgres> for PollLastModified {
    fn decode(value: sqlx::postgres::PgValueRef<'row>) -> Result<Self, sqlx::error::BoxDynError> {
        Ok(Self(<Vec<u8> as sqlx::Decode<sqlx::Postgres>>::decode(
            value,
        )?))
    }
}

/// The conditional-request validators stored for one repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollValidators {
    pub etag: Option<PollEtag>,
    pub last_modified: Option<PollLastModified>,
}

/// A full Git commit object id observed by a repository-head poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollHeadSha(String);

impl PollHeadSha {
    pub fn parse(value: impl Into<String>) -> Result<Self, InvalidPollHeadSha> {
        let value = value.into();
        if value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Ok(Self(value))
        } else {
            Err(InvalidPollHeadSha(value))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for PollHeadSha {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl sqlx::Type<sqlx::Postgres> for PollHeadSha {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <String as sqlx::Type<sqlx::Postgres>>::type_info()
    }

    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
        <String as sqlx::Type<sqlx::Postgres>>::compatible(ty)
    }
}

impl<'row> sqlx::Decode<'row, sqlx::Postgres> for PollHeadSha {
    fn decode(value: sqlx::postgres::PgValueRef<'row>) -> Result<Self, sqlx::error::BoxDynError> {
        let value = <String as sqlx::Decode<sqlx::Postgres>>::decode(value)?;
        Self::parse(value).map_err(Into::into)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid poll head sha {0:?}")]
pub struct InvalidPollHeadSha(String);

/// What a successful conditional request established about the remote head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollHeadObservation {
    NotModified,
    Head(PollHeadSha),
}

/// The atomic result of persisting a poll and reconciling its observed head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollRecordOutcome {
    Unchanged,
    FetchQueued,
    FetchPending,
}

/// A repo the poll loop has claimed for a default-branch head check
/// (RFC 0001 §3): everything needed to make the cheap conditional request
/// and, on a moved head, enqueue a fetch. Claiming advances the repo's
/// `next_poll_at` by one jittered interval, so two Sync workers never
/// poll the same repo in one cycle.
#[derive(Debug, sqlx::FromRow)]
pub struct DuePoll {
    pub repo_id: i64,
    pub slug: String,
    /// The forge row, keying the per-forge rate budget.
    pub forge_id: i64,
    /// Forge kind, e.g. `github` — selects the worker's forge adapter.
    pub forge_kind: String,
    /// Forge root; the clone URL is `{base_url}/{slug}`.
    pub base_url: ForgeUrl,
    /// REST API root for Forge-specific polling; absent for generic git.
    pub api_root: Option<ForgeUrl>,
    /// Env var holding the Forge token, if the forge has one.
    pub token_env: Option<String>,
    /// Shallow-clone override; `None` = full history.
    pub fetch_depth: Option<i32>,
    /// Per-repo polling interval override, if configured.
    pub poll_interval_seconds: Option<i32>,
    /// The repo's sync position — the commit a moved head is compared
    /// against. Never NULL: the claim gates on it.
    pub synced_commit: String,
    /// Conditional requests per minute allowed against this forge.
    pub rate_budget: i32,
    /// Seconds this repo was overdue when claimed for polling.
    pub poll_lag_seconds: f64,
    poll_etag: Option<PollEtag>,
    poll_last_modified: Option<PollLastModified>,
    poll_observed_head: Option<PollHeadSha>,
    poll_observed_head_was_invalid: bool,
}

impl DuePoll {
    /// The persisted validators to present on this poll.
    pub fn validators(&self) -> PollValidators {
        PollValidators {
            etag: self.poll_etag.clone(),
            last_modified: self.poll_last_modified.clone(),
        }
    }

    /// The last moved head whose fetch has not yet been queued.
    pub fn observed_head(&self) -> Option<&PollHeadSha> {
        self.poll_observed_head.as_ref()
    }
}

impl ControlPlane {
    /// Claim the most-overdue repo for a poll, advancing its `next_poll_at`
    /// by one jittered interval — in `[interval, interval·(1 + jitter)]`,
    /// the spread keeping a forge's repos off lockstep. `FOR UPDATE SKIP
    /// LOCKED` lets parallel Sync workers each claim a different repo;
    /// advancing the schedule at claim time is the claim, so a crashed
    /// poll just costs one skipped cycle. Only synced repos are eligible
    /// — a repo's first fetch is queued at registration, so there is
    /// nothing to compare a head against before it lands. The per-repo
    /// `poll_interval_seconds` overrides the default. Returns `None` when
    /// nothing is due.
    pub async fn claim_due_poll(
        &self,
        default_interval: std::time::Duration,
        jitter_fraction: f64,
    ) -> anyhow::Result<Option<DuePoll>> {
        let mut tx = self.pool.begin().await?;
        let row: Option<DuePoll> = sqlx::query_as(
            "WITH due AS (
                 SELECT r.id,
                        r.poll_observed_head IS NOT NULL
                            AND r.poll_observed_head !~ '^[0-9A-Fa-f]{40}$'
                            AS poll_observed_head_was_invalid,
                        greatest(extract(epoch FROM now() - r.next_poll_at), 0)::float8
                            AS poll_lag_seconds
                 FROM repos r
                 WHERE r.discovery_state = 'included'
                   AND r.last_synced_commit IS NOT NULL
                   AND r.next_poll_at <= now()
                 ORDER BY r.next_poll_at
                 FOR UPDATE SKIP LOCKED
                 LIMIT 1
             )
             UPDATE repos r
             SET next_poll_at = now()
                 + make_interval(secs => coalesce(r.poll_interval_seconds, $1)
                                         * (1 + $2 * random())),
                 poll_observed_head = CASE
                     WHEN due.poll_observed_head_was_invalid THEN NULL
                     ELSE r.poll_observed_head
                 END
             FROM due, forges f
             WHERE r.id = due.id AND f.id = r.forge_id
             RETURNING r.id AS repo_id, r.slug, f.id AS forge_id,
                       f.kind AS forge_kind, f.base_url, f.api_root, f.token_env, r.fetch_depth,
                       r.poll_interval_seconds,
                       r.last_synced_commit AS synced_commit, f.rate_budget,
                       due.poll_lag_seconds, r.poll_etag, r.poll_last_modified,
                       r.poll_observed_head, due.poll_observed_head_was_invalid",
        )
        .bind(default_interval.as_secs_f64())
        .bind(jitter_fraction)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(due) = row.as_ref()
            && due.poll_observed_head_was_invalid
        {
            eprintln!(
                "warning: discarded invalid persisted poll head for repository {} ({})",
                due.repo_id, due.slug
            );
        }
        tx.commit().await?;
        Ok(row)
    }

    /// Reschedule a repo's next poll `delay` from now, overriding the
    /// interval the claim set. The poll loop calls this when it must skip
    /// a due repo it has already claimed — the forge is over its rate
    /// budget or cooling down — so the repo retries when a request is
    /// available again rather than waiting a full interval.
    pub async fn defer_poll(&self, repo_id: i64, delay: std::time::Duration) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE repos SET next_poll_at = now() + make_interval(secs => $2) WHERE id = $1",
        )
        .bind(repo_id)
        .bind(delay.as_secs_f64())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist one successful HTTP poll and atomically reconcile its latest
    /// observed head with the current sync position. A moved head remains
    /// stored while an older fetch is in flight, so a later 304 can retry the
    /// enqueue without losing the move behind its validators.
    pub async fn record_poll_observation(
        &self,
        repo_id: i64,
        validators: &PollValidators,
        observation: &PollHeadObservation,
    ) -> anyhow::Result<PollRecordOutcome> {
        let mut tx = self.pool.begin().await?;
        let observed_head = match observation {
            PollHeadObservation::NotModified => None,
            PollHeadObservation::Head(head) => Some(head.as_str()),
        };
        let row: Option<(bool, Option<PollHeadSha>, Option<String>, bool)> = sqlx::query_as(
            "WITH target AS (
                 SELECT id,
                        poll_observed_head IS NOT NULL
                            AND poll_observed_head !~ '^[0-9A-Fa-f]{40}$'
                            AS poll_observed_head_was_invalid
                 FROM repos
                 WHERE id = $1
                 FOR UPDATE
             )
             UPDATE repos r
             SET poll_etag = $2,
                 poll_last_modified = $3,
                 poll_observed_head = CASE
                     WHEN $4 IS NOT NULL THEN $4
                     WHEN target.poll_observed_head_was_invalid THEN NULL
                     ELSE r.poll_observed_head
                 END
             FROM target
             WHERE r.id = target.id
             RETURNING r.discovery_state = 'included', r.poll_observed_head,
                       r.last_synced_commit, target.poll_observed_head_was_invalid",
        )
        .bind(repo_id)
        .bind(validators.etag.as_ref().map(PollEtag::as_bytes))
        .bind(
            validators
                .last_modified
                .as_ref()
                .map(PollLastModified::as_bytes),
        )
        .bind(observed_head)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((included, observed_head, synced_commit, observed_head_was_invalid)) = row else {
            tx.commit().await?;
            return Ok(PollRecordOutcome::Unchanged);
        };
        if observed_head_was_invalid {
            eprintln!("warning: discarded invalid persisted poll head for repository {repo_id}");
        }
        let moved = observed_head
            .as_ref()
            .zip(synced_commit.as_deref())
            .is_some_and(|(observed, synced)| observed.as_str() != synced);
        let queued = if included && moved {
            enqueue_job_unless_in_flight(&mut tx, JobKind::Fetch, repo_id).await?
        } else {
            false
        };
        if !moved || queued {
            sqlx::query("UPDATE repos SET poll_observed_head = NULL WHERE id = $1")
                .bind(repo_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(if queued {
            PollRecordOutcome::FetchQueued
        } else if included && moved {
            PollRecordOutcome::FetchPending
        } else {
            PollRecordOutcome::Unchanged
        })
    }
}

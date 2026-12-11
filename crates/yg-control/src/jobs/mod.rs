//! Job queue types and shared queue operations.

mod fetch;
mod index;
mod leased_job;

pub use leased_job::LeasedJob;

use anyhow::Context;
use yg_oid::ObjectId;

use crate::ControlPlane;
use crate::forges::ForgeUrl;
use crate::metrics::JobTimer;

/// Where an unfinished job sits in the queue. Settled jobs are `done` in
/// storage, which status queries filter out, so it has no variant here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum InFlightJobState {
    Queued,
    Leased,
}

impl InFlightJobState {
    #[cfg(test)]
    const ALL: [Self; 2] = [Self::Queued, Self::Leased];

    #[cfg(test)]
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Leased => "leased",
        }
    }
}

/// The job queue's kind vocabulary. Mirrored by the `jobs_kind_check`
/// constraint (migration 0011), so a typo can't mint a row no claim
/// query will ever match; a new kind lands as a variant here plus a
/// migration extending the constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Fetch,
    Index,
}

impl JobKind {
    /// Every kind, in one place, so tests can assert the database
    /// constraint accepts exactly this vocabulary.
    pub const ALL: [JobKind; 2] = [JobKind::Fetch, JobKind::Index];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fetch => "fetch",
            Self::Index => "index",
        }
    }

    fn from_database(value: &str) -> Option<Self> {
        match value {
            "fetch" => Some(Self::Fetch),
            "index" => Some(Self::Index),
            _ => None,
        }
    }
}

/// A fetch job a worker holds the lease on, with everything needed to
/// run it: where to clone from and how.
#[derive(sqlx::FromRow)]
pub struct LeasedFetch {
    pub job_id: i64,
    pub repo_id: i64,
    /// Failures so far (0 on the first run).
    pub attempts: i32,
    pub slug: String,
    /// Shallow-clone override; `None` = full history.
    pub fetch_depth: Option<i32>,
    /// Forge kind, e.g. `github` — selects the worker's forge adapter.
    pub forge_kind: String,
    /// Forge root; the clone URL is `{base_url}/{slug}`.
    pub base_url: ForgeUrl,
    /// Env var holding the Forge token, if the forge has one.
    pub token_env: Option<String>,
    /// Opaque fencing token for this claim. `complete_fetch`/`fail_fetch`
    /// only apply while it still matches — a worker that outlived its
    /// lease (the job was re-claimed) has its result discarded.
    #[sqlx(try_from = "String")]
    lease_token: LeaseToken,
    claim_latency_seconds: f64,
}

/// The claim's fencing token. The token is the lease deadline's text
/// rendering, so a successful renewal mints a new one; interior
/// mutability lets the heartbeat swap it in while the work future holds
/// a shared borrow of the same leased job. The mutex is uncontended —
/// one worker task renews and settles sequentially — and no code panics
/// while holding it, so poisoning is unreachable.
pub struct LeaseToken(std::sync::Mutex<String>);

impl LeaseToken {
    fn current(&self) -> String {
        self.0.lock().expect("lease token lock poisoned").clone()
    }

    fn replace(&self, token: String) {
        *self.0.lock().expect("lease token lock poisoned") = token;
    }
}

impl From<String> for LeaseToken {
    fn from(token: String) -> Self {
        Self(std::sync::Mutex::new(token))
    }
}

/// An index job a worker holds the lease on: which repo to index, the
/// commit its sync position points at, and where to clone from — an
/// indexing worker whose local cache lacks the mirror fetches it itself.
#[derive(sqlx::FromRow)]
pub struct LeasedIndex {
    pub job_id: i64,
    pub repo_id: i64,
    /// Failures so far (0 on the first run).
    pub attempts: i32,
    pub slug: String,
    /// The commit to index — the repo's sync position at claim time. A
    /// stored value that is not an object id fails the claim's row decode.
    #[sqlx(try_from = "String")]
    pub commit: ObjectId,
    /// Forge kind, e.g. `github` — selects the worker's forge adapter.
    pub forge_kind: String,
    /// Forge root; the clone URL is `{base_url}/{slug}`.
    pub base_url: ForgeUrl,
    /// Env var holding the Forge token, if the forge has one.
    pub token_env: Option<String>,
    /// Shallow-clone override; `None` = full history.
    pub fetch_depth: Option<i32>,
    /// Opaque fencing token; see [`LeasedFetch::lease_token`].
    #[sqlx(try_from = "String")]
    lease_token: LeaseToken,
    claim_latency_seconds: f64,
}

impl ControlPlane {
    /// Refresh queue-depth gauges from Postgres, the source of truth
    /// shared by API-only and worker-only processes.
    pub async fn refresh_job_queue_depths(&self) -> anyhow::Result<()> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT kind, count(*)::bigint
             FROM jobs
             WHERE state <> 'done'
             GROUP BY kind",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut depths = [0_u64; JobKind::ALL.len()];
        for (raw_kind, depth) in rows {
            let kind = JobKind::from_database(&raw_kind)
                .with_context(|| format!("unknown job kind in queue: {raw_kind}"))?;
            let depth = u64::try_from(depth).context("job queue depth cannot be negative")?;
            let index = JobKind::ALL
                .iter()
                .position(|candidate| *candidate == kind)
                .expect("every parsed job kind is in JobKind::ALL");
            depths[index] = depth;
        }
        for (kind, depth) in JobKind::ALL.into_iter().zip(depths) {
            self.metrics.set_queue_depth(kind, depth);
        }
        Ok(())
    }

    /// Start a typed duration/outcome observation for worker execution.
    pub fn start_job(&self, kind: JobKind) -> JobTimer {
        self.metrics.start_job(kind)
    }

    /// Push a leased job's deadline out by `lease` from now, but only
    /// while the caller still holds the lease — after reclamation the old
    /// token matches nothing, so a lapsed worker cannot resurrect its
    /// claim. The new deadline is a new fencing token (the token is the
    /// deadline's text rendering); a successful renewal swaps it into the
    /// job so the eventual settle still matches.
    ///
    /// A renewal that commits but whose response is lost leaves the
    /// worker holding the stale token: its next renewal reads as fenced
    /// and its result is discarded at settle, even though no one took
    /// the job. That fails safe — the job re-runs at lease expiry — and
    /// is accepted; distinguishing it would need a token that survives
    /// the round trip (a fence counter column).
    async fn renew_leased_job(
        &self,
        job_id: i64,
        lease_token: &LeaseToken,
        lease: std::time::Duration,
    ) -> anyhow::Result<bool> {
        let renewed: Option<(String,)> = sqlx::query_as(
            "UPDATE jobs
             SET lease_until = now() + make_interval(secs => $2)
             WHERE id = $1 AND state = 'leased' AND lease_until::text = $3
             RETURNING lease_until::text",
        )
        .bind(job_id)
        .bind(lease.as_secs_f64())
        .bind(lease_token.current())
        .fetch_optional(&self.pool)
        .await?;
        match renewed {
            Some((token,)) => {
                lease_token.replace(token);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Remove terminal job rows finished longer ago than `retention`.
    /// Nothing reads a terminal row (`yg admin status` joins only
    /// non-done jobs), so without retention they accumulate forever for
    /// no one. Rows still in flight (or re-queued) carry no
    /// `finished_at` and are never touched. Returns how many rows were
    /// removed.
    pub async fn delete_terminal_jobs_past_retention(
        &self,
        retention: std::time::Duration,
    ) -> anyhow::Result<u64> {
        let deleted = sqlx::query(
            "DELETE FROM jobs
             WHERE state = 'done'
               AND finished_at < now() - make_interval(secs => $1)",
        )
        .bind(retention.as_secs_f64())
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(deleted)
    }

    async fn release_leased_job(
        &self,
        job_id: i64,
        lease_token: &LeaseToken,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let released = settle_leased_job(&mut tx, job_id, lease_token, false).await?;
        tx.commit().await?;
        Ok(released)
    }

    /// Re-queue a leased job with exponential backoff (30s doubling per
    /// attempt, capped at an hour), keeping the error for `yg admin
    /// status`. Lease-fenced like completion: `false` means the lease had
    /// lapsed and the failure was discarded.
    async fn fail_leased_job(
        &self,
        job_id: i64,
        lease_token: &LeaseToken,
        error: &str,
    ) -> anyhow::Result<bool> {
        let applied = sqlx::query(
            "UPDATE jobs
             SET state = 'queued', lease_until = NULL,
                 attempts = attempts + 1, last_error = $2,
                 run_after = now()
                     + make_interval(secs => least(30 * 2 ^ least(attempts, 7), 3600))
             WHERE id = $1 AND state = 'leased' AND lease_until::text = $3",
        )
        .bind(job_id)
        .bind(error)
        .bind(lease_token.current())
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1;
        Ok(applied)
    }
}

/// The one lease-claim query, shared by every job kind so the claim
/// protocol can't drift between kinds. `$1` is the lease in seconds.
/// `state <> 'done'` looks implied by the queued-or-expired OR (done
/// rows have lease_until NULL), but the planner needs the partial index
/// predicate verbatim to use jobs_claim_scan. The lease_until::text
/// rendering is the fencing token settle/fail compare against. Kind,
/// an extra due-predicate (over jobs `j` and repos `r`), and the extra
/// RETURNING columns are the only legitimate variation. Public so the
/// e2e plan tests can EXPLAIN the exact production query; the fragments
/// are `&'static str` so only compile-time constants — never runtime
/// input — can reach the assembled SQL.
pub fn claim_due_sql(
    kind: JobKind,
    extra_due_predicate: &'static str,
    returning: &'static str,
) -> String {
    let kind = kind.as_str();
    format!(
        "WITH due AS (
             SELECT j.id,
                    greatest(extract(epoch FROM now() - CASE
                        WHEN j.state = 'leased' THEN j.lease_until
                        ELSE j.run_after
                    END), 0)::float8 AS claim_latency_seconds
             FROM jobs j JOIN repos r ON r.id = j.repo_id
             WHERE j.kind = '{kind}' AND j.state <> 'done' AND j.run_after <= now()
               AND r.discovery_state = 'included'
               AND (j.state = 'queued' OR j.lease_until < now())
               {extra_due_predicate}
             ORDER BY j.run_after
             LIMIT 1
             FOR UPDATE OF j SKIP LOCKED
         )
         UPDATE jobs j
         SET state = 'leased', lease_until = now() + make_interval(secs => $1)
         FROM due, repos r JOIN forges f ON f.id = r.forge_id
         WHERE j.id = due.id AND r.id = j.repo_id
         RETURNING j.id AS job_id, j.repo_id, j.attempts, {returning},
                   j.lease_until::text AS lease_token,
                   due.claim_latency_seconds"
    )
}

/// Queue a job for the repo unless one of its kind is already in flight
/// — jobs_one_in_flight_per_repo_kind dedups in-flight work. Returns
/// whether a new job was queued.
pub(super) async fn enqueue_job_unless_in_flight(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kind: JobKind,
    repo_id: i64,
) -> anyhow::Result<bool> {
    let queued = sqlx::query(
        "INSERT INTO jobs (kind, repo_id) VALUES ($1, $2)
         ON CONFLICT (repo_id, kind) WHERE state <> 'done' DO NOTHING",
    )
    .bind(kind.as_str())
    .bind(repo_id)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1;
    Ok(queued)
}

/// Settle a leased job, but only while the caller still holds its lease.
/// `done = true` retires it; otherwise it goes back to the queue as
/// fresh, immediately-due work with the failure bookkeeping cleared —
/// re-queuing is not a failure, and stale attempts would inflate the
/// next backoff and read as "retrying" in admin status.
///
/// The token is the lease's text rendering; comparing in the text
/// domain avoids any text→timestamptz parse-back, so a session formatting
/// quirk can only fail closed (result discarded, job re-runs at lease
/// expiry), never match a stale claim.
async fn settle_leased_job(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job_id: i64,
    lease_token: &LeaseToken,
    done: bool,
) -> anyhow::Result<bool> {
    let claimed = sqlx::query(
        "UPDATE jobs
         SET state = CASE WHEN $3 THEN 'done' ELSE 'queued' END,
             attempts = CASE WHEN $3 THEN attempts ELSE 0 END,
             last_error = CASE WHEN $3 THEN last_error ELSE NULL END,
             finished_at = CASE WHEN $3 THEN now() END,
             lease_until = NULL, run_after = now()
         WHERE id = $1 AND state = 'leased' AND lease_until::text = $2",
    )
    .bind(job_id)
    .bind(lease_token.current())
    .bind(done)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1;
    Ok(claimed)
}

#[cfg(test)]
mod tests {
    use super::{InFlightJobState, JobKind};

    const SYNC_TRACER_MIGRATION: &str = include_str!("../../migrations/0002_sync_tracer.sql");
    const HYGIENE_MIGRATION: &str = include_str!("../../migrations/0011_job_queue_hygiene.sql");

    /// The kind CHECK constraint mirrors [`JobKind`]: the clause the
    /// migration installs is exactly the one this vocabulary renders.
    #[test]
    fn the_kind_constraint_mirrors_the_rust_vocabulary() {
        let clause = format!(
            "kind IN ({})",
            JobKind::ALL
                .map(|kind| format!("'{}'", kind.as_str()))
                .join(", ")
        );
        assert!(
            HYGIENE_MIGRATION.contains(&clause),
            "migration 0011 must constrain kind to {clause}"
        );
    }

    /// `done` is the one stored state with no variant: status queries
    /// select only in-flight rows, so it must never reach this type.
    #[test]
    fn the_job_state_constraint_is_the_in_flight_vocabulary_plus_done() {
        let clause = format!(
            "state IN ({}, 'done')",
            InFlightJobState::ALL
                .map(|state| format!("'{}'", state.as_str()))
                .join(", ")
        );
        assert!(
            SYNC_TRACER_MIGRATION.contains(&clause),
            "migration 0002 must constrain job state to {clause}"
        );
    }
}

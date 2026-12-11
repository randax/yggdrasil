//! Fetch job claims, completion, and on-demand requests.

use yg_oid::ObjectId;

use super::{JobKind, LeasedFetch, claim_due_sql, enqueue_job_unless_in_flight, settle_leased_job};
use crate::ControlPlane;
use crate::discovery::DiscoveryState;

impl ControlPlane {
    /// Claim the next due fetch job under a lease. `FOR UPDATE SKIP
    /// LOCKED` lets parallel workers claim without contention; a job whose
    /// lease expired (worker crashed mid-fetch) is due again. Returns
    /// `None` when nothing is due.
    pub async fn claim_due_fetch(
        &self,
        lease: std::time::Duration,
    ) -> anyhow::Result<Option<LeasedFetch>> {
        // AssertSqlSafe: assembled by `claim_due_sql` from string constants,
        // no external input.
        let sql = sqlx::AssertSqlSafe(claim_due_sql(
            JobKind::Fetch,
            "",
            "r.slug, r.fetch_depth, f.kind AS forge_kind, f.base_url, f.token_env",
        ));
        let mut tx = self.pool.begin().await?;
        let row: Option<LeasedFetch> = sqlx::query_as(sql)
            .bind(lease.as_secs_f64())
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        if let Some(job) = &row {
            self.metrics
                .observe_claim_latency(JobKind::Fetch, job.claim_latency_seconds);
        }
        Ok(row)
    }

    /// Record a successful fetch: the job is done and the repo's sync
    /// position advances to the fetched commit, atomically. Returns
    /// whether the result was applied — `false` means this worker's lease
    /// had lapsed and another claim owns the job now, so the result was
    /// discarded.
    pub async fn complete_fetch(
        &self,
        job: &LeasedFetch,
        commit: &ObjectId,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        // Lock order: repos before jobs, like every transaction that
        // touches both (add_repo, complete_index). Mixed orders here
        // deadlock — e.g. holding a jobs entry while waiting on a repo
        // row another completion took first.
        let (discovery_state,): (DiscoveryState,) =
            sqlx::query_as("SELECT discovery_state FROM repos WHERE id = $1 FOR UPDATE")
                .bind(job.repo_id)
                .fetch_one(&mut *tx)
                .await?;
        if discovery_state != DiscoveryState::Included {
            settle_leased_job(&mut tx, job.job_id, &job.lease_token, true).await?;
            tx.commit().await?;
            return Ok(false);
        }
        if !settle_leased_job(&mut tx, job.job_id, &job.lease_token, true).await? {
            return Ok(false);
        }
        // Every synced commit wants indexing. The index job carries no
        // payload: a worker reads the repo's sync position at claim time.
        // If a job is already in flight this no-ops — a queued job will
        // pick the new commit up at claim, and a leased one is re-queued
        // by complete_index when it notices the repo moved on.
        enqueue_job_unless_in_flight(&mut tx, JobKind::Index, job.repo_id).await?;
        sqlx::query("UPDATE repos SET last_synced_commit = $1 WHERE id = $2")
            .bind(commit.as_str())
            .bind(job.repo_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Enqueue a fetch for a repo whose default branch the poll loop saw
    /// move, unless one of its fetches is already in flight (a queued or
    /// leased fetch already covers the change). The fetch then re-syncs
    /// the repo and the existing pipeline re-indexes it. Returns whether
    /// a new job was queued.
    pub async fn request_fetch(&self, repo_id: i64) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let included: Option<(i64,)> = sqlx::query_as(
            "SELECT id FROM repos WHERE id = $1 AND discovery_state = 'included' FOR UPDATE",
        )
        .bind(repo_id)
        .fetch_optional(&mut *tx)
        .await?;
        let queued = if included.is_some() {
            enqueue_job_unless_in_flight(&mut tx, JobKind::Fetch, repo_id).await?
        } else {
            false
        };
        tx.commit().await?;
        Ok(queued)
    }
}

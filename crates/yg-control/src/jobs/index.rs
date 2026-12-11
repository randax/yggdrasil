//! Index job claims, completion, and reclamation deferral.

use super::{JobKind, LeasedIndex, claim_due_sql, settle_leased_job};
use crate::ControlPlane;
use crate::discovery::DiscoveryState;
use crate::shards::{ShardRecord, ShardState, shard_accepts_publication};

impl ControlPlane {
    /// Claim the next due index job under a lease, same protocol as
    /// [`Self::claim_due_fetch`]. Only repos with a synced commit are
    /// claimable — there is nothing to index before the first fetch lands.
    pub async fn claim_due_index(
        &self,
        lease: std::time::Duration,
    ) -> anyhow::Result<Option<LeasedIndex>> {
        // AssertSqlSafe: assembled by `claim_due_sql` from string constants,
        // no external input.
        let sql = sqlx::AssertSqlSafe(claim_due_sql(
            JobKind::Index,
            "AND r.last_synced_commit IS NOT NULL",
            "r.slug, r.last_synced_commit AS commit,
             f.kind AS forge_kind, f.base_url, f.token_env, r.fetch_depth",
        ));
        let mut tx = self.pool.begin().await?;
        let row: Option<LeasedIndex> = sqlx::query_as(sql)
            .bind(lease.as_secs_f64())
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        if let Some(job) = &row {
            self.metrics
                .observe_claim_latency(JobKind::Index, job.claim_latency_seconds);
        }
        Ok(row)
    }

    /// Record a finished index job: insert the published Shard and swap
    /// the repo's current-Shard pointer to it, atomically. Lease-fenced
    /// like [`Self::complete_fetch`]; returns whether the result was
    /// applied.
    ///
    /// A fetch can land while the job is leased — `complete_fetch`'s
    /// enqueue no-ops against a job that is merely in flight, so it's
    /// this completion that must notice the repo moved past the commit
    /// it indexed and re-queue the same job rather than retiring it.
    pub async fn complete_index(
        &self,
        job: &LeasedIndex,
        shard: ShardRecord<'_>,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        // Lock the repo row before reading its sync position so a
        // concurrent complete_fetch can't advance it between this check
        // and commit (its own repos UPDATE serializes behind this lock).
        let (current_commit, old_shard_id, discovery_state): (
            Option<String>,
            Option<i64>,
            DiscoveryState,
        ) = sqlx::query_as(
            "SELECT last_synced_commit, current_shard_id, discovery_state
             FROM repos
             WHERE id = $1
             FOR UPDATE",
        )
        .bind(job.repo_id)
        .fetch_one(&mut *tx)
        .await?;
        if discovery_state != DiscoveryState::Included {
            settle_leased_job(&mut tx, job.job_id, &job.lease_token, true).await?;
            tx.commit().await?;
            return Ok(false);
        }
        let up_to_date = current_commit.as_deref() == Some(job.commit.as_str());
        let existing_state: Option<ShardState> = sqlx::query_scalar(
            "SELECT state FROM shards
             WHERE repo_id = $1 AND revision = $2
             FOR UPDATE",
        )
        .bind(job.repo_id)
        .bind(shard.revision.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if !shard_accepts_publication(existing_state) {
            defer_leased_index_for_reclamation(&mut tx, job).await?;
            tx.commit().await?;
            return Ok(false);
        }
        if !settle_leased_job(&mut tx, job.job_id, &job.lease_token, up_to_date).await? {
            return Ok(false);
        }
        // Revisions are deterministic per (commit, pass, schema), so
        // re-indexing an unchanged repo arrives here with a revision
        // that's already recorded: reuse the row instead of failing.
        // DO UPDATE (with values identical by construction) rather than
        // DO NOTHING so RETURNING yields the id on conflict too.
        // `published_at` is refreshed too: republishing a revision (a
        // force-push back to its commit, churn) re-publishes the Shard, so
        // its GC grace window must restart from now — otherwise a revision
        // resurrected long after its first publish, but left non-current,
        // would carry a stale publish time and be eligible for GC with no
        // grace (its anchor is `published_at` until it is superseded).
        let (shard_id,): (i64,) = sqlx::query_as(
            "INSERT INTO shards (repo_id, revision, manifest_key, commit_sha,
                                 provenance_level, node_count, edge_count)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (repo_id, revision) DO UPDATE
             SET manifest_key = excluded.manifest_key, published_at = now()
             RETURNING id",
        )
        .bind(job.repo_id)
        .bind(shard.revision.as_str())
        .bind(shard.manifest_key)
        .bind(shard.commit_sha.as_str())
        .bind(shard.provenance_level)
        .bind(shard.node_count)
        .bind(shard.edge_count)
        .fetch_one(&mut *tx)
        .await?;
        // Swap the current-Shard pointer. A superseded result still
        // swaps — serving a stale Shard while the re-queued job runs
        // beats serving none — except when the pointer already holds the
        // synced head's Shard: exactly-current must never move backward
        // (a force-push to an older commit racing its own undo).
        //
        // The up_to_date arm assumes one SCHEMA_VERSION in flight: a
        // mixed-image deploy re-indexing an unchanged commit could swap
        // an exactly-current pointer between that commit's per-schema
        // shards in either direction. Accepted for now under the same
        // pre-production stance as migration 0005; ordering would need
        // the shards row to carry its schema version.
        let swapped: Option<(i64,)> = sqlx::query_as(
            "UPDATE repos SET current_shard_id = $1
             WHERE id = $2
               AND ($3 OR current_shard_id IS NULL OR NOT EXISTS (
                       SELECT 1 FROM shards s
                       WHERE s.id = repos.current_shard_id
                         AND s.commit_sha = repos.last_synced_commit))
             RETURNING current_shard_id",
        )
        .bind(shard_id)
        .bind(job.repo_id)
        .bind(up_to_date)
        .fetch_optional(&mut *tx)
        .await?;
        // The pointer moved: the Shard it left is now superseded — stamp
        // when, so GC's grace window runs from supersession, not
        // publication. The Shard it landed on is current, so clear any
        // stamp it carried (a revision re-published after being
        // superseded becomes current again). No move (an exactly-current
        // pointer held its ground) supersedes nothing.
        if swapped.is_some() {
            sqlx::query("UPDATE shards SET superseded_at = NULL WHERE id = $1")
                .bind(shard_id)
                .execute(&mut *tx)
                .await?;
            if let Some(old) = old_shard_id.filter(|old| *old != shard_id) {
                sqlx::query("UPDATE shards SET superseded_at = now() WHERE id = $1")
                    .bind(old)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Return a leased index job to the queue without recording a
    /// failure. Used when its deterministic revision is being reclaimed.
    pub async fn defer_index_for_reclamation(&self, job: &LeasedIndex) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let deferred = defer_leased_index_for_reclamation(&mut tx, job).await?;
        tx.commit().await?;
        Ok(deferred)
    }
}

const RECLAMATION_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

async fn defer_leased_index_for_reclamation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &LeasedIndex,
) -> anyhow::Result<bool> {
    let deferred = settle_leased_job(tx, job.job_id, &job.lease_token, false).await?;
    if deferred {
        sqlx::query(
            "UPDATE jobs SET run_after = now() + make_interval(secs => $2)
             WHERE id = $1 AND state = 'queued'",
        )
        .bind(job.job_id)
        .bind(RECLAMATION_RETRY_DELAY.as_secs_f64())
        .execute(&mut **tx)
        .await?;
    }
    Ok(deferred)
}

//! Shard records, publication guards, and reclamation.

use anyhow::Context;
use sqlx::pool::PoolConnection;
use yg_oid::ObjectId;
use yg_revision::Revision;

use crate::ControlPlane;
use crate::jobs::{JobKind, enqueue_job_unless_in_flight};

/// Exclusive ownership of one Shard revision's object/control-plane
/// transition. Session advisory locks make the publication critical section
/// and reclamation mutually exclusive across worker processes. Cancellation
/// closes the checked-out connection, which makes Postgres release the lock.
pub struct ShardOperationGuard {
    connection: Option<PoolConnection<sqlx::Postgres>>,
    key: i64,
}

impl ShardOperationGuard {
    /// Release the advisory lock and return its dedicated connection to the
    /// pool. A failed unlock closes the connection instead, so a session lock
    /// can never leak back into the pool.
    pub async fn release(mut self) {
        if let Some(connection) = self.connection.as_mut() {
            let unlocked = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
                .bind(self.key)
                .fetch_one(&mut **connection)
                .await;
            if matches!(unlocked, Ok(true)) {
                // Disarm Drop so the unlocked session returns to the pool.
                self.connection.take();
            }
        }
    }
}

/// A held Shard-operation fence. This small seam lets orchestration tests
/// exercise the same lifetime rule as the Postgres advisory-lock guard.
pub trait ShardOperationFence: Send {
    fn release(self) -> impl std::future::Future<Output = ()> + Send;
}

impl ShardOperationFence for ShardOperationGuard {
    async fn release(self) {
        ShardOperationGuard::release(self).await;
    }
}

/// Run a Shard object/control transition while retaining its exclusive
/// fence, releasing it only after the transition future has completed.
pub async fn finish_shard_operation<Fence, Operation>(
    fence: Fence,
    operation: Operation,
) -> Operation::Output
where
    Fence: ShardOperationFence,
    Operation: std::future::Future,
{
    let result = operation.await;
    fence.release().await;
    result
}

impl Drop for ShardOperationGuard {
    fn drop(&mut self) {
        if let Some(connection) = &mut self.connection {
            connection.close_on_drop();
        }
    }
}

/// Lifecycle of a Shard registry row. Published rows may be pointed at;
/// reclaiming rows are owned by GC and fence publication until object
/// cleanup finishes and the row is reaped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum ShardState {
    Published,
    Reclaiming,
}

impl ShardState {
    #[cfg(test)]
    const ALL: [Self; 2] = [Self::Published, Self::Reclaiming];

    fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Reclaiming => "reclaiming",
        }
    }
}

/// A published Shard as the control plane records it: the row inserted
/// into `shards` when an index job completes.
pub struct ShardRecord<'a> {
    pub revision: &'a Revision,
    pub manifest_key: &'a str,
    pub commit_sha: &'a ObjectId,
    /// `syntactic` | `precise` (ADR 0002).
    pub provenance_level: &'a str,
    pub node_count: i64,
    pub edge_count: i64,
}

/// Current revision and commit from a single pointer lookup.
#[derive(Debug)]
pub struct CurrentShard {
    pub revision: Revision,
    pub commit: ObjectId,
}

/// A superseded Shard the GC sweep may reclaim: no repo points at it and
/// its grace window has elapsed. Carries what object storage needs to
/// delete the Shard's segments — its repo and revision name the
/// `shards/<repo>/<revision>/` prefix — plus the row id to drop.
#[derive(Debug, sqlx::FromRow)]
pub struct SupersededShard {
    pub shard_id: i64,
    pub repo_id: i64,
    pub revision: String,
    pub state: ShardState,
}

impl ControlPlane {
    /// The revision currently served for this repo, not its desired sync head.
    pub async fn current_shard(&self, repo_id: i64) -> anyhow::Result<Option<CurrentShard>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT s.revision, s.commit_sha FROM repos r
             JOIN shards s ON s.id = r.current_shard_id AND s.repo_id = r.id
             WHERE r.id = $1 AND s.state = 'published'",
        )
        .bind(repo_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|(revision, commit)| {
            let revision = Revision::try_from(revision)
                .context("the current Shard's recorded revision is not a Shard revision id")?;
            let commit = ObjectId::try_from(commit)
                .context("the current Shard's recorded commit is not a git object id")?;
            Ok(CurrentShard { revision, commit })
        })
        .transpose()
    }

    /// Serialize the object publication critical section and reclamation for
    /// one deterministic revision across every worker process. Publishers do
    /// fetch, checkout, and parsing before taking this lock, then hold it while
    /// re-checking Shard state and existing publication, writing objects, and
    /// completing the control-plane transition. Reclaimers hold it through
    /// their object deletion and control-plane transition.
    ///
    /// This session advisory lock is coordination, not a hard object-store
    /// fence: if its Postgres session drops, the server releases the lock even
    /// while the Rust future may still be running. That residual race is
    /// accepted here because publication's locked section is short, puts are
    /// create-only, and revision identities are deterministic. A true hard
    /// fence would require an object-store-visible fencing-token design.
    pub async fn lock_shard_operation(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<ShardOperationGuard> {
        let key = shard_operation_key(repo_id, revision);
        let connection = self.pool.acquire().await?;
        // A cancelled waiter must close its session: Postgres may grant a
        // blocking advisory-lock request just as the Rust future drops.
        // Returning that session to the pool could strand an ownerless
        // lock indefinitely.
        let mut operation = ShardOperationGuard {
            connection: Some(connection),
            key,
        };
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(key)
            .execute(
                &mut **operation
                    .connection
                    .as_mut()
                    .expect("Shard operation guard owns its connection"),
            )
            .await?;
        Ok(operation)
    }

    /// Try to own one Shard revision's object/control-plane transition
    /// without waiting. Reconcilers use this to avoid racing or delaying a
    /// publisher: a held lock is ordinary concurrent work and is skipped
    /// until a later sweep.
    pub async fn try_lock_shard_operation(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<Option<ShardOperationGuard>> {
        let key = shard_operation_key(repo_id, revision);
        let connection = self.pool.acquire().await?;
        // As with the blocking lock, a query error must close this session:
        // the server may have acquired the advisory lock before the client
        // observed the failure.
        let mut operation = ShardOperationGuard {
            connection: Some(connection),
            key,
        };
        let acquired = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(
                &mut **operation
                    .connection
                    .as_mut()
                    .expect("Shard operation guard owns its connection"),
            )
            .await?;
        if acquired {
            Ok(Some(operation))
        } else {
            // No lock is held, so return this healthy session to the pool.
            drop(operation.connection.take());
            Ok(None)
        }
    }

    /// State of a deterministic Shard revision. Callers coordinating
    /// publication hold [`ShardOperationGuard`] while consulting it.
    pub async fn shard_state(
        &self,
        repo_id: i64,
        revision: &str,
    ) -> anyhow::Result<Option<ShardState>> {
        let state =
            sqlx::query_scalar("SELECT state FROM shards WHERE repo_id = $1 AND revision = $2")
                .bind(repo_id)
                .bind(revision)
                .fetch_optional(&self.pool)
                .await?;
        Ok(state)
    }

    /// Queue a re-index for every repo whose current Shard's revision
    /// doesn't end with `current_suffix` — the pass+schema suffix every
    /// revision id this binary publishes carries. After a deploy that
    /// bumps the Shard schema, the read path refuses the old artifacts
    /// (they predate the schema this binary reads), and this — run at
    /// worker boot — is what re-converges the fleet: revisions are
    /// deterministic, so each re-index publishes the new revision
    /// idempotently and swaps the pointer. Returns how many repos were
    /// queued; repos with a job already in flight count as covered.
    pub async fn requeue_outdated_shards(&self, current_suffix: &str) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let outdated: Vec<(i64,)> = sqlx::query_as(
            "SELECT r.id FROM repos r
             JOIN shards s ON s.id = r.current_shard_id
             WHERE r.discovery_state = 'included'
               AND r.last_synced_commit IS NOT NULL
               AND right(s.revision, length($1)) <> $1
             ORDER BY r.id",
        )
        .bind(current_suffix)
        .fetch_all(&mut *tx)
        .await?;
        let mut queued = 0;
        for (repo_id,) in outdated {
            if enqueue_job_unless_in_flight(&mut tx, JobKind::Index, repo_id).await? {
                queued += 1;
            }
        }
        tx.commit().await?;
        Ok(queued)
    }

    /// Every Shard the GC sweep may reclaim: one no repo points at,
    /// superseded (or, for a result that never became current, published)
    /// longer ago than `grace`. The grace window runs from supersession,
    /// not publication, so a query that resolved the old pointer just
    /// before a swap keeps its Shard while it reads. Ordered by id for a
    /// stable, resumable sweep.
    pub async fn superseded_shards_past_grace(
        &self,
        grace: std::time::Duration,
    ) -> anyhow::Result<Vec<SupersededShard>> {
        let rows = sqlx::query_as(SUPERSEDED_SHARDS_PAST_GRACE_QUERY)
            .bind(grace.as_secs_f64())
            .bind(ShardState::Reclaiming.as_str())
            .bind(ShardState::Published.as_str())
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Claim a superseded Shard's row for reclamation by moving it to
    /// [`ShardState::Reclaiming`], but
    /// only while no repo points at it. Revisions are deterministic per
    /// `(commit, pass, schema)`, so a force-push back to a Shard's commit
    /// can republish that exact revision and re-point a repo at this very
    /// row between the GC sweep's eligibility scan and this claim; the
    /// `NOT EXISTS` guard makes that case a no-op instead of a foreign-key
    /// error (which would wedge the sweep, retrying forever). Returns
    /// whether the row was claimed — `false` means it became current
    /// again and its object-storage segments must be left alone.
    pub async fn delete_superseded_shard(&self, shard_id: i64) -> anyhow::Result<bool> {
        let claimed = sqlx::query(
            "UPDATE shards s SET state = $2
             WHERE s.id = $1
               AND s.state IN ($3, $2)
               AND NOT EXISTS (SELECT 1 FROM repos r WHERE r.current_shard_id = s.id)",
        )
        .bind(shard_id)
        .bind(ShardState::Reclaiming.as_str())
        .bind(ShardState::Published.as_str())
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1;
        Ok(claimed)
    }

    /// Reap a reclaimed Shard row after its manifest and segments are
    /// gone. Repeating both guards prevents a stale GC worker from
    /// removing a row that is no longer its responsibility.
    pub async fn finish_shard_reclamation(&self, shard_id: i64) -> anyhow::Result<bool> {
        let reaped = sqlx::query(
            "DELETE FROM shards s
             WHERE s.id = $1
               AND s.state = $2
               AND NOT EXISTS (SELECT 1 FROM repos r WHERE r.current_shard_id = s.id)",
        )
        .bind(shard_id)
        .bind(ShardState::Reclaiming.as_str())
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1;
        Ok(reaped)
    }
}

fn shard_operation_key(repo_id: i64, revision: &str) -> i64 {
    use sha2::Digest;

    let digest = sha2::Sha256::digest(format!("{repo_id}\0{revision}").as_bytes());
    i64::from_be_bytes(digest[..8].try_into().expect("sha256 has eight bytes"))
}

const SUPERSEDED_SHARDS_PAST_GRACE_QUERY: &str =
    "SELECT s.id AS shard_id, s.repo_id, s.revision, s.state FROM shards s
     WHERE NOT EXISTS (SELECT 1 FROM repos r WHERE r.current_shard_id = s.id)
       AND (s.state = $2
            OR (s.state = $3
                AND coalesce(s.superseded_at, s.published_at)
                    < now() - make_interval(secs => $1)))
     ORDER BY s.id";

/// A plan-equivalent rendering of the superseded-Shard eligibility query for
/// e2e `EXPLAIN` tests, which substitute its sole `$1` grace parameter. The
/// production query binds the state vocabulary from [`ShardState`]; the unit
/// drift guard pins these test-only literals to that vocabulary.
pub const SUPERSEDED_SHARDS_PAST_GRACE_SQL: &str =
    "SELECT s.id AS shard_id, s.repo_id, s.revision, s.state FROM shards s
     WHERE NOT EXISTS (SELECT 1 FROM repos r WHERE r.current_shard_id = s.id)
       AND (s.state = 'reclaiming'
            OR (s.state = 'published'
                AND coalesce(s.superseded_at, s.published_at)
                    < now() - make_interval(secs => $1)))
     ORDER BY s.id";

pub(super) fn shard_accepts_publication(state: Option<ShardState>) -> bool {
    !matches!(state, Some(ShardState::Reclaiming))
}

#[cfg(test)]
mod tests {
    use super::{SUPERSEDED_SHARDS_PAST_GRACE_QUERY, SUPERSEDED_SHARDS_PAST_GRACE_SQL, ShardState};

    const SHARD_STATE_MIGRATION: &str = include_str!("../migrations/0013_shard_reclaiming.sql");

    #[test]
    fn the_shard_state_constraint_mirrors_the_rust_vocabulary() {
        let clause = format!(
            "state IN ({})",
            ShardState::ALL
                .map(|state| format!("'{}'", state.as_str()))
                .join(", ")
        );
        assert!(
            SHARD_STATE_MIGRATION.contains(&clause),
            "migration 0013 must constrain Shard state to {clause}"
        );
        let rendered_query = SUPERSEDED_SHARDS_PAST_GRACE_QUERY
            .replace("$2", &format!("'{}'", ShardState::Reclaiming.as_str()))
            .replace("$3", &format!("'{}'", ShardState::Published.as_str()));
        assert_eq!(
            rendered_query, SUPERSEDED_SHARDS_PAST_GRACE_SQL,
            "the e2e query fixture must exactly render the production query's state bindings"
        );
    }
}

//! Postgres models, job queue.

pub mod cursors;
mod discovery;
mod forges;
mod jobs;
pub mod metrics;
mod polling;
mod repos;
mod requester;
mod shards;
mod tokens;

pub use discovery::{
    AddRule, AddRuleOutcome, ConflictingDiscoveryOrg, ConflictingDiscoverySlug,
    ConflictingRepoQualifier, DiscoveredRepo, DiscoveryQualifierConflict, DiscoveryRule,
    DiscoveryState, DueDiscovery, RuleAction,
};
pub use forges::{
    ConnectForgeOrg, ConnectForgeOrgOutcome, ForgeBudgetRequestTooLarge, ForgeBudgetTake, ForgeUrl,
    ForgeUrlParseError, StoredForgeKind, ValidatedConnectForgeOrg,
};
pub use jobs::{
    InFlightJobState, JobKind, LeaseToken, LeasedFetch, LeasedIndex, LeasedJob, claim_due_sql,
};
pub use metrics::{
    JobOutcome, JobStage, JobTimer, Metrics, NoopStageRecorder, StageRecorder, StageTimer,
    time_stage,
};
pub use polling::{
    DuePoll, PollEtag, PollHeadObservation, PollLastModified, PollRecordOutcome, PollValidators,
};
pub use repos::{
    AddRepo, AddRepoOutcome, IndexedRepo, QualifierConflict, REPO_QUALIFIER_SQL, RepoSyncStatus,
    RepoVisibility, ValidatedAddRepo, VerbTarget, repo_qualifier,
};
pub use requester::Requester;
pub use shards::{
    CurrentShard, SUPERSEDED_SHARDS_PAST_GRACE_SQL, ShardOperationFence, ShardOperationGuard,
    ShardRecord, ShardState, SupersededShard, finish_shard_operation,
};
pub use tokens::{
    AuthenticatedMemberToken, IssuedMemberToken, MAX_MEMBER_TOKEN_LIFETIME_SECONDS, MemberName,
    MemberNameError, MemberTokenId, MemberTokenIdError, MemberTokenLifetimeError,
    MemberTokenLifetimeSeconds, MemberTokenStatus, MemberTokenSummary, MemberTokenTimestampSeconds,
    member_token_id_is_valid,
};

use anyhow::Context;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

/// Where the control plane lives when `YG_DATABASE_URL` says nothing:
/// the in-repo dev compose stack.
pub const DEFAULT_DATABASE_URL: &str = "postgres://yggdrasil:yggdrasil@localhost:5432/yggdrasil";

/// Handle to the control-plane database. The single entry point for
/// everything the Index Server keeps in Postgres. Clones share one pool.
#[derive(Clone)]
pub struct ControlPlane {
    pool: PgPool,
    metrics: Metrics,
}

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

impl ControlPlane {
    /// Connect and bring the schema up to date. Applied migrations are
    /// tracked in `_sqlx_migrations`, so restarting against an
    /// already-migrated database is a no-op.
    pub async fn connect_and_migrate(database_url: &str) -> anyhow::Result<Self> {
        Self::connect_and_migrate_with_metrics(database_url, Metrics::unregistered()).await
    }

    /// Connect using job collectors supplied by the process composition root.
    pub async fn connect_and_migrate_with_metrics(
        database_url: &str,
        metrics: Metrics,
    ) -> anyhow::Result<Self> {
        // Sizing invariant: shard-operation guards each pin one dedicated
        // connection while the same task acquires a second, transient one
        // for coordinated SQL (index publish + superseded GC + orphan
        // reconciliation: six worst case), and a discovery sweep holds its
        // coordination transaction plus one per-repo transaction (two more).
        // Eight concurrent holds worst case, plus one connection each for
        // the transient poll and fetch loops — the fit is exact, not slack.
        // Raising worker concurrency requires raising this bound with it.
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect(database_url)
            .await
            .context("connecting to control-plane Postgres")?;
        MIGRATOR
            .run(&pool)
            .await
            .context("running control-plane migrations")?;
        Ok(Self { pool, metrics })
    }

    /// Liveness probe used by the server's health endpoint.
    pub async fn ping(&self) -> anyhow::Result<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }
}

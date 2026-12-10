//! Repository registration, visibility, and Verb target resolution.

use anyhow::Context;

use crate::ControlPlane;
use crate::discovery::{
    DiscoveryState, RuleAction, discovery_state_for, put_rule_newest, rules_for_forge,
};
use crate::forges::ForgeUrl;
use crate::jobs::{InFlightJobState, JobKind, enqueue_job_unless_in_flight};

/// A repository registration, as `yg admin repo add` hands it over.
pub struct AddRepo<'a> {
    /// Forge kind: `github`, or `git` for any other remote.
    pub forge_kind: &'a str,
    /// Forge root, unique per forge, e.g. `https://github.com`.
    pub base_url: &'a str,
    /// Env var the Forge token is read from, if this forge has one.
    pub token_env: Option<&'a str>,
    /// REST API root for the forge's discovery API, if it has one —
    /// e.g. `https://api.github.com`.
    pub api_root: Option<&'a str>,
    /// Repo path on the forge, e.g. `acme/widgets`.
    pub slug: &'a str,
    /// Shallow-clone override; `None` fetches full history (the default).
    pub fetch_depth: Option<i32>,
    /// Per-repo poll interval in seconds; `None` uses the server default.
    pub poll_interval_seconds: Option<i32>,
}

/// A repository registration whose URL values were validated by its input
/// boundary and can flow directly to storage.
pub struct ValidatedAddRepo<'a> {
    pub forge_kind: &'a str,
    pub base_url: &'a ForgeUrl,
    pub registration_base_url: &'a ForgeUrl,
    pub token_env: Option<&'a str>,
    pub api_root: Option<&'a ForgeUrl>,
    pub slug: &'a str,
    pub fetch_depth: Option<i32>,
    pub poll_interval_seconds: Option<i32>,
}

pub struct AddRepoOutcome {
    pub repo_id: i64,
    /// False when the repo was already registered (idempotent re-add).
    pub created: bool,
    /// False when a fetch was already in flight, so this add queued
    /// nothing new.
    pub fetch_queued: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum RepoVisibility {
    Public,
    Internal,
    Private,
}

impl RepoVisibility {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Internal => "internal",
            Self::Private => "private",
        }
    }
}

/// The repo qualifier (RFC 0001 §5): the Forge root sans scheme joined
/// with the slug — `github.com/acme/widgets` — the repo part of every
/// external node id. This is the one definition: computed here when a
/// repo is registered, stored on its row, and matched verbatim by
/// [`ControlPlane::verb_target`]. (yg-verbs owns the matching grammar
/// that extracts it back out of ids.)
pub fn repo_qualifier(base_url: &str, slug: &str) -> String {
    let root = base_url
        .split_once("://")
        .map_or(base_url, |(_, rest)| rest);
    // The degenerate forge root (`file:///`) leaves a bare slash; the
    // qualifier joins with exactly one.
    let root = root.trim_end_matches('/');
    format!("{root}/{slug}")
}

/// [`repo_qualifier`], rendered as SQL over a forge row `f` and a repos
/// row `r` — what migration 0011 re-derives stored qualifiers with. The
/// tests pin this expression to the Rust function (same output over a
/// corpus of forge roots) and to the migration file (verbatim
/// containment), so the grammar cannot drift in either direction.
pub const REPO_QUALIFIER_SQL: &str = "rtrim(CASE WHEN strpos(f.base_url, '://') > 0
                           THEN substr(f.base_url, strpos(f.base_url, '://') + 3)
                           ELSE f.base_url END, '/') || '/' || r.slug";

/// A registration that collides with an existing repo's qualifier —
/// the same host/slug already registered through a different Forge
/// root (say, http vs https). The caller chose the conflicting URL, so
/// this is theirs to hear about, not a server fault. Detect with
/// `err.downcast_ref::<QualifierConflict>()`.
#[derive(Debug)]
pub struct QualifierConflict {
    pub qualifier: String,
}

impl std::fmt::Display for QualifierConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is already registered through a different forge URL",
            self.qualifier
        )
    }
}

impl std::error::Error for QualifierConflict {}

/// What a Verb request resolves its repo qualifier to: the repo plus its
/// current Shard pointer.
#[derive(sqlx::FromRow)]
pub struct VerbTarget {
    pub repo_id: i64,
    /// Current Shard revision; `None` until the repo is first indexed.
    pub revision: Option<String>,
}

/// One indexed repo in the `search` Verb's fan-out set: its id, the
/// qualifier that prefixes its external node ids, and the current Shard
/// revision to read.
#[derive(Debug, sqlx::FromRow)]
pub struct IndexedRepo {
    pub repo_id: i64,
    pub qualifier: String,
    pub revision: String,
}

/// One repo's row in `yg admin status`.
#[derive(sqlx::FromRow)]
pub struct RepoSyncStatus {
    pub slug: String,
    /// The forge's base URL.
    pub forge: ForgeUrl,
    pub visibility: RepoVisibility,
    pub discovery_state: DiscoveryState,
    pub last_synced_commit: Option<String>,
    /// State of the in-flight fetch job, if any.
    pub job_state: Option<InFlightJobState>,
    pub attempts: i32,
    pub last_error: Option<String>,
    /// State of the in-flight index job, if any.
    pub index_job_state: Option<InFlightJobState>,
    pub index_attempts: i32,
    pub index_last_error: Option<String>,
    /// The repo's current Shard, if it has ever been indexed.
    pub shard_revision: Option<String>,
    pub shard_node_count: Option<i64>,
    pub shard_edge_count: Option<i64>,
}

impl ControlPlane {
    /// Register a repository for Sync: upsert its Forge, the repo row,
    /// and an exact-slug include rule, and queue a fetch job unless one
    /// is already in flight. Idempotent — re-adding an existing repo
    /// changes nothing but its depth override (and re-queues a fetch if
    /// none is pending).
    pub async fn add_repo(&self, repo: AddRepo<'_>) -> anyhow::Result<AddRepoOutcome> {
        // Direct control-plane callers are also an input boundary. The API
        // validates earlier so it can return 400; this check prevents another
        // caller from persisting a value that later claims cannot decode.
        let base_url = ForgeUrl::parse(repo.base_url)?;
        let api_root = repo.api_root.map(ForgeUrl::parse).transpose()?;
        self.add_validated_repo(ValidatedAddRepo {
            forge_kind: repo.forge_kind,
            base_url: &base_url,
            registration_base_url: &base_url,
            token_env: repo.token_env,
            api_root: api_root.as_ref(),
            slug: repo.slug,
            fetch_depth: repo.fetch_depth,
            poll_interval_seconds: repo.poll_interval_seconds,
        })
        .await
    }

    /// Register a repository after its input boundary has validated its URLs.
    pub async fn add_validated_repo(
        &self,
        repo: ValidatedAddRepo<'_>,
    ) -> anyhow::Result<AddRepoOutcome> {
        let mut tx = self.pool.begin().await?;
        // DO UPDATE (rather than DO NOTHING) so RETURNING yields the id
        // on conflict too. The existing kind always wins so a concurrent
        // Forge configuration cannot be reclassified by repo registration.
        // token_env and api_root only backfill missing values — an explicit
        // per-forge value is never clobbered by a re-add.
        let (forge_id,): (i64,) = sqlx::query_as(
            "INSERT INTO forges (kind, base_url, token_env, api_root) VALUES ($1, $2, $3, $4)
             ON CONFLICT (base_url) DO UPDATE
             SET kind = forges.kind,
                 token_env = coalesce(forges.token_env, excluded.token_env),
                 api_root = coalesce(forges.api_root, excluded.api_root)
             RETURNING id",
        )
        .bind(repo.forge_kind)
        .bind(repo.base_url.as_str())
        .bind(repo.token_env)
        .bind(repo.api_root.map(ForgeUrl::as_str))
        .fetch_one(&mut *tx)
        .await?;
        put_rule_newest(&mut tx, forge_id, repo.slug, RuleAction::Include, true).await?;
        // (xmax = 0) distinguishes a fresh insert from an upsert of an
        // existing row. The qualifier is deterministic from (base_url,
        // slug), so the upsert never changes it; a unique violation on
        // it means the same qualifier arrived via a different forge row.
        let qualifier = repo_qualifier(repo.base_url.as_str(), repo.slug);
        let inserted: Result<(i64, bool, bool), sqlx::Error> = sqlx::query_as(
            "INSERT INTO repos
                 (forge_id, slug, fetch_depth, qualifier, poll_interval_seconds,
                  registration_base_url)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (forge_id, slug) DO UPDATE
             SET fetch_depth = excluded.fetch_depth,
                 poll_interval_seconds = excluded.poll_interval_seconds,
                 -- Backfill NULL provenance only when the re-add's spelling
                 -- agrees with the row (legacy rows predate the column);
                 -- a disagreeing spelling leaves the row untouched so the
                 -- RETURNING comparison below still reports the conflict.
                 registration_base_url = CASE
                     WHEN coalesce(repos.registration_base_url, $7)
                          = excluded.registration_base_url
                         THEN coalesce(
                             repos.registration_base_url,
                             excluded.registration_base_url
                         )
                     ELSE repos.registration_base_url
                 END
             RETURNING id, (xmax = 0),
                       coalesce(registration_base_url, $7) = $6",
        )
        .bind(forge_id)
        .bind(repo.slug)
        .bind(repo.fetch_depth)
        .bind(&qualifier)
        .bind(repo.poll_interval_seconds)
        .bind(repo.registration_base_url.as_str())
        .bind(repo.base_url.as_str())
        .fetch_one(&mut *tx)
        .await;
        let (repo_id, created, same_registration_base_url) = match inserted {
            Ok(row) => row,
            Err(sqlx::Error::Database(e)) if e.constraint() == Some("repos_qualifier") => {
                return Err(anyhow::Error::new(QualifierConflict { qualifier }));
            }
            Err(e) => return Err(e.into()),
        };
        if !created && !same_registration_base_url {
            return Err(anyhow::Error::new(QualifierConflict { qualifier }));
        }
        let rules = rules_for_forge(&mut tx, forge_id).await?;
        let (visibility,): (RepoVisibility,) =
            sqlx::query_as("SELECT visibility FROM repos WHERE id = $1 FOR UPDATE")
                .bind(repo_id)
                .fetch_one(&mut *tx)
                .await?;
        let discovery_state = discovery_state_for(repo.slug, visibility, &rules);
        sqlx::query("UPDATE repos SET discovery_state = $2 WHERE id = $1")
            .bind(repo_id)
            .bind(discovery_state.as_str())
            .execute(&mut *tx)
            .await?;
        let fetch_queued = if discovery_state == DiscoveryState::Included {
            enqueue_job_unless_in_flight(&mut tx, JobKind::Fetch, repo_id).await?
        } else {
            false
        };
        tx.commit().await?;
        Ok(AddRepoOutcome {
            repo_id,
            created,
            fetch_queued,
        })
    }

    /// Every registered repo with its sync position: last synced commit,
    /// the in-flight fetch job, if any, and its current Shard, if any.
    pub async fn admin_status(&self) -> anyhow::Result<Vec<RepoSyncStatus>> {
        let rows = sqlx::query_as(
            // Plain joins suffice: jobs_one_in_flight_per_repo_kind
            // guarantees at most one non-done job per (repo, kind).
            "SELECT r.slug, f.base_url AS forge, r.visibility, r.discovery_state,
                    r.last_synced_commit,
                    j.state AS job_state, coalesce(j.attempts, 0) AS attempts,
                    j.last_error,
                    i.state AS index_job_state,
                    coalesce(i.attempts, 0) AS index_attempts,
                    i.last_error AS index_last_error,
                    s.revision AS shard_revision,
                    s.node_count AS shard_node_count,
                    s.edge_count AS shard_edge_count
             FROM repos r
             JOIN forges f ON f.id = r.forge_id
             LEFT JOIN shards s ON s.id = r.current_shard_id
             LEFT JOIN jobs j
                 ON j.repo_id = r.id AND j.kind = 'fetch' AND j.state <> 'done'
             LEFT JOIN jobs i
                 ON i.repo_id = r.id AND i.kind = 'index' AND i.state <> 'done'
             ORDER BY r.slug",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// How many repos are indexed into the Knowledge Graph: those whose
    /// current-Shard pointer is set.
    pub async fn indexed_repo_count(&self) -> anyhow::Result<i64> {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM repos
             WHERE discovery_state = 'included' AND current_shard_id IS NOT NULL",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }

    /// Resolve a repo qualifier (see [`repo_qualifier`]) to the repo and
    /// its current Shard pointer. Resolved per query, so a pointer swap
    /// is picked up by the very next request, no restart.
    pub async fn verb_target(&self, qualifier: &str) -> anyhow::Result<Option<VerbTarget>> {
        let target = sqlx::query_as(
            "SELECT r.id AS repo_id, s.revision FROM repos r
             LEFT JOIN shards s ON s.id = r.current_shard_id
             WHERE r.qualifier = $1 AND r.discovery_state = 'included'",
        )
        .bind(qualifier)
        .fetch_optional(&self.pool)
        .await
        .context("resolving the repo qualifier")?;
        Ok(target)
    }

    /// Every indexed repo whose current Shard is at the caller's revision
    /// suffix — the fan-out set the lexical `search` Verb queries when no
    /// `repos` filter narrows it (RFC 0001 §7). The suffix encodes the pass
    /// and schema version (`-syntactic-v4`), so a repo still pointing at an
    /// older-schema Shard mid-migration is simply absent (it has no
    /// current-schema segment to search yet), rather than failing the whole
    /// org-wide search. Resolved per query, so a newly indexed repo joins
    /// the next search and a pointer swap is picked up without a restart.
    pub async fn indexed_repos(&self, revision_suffix: &str) -> anyhow::Result<Vec<IndexedRepo>> {
        let repos = sqlx::query_as(
            "SELECT r.id AS repo_id, r.qualifier, s.revision FROM repos r
             JOIN shards s ON s.id = r.current_shard_id
             WHERE r.discovery_state = 'included'
               AND right(s.revision, length($1)) = $1
             ORDER BY r.qualifier",
        )
        .bind(revision_suffix)
        .fetch_all(&self.pool)
        .await
        .context("listing indexed repos for search")?;
        Ok(repos)
    }
}

#[cfg(test)]
mod tests {
    use super::{REPO_QUALIFIER_SQL, repo_qualifier};

    const HYGIENE_MIGRATION: &str = include_str!("../migrations/0011_job_queue_hygiene.sql");

    /// One direction of the single-sourced qualifier grammar: the SQL
    /// rendering the migration re-derives with is the constant the e2e
    /// suite pins to `repo_qualifier` — so neither the migration nor the
    /// Rust function can drift alone.
    #[test]
    fn the_qualifier_migration_uses_the_pinned_sql_rendering() {
        assert!(
            HYGIENE_MIGRATION.contains(REPO_QUALIFIER_SQL),
            "migration 0011 must re-derive qualifiers with REPO_QUALIFIER_SQL verbatim"
        );
    }

    #[test]
    fn qualifiers_join_the_schemeless_forge_root_with_the_slug() {
        assert_eq!(
            repo_qualifier("https://github.com", "acme/widgets"),
            "github.com/acme/widgets"
        );
        assert_eq!(
            repo_qualifier("https://git.corp.example:8443", "acme/widgets"),
            "git.corp.example:8443/acme/widgets"
        );
        // The degenerate file root ("file:///", RepoLocator's base for a
        // two-segment path) must not double the slash.
        assert_eq!(repo_qualifier("file:///", "srv/repo"), "/srv/repo");
        assert_eq!(
            repo_qualifier("file:///tmp/fixtures", "acme/widgets"),
            "/tmp/fixtures/acme/widgets"
        );
    }
}

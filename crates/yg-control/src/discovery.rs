//! Forge repository discovery and inclusion rules.

use sqlx::{Acquire, PgPool};

use crate::ControlPlane;
use crate::forges::{ForgeUrl, StoredForgeKind, lock_forge_for_update};
use crate::jobs::{JobKind, enqueue_job_unless_in_flight};
use crate::repos::{RepoVisibility, repo_qualifier};

/// Two-key advisory-lock namespace for one complete Forge-org discovery
/// sweep. The second key is PostgreSQL's stable hash of the bigint org id.
const DISCOVERY_SWEEP_LOCK_NAMESPACE: i32 = 0x5947_4453;

/// One connected org due for repository discovery.
#[derive(Debug, sqlx::FromRow)]
pub struct DueDiscovery {
    pub org_id: i64,
    pub forge_id: i64,
    /// Maximum Forge requests per minute shared by the worker fleet.
    pub rate_budget: i32,
    pub forge_kind: String,
    pub base_url: ForgeUrl,
    /// REST API root from the Forge record; `None` when the record
    /// predates the field (re-adding the forge backfills it).
    pub api_root: Option<ForgeUrl>,
    pub org_slug: String,
    pub token_env: Option<String>,
}

pub struct DiscoveredRepo<'a> {
    pub slug: &'a str,
    pub visibility: RepoVisibility,
    pub fetch_depth: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum RuleAction {
    Include,
    Exclude,
}

impl RuleAction {
    #[cfg(test)]
    const ALL: [Self; 2] = [Self::Include, Self::Exclude];

    fn as_str(self) -> &'static str {
        match self {
            Self::Include => "include",
            Self::Exclude => "exclude",
        }
    }
}

/// Whether a repo takes part in Sync. Only included repos are fetched
/// and indexed; a discovered repo waits for a rule to include it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum DiscoveryState {
    Discovered,
    Included,
    Excluded,
}

impl DiscoveryState {
    #[cfg(test)]
    const ALL: [Self; 3] = [Self::Discovered, Self::Included, Self::Excluded];

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Included => "included",
            Self::Excluded => "excluded",
        }
    }
}

pub struct AddRule<'a> {
    pub forge_id: i64,
    pub pattern: &'a str,
    pub action: RuleAction,
    pub applies_to_private: bool,
}

pub struct AddRuleOutcome {
    pub created: bool,
    pub repos_reconsidered: u64,
    pub fetches_queued: u64,
}

#[derive(Debug, sqlx::FromRow)]
pub struct DiscoveryRule {
    pub forge: ForgeUrl,
    pub pattern: String,
    pub action: RuleAction,
    pub applies_to_private: bool,
}

/// A repository slug returned by Forge discovery and rejected because its
/// qualifier is already owned by another registered repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictingDiscoverySlug(String);

impl ConflictingDiscoverySlug {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An external-id qualifier that caused a Forge discovery collision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictingRepoQualifier(String);

impl ConflictingRepoQualifier {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The connected Forge organization whose listing produced a conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictingDiscoveryOrg(String);

impl ConflictingDiscoveryOrg {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One durable qualifier collision surfaced by the Admin status endpoint.
#[derive(Debug)]
pub struct DiscoveryQualifierConflict {
    pub forge: ForgeUrl,
    pub org: ConflictingDiscoveryOrg,
    pub slug: ConflictingDiscoverySlug,
    pub qualifier: ConflictingRepoQualifier,
}

#[derive(sqlx::FromRow)]
pub(super) struct RuleRow {
    pattern: String,
    action: RuleAction,
    applies_to_private: bool,
}

impl ControlPlane {
    /// Claim one org whose discovery schedule is due, advancing it by
    /// `interval` before the caller lists the Forge. A crashed discovery
    /// therefore costs at most one interval; manual/on-demand callers use
    /// [`Self::discover_forge_repos`] directly.
    pub async fn claim_due_discovery(
        &self,
        interval: std::time::Duration,
    ) -> anyhow::Result<Option<DueDiscovery>> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query_as(
            "WITH due AS (
                 SELECT id FROM forge_orgs
                 WHERE next_discovery_at <= now()
                 ORDER BY next_discovery_at
                 FOR UPDATE SKIP LOCKED
                 LIMIT 1
             )
             UPDATE forge_orgs o
             SET next_discovery_at = now() + make_interval(secs => $1)
             FROM due, forges f
             WHERE o.id = due.id AND f.id = o.forge_id
             RETURNING o.id AS org_id, f.id AS forge_id, f.rate_budget,
                       f.kind AS forge_kind,
                       f.base_url, f.api_root, o.org_slug,
                       coalesce(o.token_env, f.token_env) AS token_env",
        )
        .bind(interval.as_secs_f64())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Reconcile the repositories returned by one Forge org discovery.
    /// Public/internal repos are included by default. Private repos stay
    /// discovered-only unless the winning rule explicitly applies to
    /// private repos and includes them.
    pub async fn discover_forge_repos(
        &self,
        org_id: i64,
        repos: &[DiscoveredRepo<'_>],
    ) -> anyhow::Result<u64> {
        // Scheduled and on-demand discovery can overlap. Serialize complete
        // listings for one org so an older sweep cannot prune a conflict a
        // newer sweep just observed. This coordination transaction touches no
        // repo or rule rows; every repository still commits independently.
        let mut sweep = begin_discovery_sweep(&self.pool, org_id).await?;
        let (forge_id, base_url): (i64, ForgeUrl) = sqlx::query_as(
            "SELECT f.id, f.base_url
             FROM forge_orgs o JOIN forges f ON f.id = o.forge_id
             WHERE o.id = $1",
        )
        .bind(org_id)
        .fetch_one(&mut *sweep)
        .await?;
        let mut fetches_queued = 0;
        for repo in repos {
            // One repository is one reconciliation transaction. A durable
            // collision therefore cannot roll back valid neighbors in the
            // same Forge listing. Locking the Forge first also serializes the
            // rule snapshot with add_rule's forge -> repos lock order.
            let mut tx = self.pool.begin().await?;
            lock_forge_for_update(&mut tx, forge_id).await?;
            let rules = rules_for_forge(&mut tx, forge_id).await?;
            let state = discovery_state_for(repo.slug, repo.visibility, &rules);
            let qualifier = repo_qualifier(base_url.as_str(), repo.slug);
            // A savepoint keeps a genuine qualifier violation from aborting
            // the per-repo transaction before its durable conflict can be
            // recorded. Ignore a concurrent registration of this exact Forge
            // repo, then select it for the normal reconciliation path. A
            // no-op DO UPDATE cannot safely handle a row inserted by a BEFORE
            // INSERT trigger in the same command.
            let mut insert = tx.begin().await?;
            let inserted: Result<Option<(i64, DiscoveryState)>, sqlx::Error> = sqlx::query_as(
                "INSERT INTO repos
                    (forge_id, slug, visibility, discovery_state, fetch_depth, qualifier,
                     registration_base_url)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (forge_id, slug) DO NOTHING
                 RETURNING id, discovery_state",
            )
            .bind(forge_id)
            .bind(repo.slug)
            .bind(repo.visibility.as_str())
            .bind(state.as_str())
            .bind(repo.fetch_depth)
            .bind(&qualifier)
            .bind(base_url.as_str())
            .fetch_optional(&mut *insert)
            .await;
            let (repo_id, created, previous_state) = match inserted {
                Ok(Some((repo_id, discovery_state))) => {
                    insert.commit().await?;
                    (repo_id, true, discovery_state)
                }
                Ok(None) => {
                    let same_repo: Option<(i64, DiscoveryState)> = sqlx::query_as(
                        "SELECT id, discovery_state FROM repos
                         WHERE forge_id = $1 AND slug = $2
                         FOR UPDATE",
                    )
                    .bind(forge_id)
                    .bind(repo.slug)
                    .fetch_optional(&mut *insert)
                    .await?;
                    let Some((repo_id, discovery_state)) = same_repo else {
                        anyhow::bail!("same-repository conflict has no owning repository");
                    };
                    insert.commit().await?;
                    (repo_id, false, discovery_state)
                }
                Err(sqlx::Error::Database(error))
                    if error.constraint() == Some("repos_qualifier") =>
                {
                    insert.rollback().await?;
                    let conflicting_repo: Option<(i64,)> =
                        sqlx::query_as("SELECT id FROM repos WHERE qualifier = $1")
                            .bind(&qualifier)
                            .fetch_optional(&mut *tx)
                            .await?;
                    let Some((conflicting_repo_id,)) = conflicting_repo else {
                        anyhow::bail!("qualifier violation has no owning repository");
                    };
                    sqlx::query(
                        "INSERT INTO forge_discovery_qualifier_conflicts
                             (forge_org_id, slug, conflicting_repo_id)
                         VALUES ($1, $2, $3)
                         ON CONFLICT (forge_org_id, slug) DO UPDATE
                         SET conflicting_repo_id = excluded.conflicting_repo_id,
                             last_seen_at = now()",
                    )
                    .bind(org_id)
                    .bind(repo.slug)
                    .bind(conflicting_repo_id)
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let was_included = !created && previous_state == DiscoveryState::Included;
            sqlx::query(
                "UPDATE repos
                 SET visibility = $2,
                     discovery_state = $3,
                     fetch_depth = coalesce($4, fetch_depth)
                 WHERE id = $1",
            )
            .bind(repo_id)
            .bind(repo.visibility.as_str())
            .bind(state.as_str())
            .bind(repo.fetch_depth)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "DELETE FROM forge_discovery_qualifier_conflicts
                 WHERE forge_org_id = $1 AND slug = $2",
            )
            .bind(org_id)
            .bind(repo.slug)
            .execute(&mut *tx)
            .await?;
            if state == DiscoveryState::Included
                && !was_included
                && enqueue_job_unless_in_flight(&mut tx, JobKind::Fetch, repo_id).await?
            {
                fetches_queued += 1;
            } else if state != DiscoveryState::Included && was_included {
                remove_repo_from_indexing(&mut tx, repo_id).await?;
            }
            tx.commit().await?;
        }
        // The listing is complete, so conflicts absent from it are resolved.
        // Keep this cleanup outside every repo transaction so handled
        // qualifier collisions cannot prune one another mid-sweep.
        let listed_slugs: Vec<String> = repos.iter().map(|repo| repo.slug.to_owned()).collect();
        sqlx::query(
            "DELETE FROM forge_discovery_qualifier_conflicts
             WHERE forge_org_id = $1 AND NOT (slug = ANY($2))",
        )
        .bind(org_id)
        .bind(listed_slugs)
        .execute(&mut *sweep)
        .await?;
        sqlx::query("UPDATE forge_orgs SET last_discovered_at = now() WHERE id = $1")
            .bind(org_id)
            .execute(&mut *sweep)
            .await?;
        sweep.commit().await?;
        Ok(fetches_queued)
    }

    /// Add an include/exclude rule and immediately re-evaluate known
    /// repos for that forge. Precedence is centralized in the
    /// discovery-state evaluator and documented in the ADR/RFC docs.
    pub async fn add_rule(&self, rule: AddRule<'_>) -> anyhow::Result<AddRuleOutcome> {
        let mut tx = self.pool.begin().await?;
        lock_forge_for_update(&mut tx, rule.forge_id).await?;
        let created = put_rule_newest(
            &mut tx,
            rule.forge_id,
            rule.pattern,
            rule.action,
            rule.applies_to_private,
        )
        .await?;

        let rules = rules_for_forge(&mut tx, rule.forge_id).await?;
        let repos: Vec<(i64, String, RepoVisibility, DiscoveryState)> = sqlx::query_as(
            "SELECT id, slug, visibility, discovery_state
             FROM repos
             WHERE forge_id = $1
             ORDER BY id
             FOR UPDATE",
        )
        .bind(rule.forge_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut fetches_queued = 0;
        for (repo_id, slug, visibility, previous_state) in &repos {
            let was_included = *previous_state == DiscoveryState::Included;
            let state = discovery_state_for(slug, *visibility, &rules);
            sqlx::query("UPDATE repos SET discovery_state = $2 WHERE id = $1")
                .bind(repo_id)
                .bind(state.as_str())
                .execute(&mut *tx)
                .await?;
            if state == DiscoveryState::Included
                && !was_included
                && enqueue_job_unless_in_flight(&mut tx, JobKind::Fetch, *repo_id).await?
            {
                fetches_queued += 1;
            } else if state != DiscoveryState::Included && was_included {
                remove_repo_from_indexing(&mut tx, *repo_id).await?;
            }
        }
        let repos_reconsidered = repos.len() as u64;
        tx.commit().await?;
        Ok(AddRuleOutcome {
            created,
            repos_reconsidered,
            fetches_queued,
        })
    }

    pub async fn request_discovery(
        &self,
        base_url: &str,
        org_slug: &str,
    ) -> anyhow::Result<Option<StoredForgeKind>> {
        let row: Option<(String,)> = sqlx::query_as(
            "UPDATE forge_orgs o
             SET next_discovery_at = now()
             FROM forges f
             WHERE f.id = o.forge_id AND f.base_url = $1 AND o.org_slug = $2
             RETURNING f.kind",
        )
        .bind(base_url)
        .bind(org_slug)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(kind,)| StoredForgeKind::new(kind)))
    }

    pub async fn rules(&self) -> anyhow::Result<Vec<DiscoveryRule>> {
        let rows = sqlx::query_as(
            "SELECT f.base_url AS forge, r.pattern, r.action, r.applies_to_private
             FROM rules r JOIN forges f ON f.id = r.forge_id
             ORDER BY f.base_url, length(r.pattern) DESC, r.created_at DESC, r.id DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Qualifier collisions recorded while reconciling Forge listings.
    /// These are separate from repo status because the unique qualifier
    /// constraint deliberately prevents the discovered repository from
    /// acquiring a `repos` row.
    pub async fn admin_discovery_conflicts(
        &self,
    ) -> anyhow::Result<Vec<DiscoveryQualifierConflict>> {
        let rows: Vec<(ForgeUrl, String, String, String)> = sqlx::query_as(
            "SELECT f.base_url, o.org_slug, c.slug, r.qualifier
             FROM forge_discovery_qualifier_conflicts c
             JOIN forge_orgs o ON o.id = c.forge_org_id
             JOIN forges f ON f.id = o.forge_id
             JOIN repos r ON r.id = c.conflicting_repo_id
             ORDER BY f.base_url, o.org_slug, c.slug",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(forge, org, slug, qualifier)| DiscoveryQualifierConflict {
                forge,
                org: ConflictingDiscoveryOrg(org),
                slug: ConflictingDiscoverySlug(slug),
                qualifier: ConflictingRepoQualifier(qualifier),
            })
            .collect())
    }
}

pub(super) async fn rules_for_forge(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    forge_id: i64,
) -> anyhow::Result<Vec<RuleRow>> {
    let rules = sqlx::query_as(
        "SELECT pattern, action, applies_to_private
         FROM rules
         WHERE forge_id = $1
         ORDER BY length(pattern) DESC, created_at DESC, id DESC",
    )
    .bind(forge_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rules)
}

async fn begin_discovery_sweep(
    pool: &PgPool,
    org_id: i64,
) -> anyhow::Result<sqlx::Transaction<'_, sqlx::Postgres>> {
    loop {
        let mut tx = pool.begin().await?;
        let (locked,): (bool,) =
            sqlx::query_as("SELECT pg_try_advisory_xact_lock($1, hashint8($2))")
                .bind(DISCOVERY_SWEEP_LOCK_NAMESPACE)
                .bind(org_id)
                .fetch_one(&mut *tx)
                .await?;
        if locked {
            return Ok(tx);
        }
        // Never pin a pool connection while another sweep owns the lock: the
        // owner needs a second connection for its independent per-repo tx.
        tx.rollback().await?;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

pub(super) async fn put_rule_newest(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    forge_id: i64,
    pattern: &str,
    action: RuleAction,
    applies_to_private: bool,
) -> anyhow::Result<bool> {
    let (created,): (bool,) = sqlx::query_as(
        "INSERT INTO rules (forge_id, pattern, action, applies_to_private)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (forge_id, pattern, action) DO UPDATE
         SET applies_to_private = excluded.applies_to_private,
             created_at = now()
         RETURNING (xmax = 0)",
    )
    .bind(forge_id)
    .bind(pattern)
    .bind(action.as_str())
    .bind(applies_to_private)
    .fetch_one(&mut **tx)
    .await?;
    Ok(created)
}

async fn remove_repo_from_indexing(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    repo_id: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE shards
         SET superseded_at = now()
         WHERE id = (SELECT current_shard_id FROM repos WHERE id = $1)",
    )
    .bind(repo_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE repos SET current_shard_id = NULL WHERE id = $1")
        .bind(repo_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE jobs
         SET state = 'done', lease_until = NULL, finished_at = now()
         WHERE repo_id = $1 AND state <> 'done'",
    )
    .bind(repo_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Rule precedence is deterministic: the most specific matching glob
/// (longest pattern) wins, and the newest rule wins ties. Private repos
/// only consider rules with `applies_to_private`, making private indexing
/// an explicit opt-in path per ADR 0001.
pub(super) fn discovery_state_for(
    slug: &str,
    visibility: RepoVisibility,
    rules: &[RuleRow],
) -> DiscoveryState {
    for rule in rules {
        if visibility == RepoVisibility::Private && !rule.applies_to_private {
            continue;
        }
        if glob_matches(&rule.pattern, slug) {
            return match rule.action {
                RuleAction::Include => DiscoveryState::Included,
                RuleAction::Exclude => DiscoveryState::Excluded,
            };
        }
    }
    match visibility {
        RepoVisibility::Private => DiscoveryState::Discovered,
        RepoVisibility::Public | RepoVisibility::Internal => DiscoveryState::Included,
    }
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    let (mut p, mut t) = (0, 0);
    let mut star = None;
    let mut retry_text = 0;

    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            retry_text = t;
        } else if let Some(star_at) = star {
            p = star_at + 1;
            retry_text += 1;
            t = retry_text;
        } else {
            return false;
        }
    }

    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::{DiscoveryState, RuleAction, RuleRow, discovery_state_for, glob_matches};
    use crate::repos::RepoVisibility;

    const SYNC_TRACER_MIGRATION: &str = include_str!("../migrations/0002_sync_tracer.sql");

    #[test]
    fn discovery_globs_match_without_recursive_backtracking() {
        assert!(glob_matches("acme/*", "acme/widgets"));
        assert!(glob_matches("acme/private-?", "acme/private-a"));
        assert!(!glob_matches("acme/private-?", "acme/private-ab"));
        assert!(!glob_matches("acme/*/api", "acme/widgets"));
        assert!(glob_matches("********widgets", "acme/widgets"));
    }

    #[test]
    fn longest_private_applicable_rule_wins_discovery_state() {
        let rules = vec![
            RuleRow {
                pattern: "acme/*".into(),
                action: RuleAction::Include,
                applies_to_private: false,
            },
            RuleRow {
                pattern: "acme/private-*".into(),
                action: RuleAction::Include,
                applies_to_private: true,
            },
        ];
        assert_eq!(
            discovery_state_for("acme/private-widgets", RepoVisibility::Private, &rules),
            DiscoveryState::Included
        );
        assert_eq!(
            discovery_state_for("acme/secret", RepoVisibility::Private, &rules),
            DiscoveryState::Discovered,
            "private repos ignore rules not explicitly marked private"
        );
    }

    #[test]
    fn the_discovery_state_constraint_mirrors_the_rust_vocabulary() {
        let clause = format!(
            "discovery_state IN ({})",
            DiscoveryState::ALL
                .map(|state| format!("'{}'", state.as_str()))
                .join(", ")
        );
        assert!(
            SYNC_TRACER_MIGRATION.contains(&clause),
            "migration 0002 must constrain discovery_state to {clause}"
        );
    }

    #[test]
    fn the_rule_action_constraint_mirrors_the_rust_vocabulary() {
        let clause = format!(
            "action IN ({})",
            RuleAction::ALL
                .map(|action| format!("'{}'", action.as_str()))
                .join(", ")
        );
        assert!(
            SYNC_TRACER_MIGRATION.contains(&clause),
            "migration 0002 must constrain action to {clause}"
        );
    }
}

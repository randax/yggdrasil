//! Forge repository inclusion rules and rule precedence.

use super::DiscoveryState;
use crate::ControlPlane;
use crate::forges::ForgeUrl;
use crate::repos::RepoVisibility;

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

#[derive(sqlx::FromRow)]
pub(crate) struct RuleRow {
    pattern: String,
    action: RuleAction,
    applies_to_private: bool,
}

impl ControlPlane {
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
}

pub(crate) async fn rules_for_forge(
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

pub(crate) async fn put_rule_newest(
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

/// Rule precedence is deterministic: the most specific matching glob
/// (longest pattern) wins, and the newest rule wins ties. Private repos
/// only consider rules with `applies_to_private`, making private indexing
/// an explicit opt-in path per ADR 0001.
pub(crate) fn discovery_state_for(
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

    const SYNC_TRACER_MIGRATION: &str = include_str!("../../migrations/0002_sync_tracer.sql");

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

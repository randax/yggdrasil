//! Forge connections, URL types, and request budgets.

mod budget;
mod url;

pub use self::url::{ForgeUrl, ForgeUrlParseError};
pub use budget::{ForgeBudgetRequestTooLarge, ForgeBudgetTake};

use crate::ControlPlane;

/// A forge org/group connection that discovery should keep reconciling.
pub struct ConnectForgeOrg<'a> {
    /// Forge kind: `github` for issue #10.
    pub forge_kind: &'a str,
    /// Forge root, unique per forge, e.g. `https://github.com`.
    pub base_url: &'a str,
    /// Org or group slug on the forge.
    pub org_slug: &'a str,
    /// Env var the Forge token is read from.
    pub token_env: Option<&'a str>,
    /// REST API root the forge's discovery listing calls — e.g.
    /// `https://api.github.com`, or a test fixture server.
    pub api_root: Option<&'a str>,
}

/// A Forge connection whose URL values were validated by its input boundary.
pub struct ValidatedConnectForgeOrg<'a> {
    pub forge_kind: &'a str,
    pub base_url: &'a ForgeUrl,
    pub org_slug: &'a str,
    pub token_env: Option<&'a str>,
    pub api_root: Option<&'a ForgeUrl>,
}

pub struct ConnectForgeOrgOutcome {
    pub forge_id: i64,
    pub org_id: i64,
    pub forge_kind: StoredForgeKind,
    pub created: bool,
}

/// The forge kind read from a persisted forge record.
pub struct StoredForgeKind(String);

impl StoredForgeKind {
    pub(super) fn new(value: String) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl ControlPlane {
    /// Connect a Forge org/group for recurring discovery. Idempotent:
    /// reconnecting the same org refreshes the token env without
    /// duplicating the connection.
    pub async fn connect_forge_org(
        &self,
        org: ConnectForgeOrg<'_>,
    ) -> anyhow::Result<ConnectForgeOrgOutcome> {
        let base_url = ForgeUrl::parse(org.base_url)?;
        let api_root = org.api_root.map(ForgeUrl::parse).transpose()?;
        self.connect_validated_forge_org(ValidatedConnectForgeOrg {
            forge_kind: org.forge_kind,
            base_url: &base_url,
            org_slug: org.org_slug,
            token_env: org.token_env,
            api_root: api_root.as_ref(),
        })
        .await
    }

    /// Connect a Forge org after its input boundary has validated its URLs.
    pub async fn connect_validated_forge_org(
        &self,
        org: ValidatedConnectForgeOrg<'_>,
    ) -> anyhow::Result<ConnectForgeOrgOutcome> {
        let mut tx = self.pool.begin().await?;
        let (forge_id, forge_kind): (i64, String) = sqlx::query_as(
            "INSERT INTO forges (kind, base_url, token_env, api_root) VALUES ($1, $2, $3, $4)
             ON CONFLICT (base_url) DO UPDATE
             SET kind = excluded.kind,
                 token_env = coalesce(excluded.token_env, forges.token_env),
                 api_root = coalesce(excluded.api_root, forges.api_root)
             RETURNING id, kind",
        )
        .bind(org.forge_kind)
        .bind(org.base_url.as_str())
        .bind(org.token_env)
        .bind(org.api_root.map(ForgeUrl::as_str))
        .fetch_one(&mut *tx)
        .await?;
        let (org_id, created): (i64, bool) = sqlx::query_as(
            "INSERT INTO forge_orgs (forge_id, org_slug, token_env) VALUES ($1, $2, $3)
             ON CONFLICT (forge_id, org_slug) DO UPDATE
             SET token_env = coalesce(excluded.token_env, forge_orgs.token_env)
             RETURNING id, (xmax = 0)",
        )
        .bind(forge_id)
        .bind(org.org_slug)
        .bind(org.token_env)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ConnectForgeOrgOutcome {
            forge_id,
            org_id,
            forge_kind: StoredForgeKind::new(forge_kind),
            created,
        })
    }

    pub async fn forge_id_by_base_url(&self, base_url: &str) -> anyhow::Result<Option<i64>> {
        let row: Option<(i64,)> = sqlx::query_as("SELECT id FROM forges WHERE base_url = $1")
            .bind(base_url)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(id,)| id))
    }

    /// The explicitly configured Forge kind for an exact clone root, if any.
    ///
    /// Repository registration also creates Forge rows. Those incidental rows
    /// must not participate in configured-Forge classification: doing so would
    /// turn a second-scheme registration into an idempotent re-add instead of
    /// the pinned repo-qualifier conflict.
    pub async fn configured_forge_kind_by_base_url(
        &self,
        base_url: &ForgeUrl,
    ) -> anyhow::Result<Option<StoredForgeKind>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT f.kind FROM forges f
             WHERE f.base_url = $1
               AND EXISTS (SELECT 1 FROM forge_orgs o WHERE o.forge_id = f.id)",
        )
        .bind(base_url.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(kind,)| StoredForgeKind::new(kind)))
    }
}

pub(super) async fn lock_forge_for_update(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    forge_id: i64,
) -> anyhow::Result<()> {
    let locked: Option<(i64,)> = sqlx::query_as("SELECT id FROM forges WHERE id = $1 FOR UPDATE")
        .bind(forge_id)
        .fetch_optional(&mut **tx)
        .await?;
    if locked.is_none() {
        anyhow::bail!("forge {forge_id} does not exist");
    }
    Ok(())
}

//! Shared Forge request budgets and cooldowns.

use crate::ControlPlane;

/// Result of atomically charging the fleet-wide request budget for a Forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgeBudgetTake {
    /// The requested tokens were reserved for the caller.
    Granted,
    /// The shared bucket is empty or cooling down. No token was reserved.
    RetryAfter(std::time::Duration),
}

/// A token reservation that can never fit in the Forge bucket's configured
/// one-minute capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForgeBudgetRequestTooLarge {
    requested: u32,
    capacity: u32,
}

impl std::fmt::Display for ForgeBudgetRequestTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Forge budget request for {} tokens exceeds capacity {}",
            self.requested, self.capacity
        )
    }
}

impl std::error::Error for ForgeBudgetRequestTooLarge {}

#[derive(sqlx::FromRow)]
struct ForgeBudgetState {
    tokens: f64,
    refill_per_second: f64,
    elapsed_seconds: f64,
    cooldown_seconds: Option<f64>,
    rate_budget: i32,
}

fn forge_budget_retry_after(cooldown_wait: f64, refill_wait: f64) -> std::time::Duration {
    std::time::Duration::from_secs_f64(cooldown_wait + refill_wait)
}

impl ControlPlane {
    /// Atomically reserve `token_count` requests from one Forge's fleet-wide
    /// token bucket. The database clock drives refill and cooldown timing, and
    /// the locked row makes concurrent workers observe one shared balance. The
    /// per-Forge `FOR UPDATE` row lock is a deliberate fleet-wide serialization
    /// point; this transaction remains short and performs no network I/O.
    pub async fn take_forge_budget(
        &self,
        forge_id: i64,
        token_count: std::num::NonZeroU32,
    ) -> anyhow::Result<ForgeBudgetTake> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO forge_rate_budgets
                 (forge_id, tokens, refill_per_second, updated_at)
             SELECT id, rate_budget::double precision,
                    rate_budget::double precision / 60.0, clock_timestamp()
             FROM forges
             WHERE id = $1
             ON CONFLICT (forge_id) DO NOTHING",
        )
        .bind(forge_id)
        .execute(&mut *tx)
        .await?;
        let state: ForgeBudgetState = sqlx::query_as(
            "SELECT b.tokens, b.refill_per_second,
                    greatest(extract(epoch FROM clock_timestamp() - b.updated_at), 0)::float8
                        AS elapsed_seconds,
                    CASE WHEN b.cooldown_until > clock_timestamp()
                         THEN extract(epoch FROM b.cooldown_until - clock_timestamp())::float8
                    END AS cooldown_seconds,
                    f.rate_budget
             FROM forge_rate_budgets b
             JOIN forges f ON f.id = b.forge_id
             WHERE b.forge_id = $1
             FOR UPDATE OF b",
        )
        .bind(forge_id)
        .fetch_one(&mut *tx)
        .await?;

        let requested_count = token_count.get();
        let capacity_count = u32::try_from(state.rate_budget)?;
        if requested_count > capacity_count {
            return Err(ForgeBudgetRequestTooLarge {
                requested: requested_count,
                capacity: capacity_count,
            }
            .into());
        }
        let capacity = f64::from(state.rate_budget);
        let old_capacity = state.refill_per_second * 60.0;
        let refilled =
            (state.tokens + state.elapsed_seconds * state.refill_per_second).min(old_capacity);
        let available = refilled.min(capacity);
        let requested = f64::from(requested_count);
        let cooldown_wait = state.cooldown_seconds.unwrap_or(0.0);
        let granted = cooldown_wait <= 0.0 && available >= requested;
        let remaining = if granted {
            available - requested
        } else {
            available
        };
        sqlx::query(
            "UPDATE forge_rate_budgets
             SET tokens = $2, refill_per_second = $3,
                 updated_at = greatest(updated_at, clock_timestamp())
             WHERE forge_id = $1",
        )
        .bind(forge_id)
        .bind(remaining)
        .bind(capacity / 60.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        if granted {
            Ok(ForgeBudgetTake::Granted)
        } else {
            let refill_wait = ((requested - available).max(0.0) * 60.0) / capacity;
            Ok(ForgeBudgetTake::RetryAfter(forge_budget_retry_after(
                cooldown_wait,
                refill_wait,
            )))
        }
    }

    /// Return a request reservation after a response the Forge declares free.
    /// Refilling and capping happen under the same per-Forge row lock as a
    /// reservation, so concurrent workers cannot inflate the shared bucket.
    pub async fn refund_forge_budget(
        &self,
        forge_id: i64,
        token_count: std::num::NonZeroU32,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO forge_rate_budgets
                 (forge_id, tokens, refill_per_second, updated_at)
             SELECT id, rate_budget::double precision,
                    rate_budget::double precision / 60.0, clock_timestamp()
             FROM forges
             WHERE id = $1
             ON CONFLICT (forge_id) DO NOTHING",
        )
        .bind(forge_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE forge_rate_budgets b
             SET tokens = CASE
                     WHEN b.cooldown_until > clock_timestamp() THEN 0
                     ELSE least(
                         f.rate_budget::double precision,
                         least(
                             b.tokens + greatest(
                                 extract(epoch FROM clock_timestamp() - b.updated_at), 0
                             ) * (f.rate_budget::double precision / 60.0),
                             f.rate_budget::double precision
                         ) + $2
                     )
                 END,
                 refill_per_second = f.rate_budget::double precision / 60.0,
                 updated_at = greatest(b.updated_at, clock_timestamp())
             FROM forges f
             WHERE b.forge_id = $1 AND f.id = b.forge_id",
        )
        .bind(forge_id)
        .bind(f64::from(token_count.get()))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Extend one Forge's fleet-wide cooldown, never shortening a cooldown
    /// another worker already reported. Cooldown drains the bucket and defers
    /// refill until the effective deadline, so expiry resumes empty instead of
    /// releasing a burst. Extends-only behavior is deliberate: one anomalous
    /// `Retry-After` can idle the fleet, accepted in favor of honoring every
    /// worker's backoff. Returns when the drained bucket can next grant one
    /// request: the remaining cooldown plus a fresh token's refill time.
    pub async fn cool_down_forge(
        &self,
        forge_id: i64,
        cooldown: std::time::Duration,
    ) -> anyhow::Result<std::time::Duration> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO forge_rate_budgets
                 (forge_id, tokens, refill_per_second, updated_at)
             SELECT id, rate_budget::double precision,
                    rate_budget::double precision / 60.0, clock_timestamp()
             FROM forges
             WHERE id = $1
             ON CONFLICT (forge_id) DO NOTHING",
        )
        .bind(forge_id)
        .execute(&mut *tx)
        .await?;
        let (cooldown_wait, refill_wait): (f64, f64) = sqlx::query_as(
            "UPDATE forge_rate_budgets b
             SET tokens = 0,
                 refill_per_second = f.rate_budget::double precision / 60.0,
                 cooldown_until = greatest(
                     coalesce(b.cooldown_until, clock_timestamp()),
                     clock_timestamp() + make_interval(secs => $2)
                 ),
                 updated_at = greatest(
                     coalesce(b.cooldown_until, clock_timestamp()),
                     clock_timestamp() + make_interval(secs => $2)
                 )
             FROM forges f
             WHERE b.forge_id = $1 AND f.id = b.forge_id
             RETURNING extract(epoch FROM b.cooldown_until - clock_timestamp())::float8,
                       60.0 / f.rate_budget::double precision",
        )
        .bind(forge_id)
        .bind(cooldown.as_secs_f64())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(forge_budget_retry_after(
            cooldown_wait.max(0.0),
            refill_wait,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::forge_budget_retry_after;

    #[test]
    fn drained_forge_cooldown_includes_post_cooldown_refill() {
        assert_eq!(
            forge_budget_retry_after(30.0, 60.0),
            std::time::Duration::from_secs(90)
        );
        assert_eq!(
            forge_budget_retry_after(0.0, 60.0),
            std::time::Duration::from_secs(60)
        );
    }
}

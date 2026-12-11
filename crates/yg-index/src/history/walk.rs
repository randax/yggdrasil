use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use yg_oid::ObjectId;
use yg_shard::HistoryFacts;

use super::facts::parse_history;

/// Local git invocations run with lazy fetching disabled, kill-on-drop
/// and a deadline, so a sick mirror cannot starve fetches indefinitely.
const HISTORY_LOG_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const HISTORY_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// A shallow (or unreadable) mirror never establishes complete history.
pub(crate) async fn is_complete_mirror(git_dir: &Path) -> bool {
    let mut cmd = yg_sync::local_git_command(git_dir);
    cmd.args(["rev-parse", "--is-shallow-repository"]);
    match tokio::time::timeout(HISTORY_PROBE_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) => output.status.success() && output.stdout == b"false\n",
        _ => false,
    }
}

/// Rewrites and missing commits make an incremental range unsafe. Treat
/// any failed local ancestry probe as not-ancestor, including a timeout.
pub(crate) async fn is_ancestor(git_dir: &Path, previous: &ObjectId, commit: &ObjectId) -> bool {
    let mut cmd = yg_sync::local_git_command(git_dir);
    cmd.args([
        "merge-base",
        "--is-ancestor",
        previous.as_str(),
        commit.as_str(),
    ]);
    matches!(
        tokio::time::timeout(HISTORY_PROBE_TIMEOUT, cmd.output()).await,
        Ok(Ok(output)) if output.status.success()
    )
}

/// `git log` ran and did not succeed.
#[derive(Debug, thiserror::Error)]
#[error("reading history for {revision}: git log failed: {diagnostic}")]
pub(crate) struct GitLogFailed {
    revision: String,
    /// `None` when a signal ended git before it could exit.
    exit_code: Option<i32>,
    diagnostic: String,
}

impl GitLogFailed {
    /// Whether git ran to an exit code of its own: its verdict on the
    /// walk, not a kill.
    pub(crate) fn exited_with_code(&self) -> bool {
        self.exit_code.is_some()
    }
}

/// Walk all history or only the disjoint previous..head range. Raw author
/// fields avoid .mailmap reads; --no-renames records a rename as delete+add.
/// Default --name-only suppresses merge diffs (M0 attributes paths per
/// non-merge commit) just as the full walk has always done.
pub(crate) async fn walk_history(
    git_dir: &Path,
    commit: &ObjectId,
    previous: Option<&ObjectId>,
) -> anyhow::Result<HistoryFacts> {
    let revision = match previous {
        Some(previous) => format!("{previous}..{commit}"),
        None => commit.to_string(),
    };
    let mut cmd = yg_sync::local_git_command(git_dir);
    cmd.args(["-c", "core.quotePath=false"])
        .args([
            "log",
            &revision,
            "--no-use-mailmap",
            "--no-renames",
            "--name-only",
            "-z",
        ])
        .arg("--pretty=format:%H%x00%ct%x00%an%x00%ae%x00%s%x00");
    let out = tokio::time::timeout(HISTORY_LOG_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "git log {revision} still running after {} minutes; killed \
                 (hung mirror filesystem?)",
                HISTORY_LOG_TIMEOUT.as_secs() / 60
            )
        })?
        .context("running git log (is git installed on this worker?)")?;
    if !out.status.success() {
        return Err(GitLogFailed {
            revision,
            exit_code: out.status.code(),
            diagnostic: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        }
        .into());
    }

    // Parse the raw git output once, at the process boundary and off the
    // async executor. Lossy UTF-8 preserves the original behavior for
    // names/messages and projection later drops paths absent from the tree.
    tokio::task::spawn_blocking(move || parse_history(&String::from_utf8_lossy(&out.stdout)))
        .await
        .context("history parse task panicked")
}

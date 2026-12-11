//! Local evidence that a mirror is damaged, and the marker that makes the
//! next sync rebuild it.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;

use super::process::local_git_command;

/// Present in a mirror whose objects failed a local integrity check.
const REBUILD_MARKER: &str = "yg-needs-rebuild";

/// A full object check of a large mirror takes minutes; past this the
/// filesystem is sick and the check proves nothing either way.
const INTEGRITY_CHECK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// A failed local object read can leave a mirror with a valid commit but
/// corrupt tree or blob objects. Remember that across job retries.
pub fn mirror_needs_rebuild(mirror: &Path) -> bool {
    mirror.join(REBUILD_MARKER).exists()
}

pub fn mark_mirror_for_rebuild(mirror: &Path) -> anyhow::Result<()> {
    std::fs::write(mirror.join(REBUILD_MARKER), []).context("marking a damaged mirror for rebuild")
}

/// How much of the mirror an integrity check reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrityCheck {
    /// Refs, pack structure, commits and trees: what a failed fetch can
    /// trip over. Blob contents are not read.
    Connectivity,
    /// Every object's contents as well: what a failed local read of a
    /// tree's files can trip over.
    Objects,
}

impl IntegrityCheck {
    fn fsck_args(self) -> &'static [&'static str] {
        match self {
            Self::Connectivity => &[
                "fsck",
                "--connectivity-only",
                "--no-dangling",
                "--no-progress",
            ],
            Self::Objects => &["fsck", "--no-dangling", "--no-progress"],
        }
    }
}

/// Whether git itself reports the mirror as damaged. Objects a partial
/// or shallow clone legitimately lacks are not damage, and neither is a
/// check that could not run or finish (missing binary, timeout, killed):
/// only git's own verdict condemns a mirror.
pub async fn mirror_is_damaged(mirror: &Path, check: IntegrityCheck) -> bool {
    let mut cmd = local_git_command(mirror);
    cmd.args(check.fsck_args())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    matches!(
        tokio::time::timeout(INTEGRITY_CHECK_TIMEOUT, cmd.status()).await,
        Ok(Ok(status)) if status.code().is_some_and(|code| code != 0)
    )
}

/// After a local read of the mirror failed: mark it for rebuilding only
/// if its objects really are damaged. Whatever else made the read fail
/// (a full scratch disk, a killed child) leaves a healthy mirror alone.
pub async fn mark_mirror_if_damaged(mirror: &Path) {
    if !mirror_is_damaged(mirror, IntegrityCheck::Objects).await {
        return;
    }
    if let Err(error) = mark_mirror_for_rebuild(mirror) {
        tracing::warn!(mirror = %mirror.display(), %error, "could not mark mirror for rebuilding");
    }
}

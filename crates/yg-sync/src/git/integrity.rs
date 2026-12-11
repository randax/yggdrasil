//! Local evidence that a mirror is damaged, and the marker that makes the
//! next sync rebuild it.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;

use super::process::local_git_command;

/// Present in a mirror that a failed local read condemned.
const REBUILD_MARKER: &str = "yg-needs-rebuild";

/// Past this the filesystem is sick and the check proves nothing either
/// way.
const INTEGRITY_CHECK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The exit code of a git that `die()`d: it could not run the check at
/// all (unreadable config, not a repository, an object it could not
/// inflate), which is no verdict on the mirror.
const GIT_DIED: i32 = 128;

/// Whether a local read has marked the mirror for rebuilding. The mark
/// persists across job retries until a sync replaces the mirror.
pub fn mirror_needs_rebuild(mirror: &Path) -> bool {
    mirror.join(REBUILD_MARKER).exists()
}

/// Make the next sync replace the mirror with a fresh clone — once the
/// remote answers, never before.
pub fn mark_mirror_for_rebuild(mirror: &Path) -> anyhow::Result<()> {
    std::fs::write(mirror.join(REBUILD_MARKER), []).context("marking a damaged mirror for rebuild")
}

/// Whether `git fsck --connectivity-only` reports the mirror as damaged:
/// refs, pack structure, commits and trees — what a failed fetch can
/// trip over. Objects a partial or shallow clone legitimately lacks are
/// not damage, and neither is a check that gave no verdict.
pub(crate) async fn mirror_is_damaged(mirror: &Path) -> bool {
    let mut cmd = local_git_command(mirror);
    cmd.args([
        "fsck",
        "--connectivity-only",
        "--no-dangling",
        "--no-progress",
    ])
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    match tokio::time::timeout(INTEGRITY_CHECK_TIMEOUT, cmd.status()).await {
        Ok(Ok(status)) => is_damage_verdict(status.code()),
        // Timed out or could not be launched: no verdict.
        Ok(Err(_)) | Err(_) => false,
    }
}

/// fsck reports what it found as a non-zero bitmask of error classes
/// (bad objects, unreachable or missing objects, broken refs, …). A
/// signal (`None`) or git's own `die()` means the check did not finish.
fn is_damage_verdict(exit_code: Option<i32>) -> bool {
    exit_code.is_some_and(|code| code != 0 && code != GIT_DIED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fscks_own_error_bits_are_a_damage_verdict() {
        // Observed on git 2.54: a truncated pack exits 2, a garbage ref 10.
        for code in [1, 2, 8, 10, 66, 130] {
            assert!(is_damage_verdict(Some(code)), "{code}");
        }
        assert!(!is_damage_verdict(Some(0)), "healthy");
        assert!(!is_damage_verdict(Some(GIT_DIED)), "git died");
        assert!(!is_damage_verdict(None), "killed by a signal");
    }
}

//! Local reads of a mirror, and what a failed one says about it.

use std::future::Future;
use std::path::Path;

use yg_sync::BlobHydrationError;

use crate::checkout::TreeExtractionError;
use crate::history::GitLogFailed;

/// The failure of a stage that reads the mirror's own objects.
pub(crate) trait LocalReadError {
    /// Whether git itself rejected a local read: it ran to a failure
    /// exit code of its own. A signal, a timeout, a git that never
    /// started, a failure that belongs to `tar` and a failed network
    /// request all say nothing about the mirror.
    fn git_rejected_local_read(&self) -> bool;
}

impl LocalReadError for BlobHydrationError {
    fn git_rejected_local_read(&self) -> bool {
        Self::git_rejected_local_read(self)
    }
}

impl LocalReadError for TreeExtractionError {
    fn git_rejected_local_read(&self) -> bool {
        Self::git_rejected_local_read(self)
    }
}

/// A failed history build: of everything it does, only `git log` reads
/// the mirror.
impl LocalReadError for anyhow::Error {
    fn git_rejected_local_read(&self) -> bool {
        self.downcast_ref::<GitLogFailed>()
            .is_some_and(GitLogFailed::exited_with_code)
    }
}

/// Run a stage that reads the mirror's objects. When git rejects the
/// read, mark the mirror for the next sync to rebuild. The mirror is
/// never discarded here: the sync path first confirms the remote
/// answers before replacing it.
pub(crate) async fn checked_local_read<T, E: LocalReadError>(
    mirror: &Path,
    read: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let result = read.await;
    if result
        .as_ref()
        .is_err_and(LocalReadError::git_rejected_local_read)
    {
        mark_for_rebuild(mirror);
    }
    result
}

fn mark_for_rebuild(mirror: &Path) {
    match yg_sync::mark_mirror_for_rebuild(mirror) {
        Ok(()) => {
            tracing::warn!(mirror = %mirror.display(), "git rejected a local read; marked the mirror for rebuilding");
        }
        Err(error) => {
            tracing::warn!(mirror = %mirror.display(), %error, "could not mark mirror for rebuilding");
        }
    }
}

#[cfg(test)]
mod tests;

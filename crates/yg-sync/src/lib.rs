//! Sync workers — fetch, poll, and forge-org discovery — dispatching
//! all forge-specific behavior through the [`forge::Forge`] trait.
//! GitHub is the first adapter; a generic git adapter covers plain
//! remotes.

pub mod forge;
mod git;
mod lease;
mod leased_run;
mod locator;
mod metrics;
mod rate;
mod shutdown;
mod tree_blobs;
mod worker;

pub use git::{
    GitExitError, GitFetcher, MirrorGuard, SyncKind, SyncResult, SyncedCommit, forge_token,
    local_git_command, lock_mirror, mark_mirror_for_rebuild, mirror_needs_rebuild, mirror_path,
    remote_head_commit,
};
pub use leased_run::{ControlQueue, JobQueue, LeasedWork, OutcomeTimer, run_leased_job};
pub use locator::{LocatorError, RepoLocator, UnclassifiedRepoLocator, join_clone_url};
pub use metrics::Metrics;
pub use shutdown::{Shutdown, ShutdownCause, ShutdownRequest, ShutdownTrigger, shutdown_channel};
pub use tree_blobs::{BlobHydrationError, hydrate_tree_blobs};
pub use worker::{DiscoveryConfig, PollConfig, SyncWorker};

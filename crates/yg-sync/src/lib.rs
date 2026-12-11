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
    GitFetcher, GitVersion, GitVersionError, IntegrityCheck, MirrorGuard, MirrorSource, SyncKind,
    SyncResult, forge_token, local_git_command, lock_mirror, mark_mirror_for_rebuild,
    mark_mirror_if_damaged, mirror_is_damaged, mirror_needs_rebuild, mirror_path,
    remote_head_commit, require_supported_git,
};
pub use leased_run::{ControlQueue, JobQueue, LeasedWork, OutcomeTimer, run_leased_job};
pub use locator::{LocatorError, RepoLocator, UnclassifiedRepoLocator, join_clone_url};
pub use metrics::Metrics;
pub use shutdown::{Shutdown, ShutdownCause, ShutdownRequest, ShutdownTrigger, shutdown_channel};
pub use tree_blobs::{BlobHydrationError, TreeInspectionError, hydrate_tree_blobs};
pub use worker::{DiscoveryConfig, PollConfig, SyncWorker};

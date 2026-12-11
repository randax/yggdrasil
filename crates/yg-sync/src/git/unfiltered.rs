//! Turning a blobless mirror into a full one.

use std::path::Path;

use anyhow::Context;

use super::git_says_yes;
use super::process::{GitOperation, GitRun};
use super::source::{BRANCH_REFSPEC, MirrorSource, depth_args};
use super::stale_locks::sweep_stale_locks;

/// The config key a partial clone leaves behind; every later fetch
/// reuses the filter it names.
const FILTER_CONFIG: &str = "remote.origin.partialclonefilter";

/// Refetch every branch with all of its blobs and stop filtering later
/// fetches: the mirror then behaves like one cloned from a server
/// without partial-clone support. The way out when a server serves
/// filtered packs but refuses requests for individual objects (protocol
/// v0/v1 without `uploadpack.allowAnySHA1InWant`), where blobs can only
/// arrive as part of a branch.
pub(crate) async fn refetch_unfiltered(
    mirror: &Path,
    source: &MirrorSource<'_>,
) -> anyhow::Result<()> {
    let depth_arg = source.depth_arg();
    // The index job reaches this without a sync, so nothing else has
    // cleared locks a killed fetch left behind.
    sweep_stale_locks(mirror).await;
    // --refetch: negotiate as a fresh clone would, or the server sends
    // nothing for commits the mirror already has. --no-filter overrides
    // the configured filter for this fetch.
    let mut args = vec!["fetch", "--prune", "--quiet", "--refetch", "--no-filter"];
    args.extend(depth_args(mirror, depth_arg.as_deref()));
    args.extend(["origin", BRANCH_REFSPEC]);
    GitRun::in_mirror(mirror, GitOperation::Fetch, &args)
        .auth(source.auth)
        .run()
        .await
        .with_context(|| format!("refetching {} without a blob filter", source.clone_url))?;
    stop_filtering(mirror).await
}

/// Only cleared once the full pack has landed: a failed refetch leaves
/// the mirror exactly as blobless as it was. The mirror stays a promisor
/// remote, so objects of commits no branch reaches any more remain
/// legitimately absent rather than reading as corruption.
async fn stop_filtering(mirror: &Path) -> anyhow::Result<()> {
    // `config --unset` fails on an absent key; a mirror that was already
    // full has none.
    if !git_says_yes(mirror, &["config", "--get", FILTER_CONFIG]).await? {
        return Ok(());
    }
    GitRun::in_mirror(
        mirror,
        GitOperation::Config,
        &["config", "--unset-all", FILTER_CONFIG],
    )
    .run()
    .await
    .context("clearing the mirror's blob filter")?;
    Ok(())
}

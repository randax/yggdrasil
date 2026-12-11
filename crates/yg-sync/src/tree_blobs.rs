//! Materialize the blobs of one commit in a worker's local mirror.
//!
//! All object discovery is local: only the explicit, batched request for
//! missing blobs — and the full refetch behind a refused one — may
//! contact a remote.

mod refusal;

use std::collections::BTreeSet;
use std::path::Path;

use yg_control::{JobStage, StageRecorder, StageTimer};
use yg_oid::{InvalidObjectId, ObjectId};

use crate::forge::GitAuth;
use crate::git::{GitOperation, GitRun, GitRunError, MirrorSource, refetch_unfiltered};
use refusal::remote_refuses_wants;

/// Distinguish a failure to inspect the local mirror from a failure of the
/// explicit network request; the caller must not condemn a mirror merely
/// because its remote is temporarily unreachable.
#[derive(Debug, thiserror::Error)]
pub enum BlobHydrationError {
    #[error("inspecting the mirror's tree: {0}")]
    Inspect(#[from] TreeInspectionError),
    #[error("fetching the tree's missing blobs: {0:#}")]
    Fetch(#[source] anyhow::Error),
    #[error(
        "{missing} blobs of commit {commit} are still missing after refetching every branch — \
         the commit is no longer fetchable from the remote (rewritten history); re-adding the \
         repo queues a fresh fetch whose newer commit supersedes this job"
    )]
    CommitUnfetchable { commit: ObjectId, missing: usize },
}

impl BlobHydrationError {
    /// Whether git itself rejected a local read of the mirror: it ran to
    /// an exit code of its own. A git that was killed, timed out or never
    /// started says nothing about the mirror, and neither does the
    /// network request.
    pub fn git_rejected_local_read(&self) -> bool {
        match self {
            Self::Inspect(TreeInspectionError::Git(error)) => error
                .exit()
                .is_some_and(crate::git::GitExitError::exited_with_code),
            Self::Inspect(TreeInspectionError::Output(_))
            | Self::Fetch(_)
            | Self::CommitUnfetchable { .. } => false,
        }
    }
}

/// Why the mirror's own account of a tree could not be read.
#[derive(Debug, thiserror::Error)]
pub enum TreeInspectionError {
    /// Git could not run, or ran and rejected the read.
    #[error(transparent)]
    Git(#[from] GitRunError),
    /// Git exited cleanly but printed something other than what it was
    /// asked for.
    #[error(transparent)]
    Output(#[from] ObjectOutputError),
}

/// Bring every blob of `commit`'s tree into the mirror, which the caller
/// must hold locked. Blobs already present cost no network call, so full
/// mirrors normally do none. Missing blobs are requested in one batch;
/// only when the remote refuses to serve those ids is the mirror
/// refetched whole, staying a full mirror from then on. Any other
/// failure of the batch is returned as it is.
pub async fn hydrate_tree_blobs(
    mirror: &Path,
    commit: &ObjectId,
    source: &MirrorSource<'_>,
    recorder: &dyn StageRecorder,
) -> Result<(), BlobHydrationError> {
    let missing = inspect_missing_blobs(mirror, commit).await?;
    if missing.is_empty() {
        return Ok(());
    }
    fetch_with_full_fallback(mirror, &missing, source, recorder)
        .await
        .map_err(BlobHydrationError::Fetch)?;
    // The batched request brings exactly what was asked; only the
    // fallback's branch fetch can leave the tree incomplete, when no
    // branch reaches the commit any more.
    let missing = inspect_missing_blobs(mirror, commit).await?.len();
    if missing > 0 {
        return Err(BlobHydrationError::CommitUnfetchable {
            commit: commit.clone(),
            missing,
        });
    }
    Ok(())
}

/// A server may serve filtered packs yet refuse wants for objects it did
/// not advertise (protocol v0/v1 without `uploadpack.allowAnySHA1InWant`),
/// and would refuse identically on every retry. Blobs then only arrive
/// with a branch, so fetch the branches unfiltered. Every other failure
/// — an unreachable remote, a rate limit, a stalled transfer — is
/// transient and returned unchanged: an unfiltered refetch downloads
/// every branch's blob history and makes the mirror permanently full.
async fn fetch_with_full_fallback(
    mirror: &Path,
    missing: &[ObjectId],
    source: &MirrorSource<'_>,
    recorder: &dyn StageRecorder,
) -> anyhow::Result<()> {
    let _stage = StageTimer::new(recorder, JobStage::Fetch);
    let Err(error) = fetch_blobs(mirror, missing, source.auth).await else {
        return Ok(());
    };
    if !remote_refuses_wants(&error) {
        return Err(error.into());
    }
    tracing::warn!(
        clone_url = %source.clone_url,
        %error,
        "the remote refuses requests for individual blobs; refetching the mirror without a blob filter"
    );
    refetch_unfiltered(mirror, source).await
}

/// Request `blobs` by id in one network call.
async fn fetch_blobs(
    mirror: &Path,
    blobs: &[ObjectId],
    auth: Option<&GitAuth>,
) -> Result<(), GitRunError> {
    // Git's own lazy fetching uses the same negotiation algorithm, which
    // avoids expensive commit-graph negotiation when requesting blob ids
    // directly. Our clones have one promisor remote, origin.
    let args = [
        "-c",
        "fetch.negotiationAlgorithm=noop",
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "--stdin",
        "origin",
    ];
    GitRun::in_mirror(mirror, GitOperation::Fetch, &args)
        .auth(auth)
        .stdin(&oid_input(blobs))
        .run()
        .await?;
    Ok(())
}

async fn inspect_missing_blobs(
    mirror: &Path,
    commit: &ObjectId,
) -> Result<Vec<ObjectId>, TreeInspectionError> {
    // Print only object types and ids, so filenames (including whitespace
    // and non-UTF-8 names) never enter the parser. Gitlinks are commits, not
    // blobs; walking the tree does not require their objects to exist.
    let args = [
        "ls-tree",
        "-r",
        "--format=%(objecttype) %(objectname)",
        commit.as_str(),
    ];
    let tree = GitRun::in_mirror(mirror, GitOperation::LsTree, &args)
        .run()
        .await?;
    let ids = tree_blob_ids(&tree)?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let args = ["cat-file", "--batch-check=%(objectname) %(objecttype)"];
    let checked = GitRun::in_mirror(mirror, GitOperation::CatFile, &args)
        .stdin(&oid_input(&ids))
        .run()
        .await?;
    Ok(missing_blob_ids(&ids, &checked)?)
}

/// Git answered a local query with output this module cannot trust.
#[derive(Debug, thiserror::Error)]
pub enum ObjectOutputError {
    #[error("git returned an invalid object id")]
    InvalidId(#[from] InvalidObjectId),
    #[error("git returned an unexpected ls-tree entry")]
    TreeEntry,
    #[error("git returned an unexpected cat-file entry")]
    BatchEntry,
    #[error("git returned the wrong number of cat-file entries")]
    BatchLength,
}

fn tree_blob_ids(tree: &str) -> Result<Vec<ObjectId>, ObjectOutputError> {
    let mut ids = BTreeSet::new();
    for line in tree.lines() {
        let (kind, oid) = line.split_once(' ').ok_or(ObjectOutputError::TreeEntry)?;
        let id = ObjectId::try_from(oid)?;
        match kind {
            "blob" => {
                ids.insert(id);
            }
            "commit" => {} // Submodule gitlink.
            _ => return Err(ObjectOutputError::TreeEntry),
        }
    }
    Ok(ids.into_iter().collect())
}

fn oid_input(ids: &[ObjectId]) -> Vec<u8> {
    let mut input = Vec::new();
    for id in ids {
        input.extend_from_slice(id.as_str().as_bytes());
        input.push(b'\n');
    }
    input
}

fn missing_blob_ids(ids: &[ObjectId], output: &str) -> Result<Vec<ObjectId>, ObjectOutputError> {
    let mut lines = output.lines();
    let mut missing = Vec::new();
    for id in ids {
        let line = lines.next().ok_or(ObjectOutputError::BatchLength)?;
        let kind = line
            .strip_prefix(id.as_str())
            .and_then(|rest| rest.strip_prefix(' '))
            .ok_or(ObjectOutputError::BatchEntry)?;
        match kind {
            "blob" => {}
            "missing" => missing.push(id.clone()),
            _ => return Err(ObjectOutputError::BatchEntry),
        }
    }
    if lines.next().is_some() {
        return Err(ObjectOutputError::BatchLength);
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "1111111111111111111111111111111111111111";
    const SECOND: &str = "2222222222222222222222222222222222222222";
    const GITLINK: &str = "3333333333333333333333333333333333333333";

    #[test]
    fn tree_blobs_are_unique_and_exclude_gitlinks() {
        let tree = format!("blob {SECOND}\ncommit {GITLINK}\nblob {FIRST}\nblob {SECOND}\n");
        let ids = tree_blob_ids(&tree).unwrap();
        assert_eq!(oid_input(&ids), format!("{FIRST}\n{SECOND}\n").as_bytes());
    }

    #[test]
    fn tree_parser_rejects_unexpected_entries() {
        for line in ["blob --all", "blob abcdef", "tree", "unexpected type"] {
            assert!(tree_blob_ids(line).is_err(), "{line}");
        }
    }

    #[test]
    fn batch_parser_returns_only_missing_blobs() {
        let ids = tree_blob_ids(&format!("blob {FIRST}\nblob {SECOND}\n")).unwrap();
        let missing = missing_blob_ids(&ids, &format!("{FIRST} blob\n{SECOND} missing\n")).unwrap();
        assert_eq!(oid_input(&missing), format!("{SECOND}\n").as_bytes());
        let present = missing_blob_ids(&ids, &format!("{FIRST} blob\n{SECOND} blob\n")).unwrap();
        assert!(present.is_empty());
    }

    #[test]
    fn batch_parser_rejects_corrupt_or_incomplete_responses() {
        let ids = tree_blob_ids(&format!("blob {FIRST}\n")).unwrap();
        for output in [
            String::new(),
            format!("{FIRST} tree\n"),
            format!("{FIRST} blob\n{SECOND} blob\n"),
            format!("{SECOND} missing\n"),
        ] {
            assert!(missing_blob_ids(&ids, &output).is_err(), "{output}");
        }
    }

    #[test]
    fn empty_tree_has_no_blobs() {
        assert!(tree_blob_ids("").unwrap().is_empty());
    }
}

#[cfg(test)]
mod hydration_tests;

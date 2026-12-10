//! Materialize the blobs of one commit in a worker's local mirror.
//!
//! All object discovery is local: only the explicit, batched request for
//! missing blobs may contact a remote.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Context;
use yg_control::{JobStage, StageRecorder, StageTimer};

use crate::forge::GitAuth;
use crate::git::run_git_with_input;

/// Distinguish a failure to inspect the local mirror from a failure of the
/// explicit network request; the caller must not condemn a mirror merely
/// because its remote is temporarily unreachable.
#[derive(Debug, thiserror::Error)]
pub enum BlobHydrationError {
    #[error("inspecting the mirror's tree: {0:#}")]
    Inspect(#[source] anyhow::Error),
    #[error("fetching the tree's missing blobs: {0:#}")]
    Fetch(#[source] anyhow::Error),
}

/// Fetch all missing blobs of the requested commit in one network call.
/// The mirror must be locked by the caller. Older/full mirrors follow the
/// same path, but normally have no missing blobs and do no network work.
pub async fn hydrate_tree_blobs(
    mirror: &Path,
    commit: &str,
    auth: Option<&GitAuth>,
    recorder: &dyn StageRecorder,
) -> Result<(), BlobHydrationError> {
    let missing = inspect_missing_blobs(mirror, commit)
        .await
        .map_err(BlobHydrationError::Inspect)?;
    if missing.is_empty() {
        return Ok(());
    }
    let input = oid_input(&missing);
    let _stage = StageTimer::new(recorder, JobStage::Fetch);
    // Git's own lazy fetching uses the same negotiation algorithm, which
    // avoids expensive commit-graph negotiation when requesting blob ids
    // directly. Our clones have one promisor remote, origin.
    run_git_with_input(
        Some(mirror),
        &[
            "-c",
            "fetch.negotiationAlgorithm=noop",
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--stdin",
            "origin",
        ],
        auth,
        Some(&input),
        true,
    )
    .await
    .map_err(BlobHydrationError::Fetch)?;
    Ok(())
}

async fn inspect_missing_blobs(mirror: &Path, commit: &str) -> anyhow::Result<Vec<ObjectId>> {
    let commit = ObjectId::try_from(commit).context("invalid tree revision")?;
    // Print only object types and ids, so filenames (including whitespace
    // and non-UTF-8 names) never enter the parser. Gitlinks are commits, not
    // blobs; walking the tree does not require their objects to exist.
    let tree = run_git_with_input(
        Some(mirror),
        &[
            "ls-tree",
            "-r",
            "--format=%(objecttype) %(objectname)",
            &commit.0,
        ],
        None,
        None,
        true,
    )
    .await?;
    let ids = tree_blob_ids(&tree)?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let input = oid_input(&ids);
    let checked = run_git_with_input(
        Some(mirror),
        &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
        None,
        Some(&input),
        true,
    )
    .await?;
    Ok(missing_blob_ids(&ids, &checked)?)
}

/// Git's full object ids (SHA-1 or SHA-256); only validated ids may be
/// written to git's stdin as refspecs, or passed as revisions.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone)]
struct ObjectId(Box<str>);

impl TryFrom<&str> for ObjectId {
    type Error = ObjectOutputError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        if matches!(value.len(), 40 | 64)
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            Ok(Self(value.into()))
        } else {
            Err(ObjectOutputError::InvalidId)
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ObjectOutputError {
    #[error("git returned an invalid object id")]
    InvalidId,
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
        input.extend_from_slice(id.0.as_bytes());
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
            .strip_prefix(id.0.as_ref())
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

    #[derive(Default)]
    struct ObservedStages(std::sync::Mutex<Vec<JobStage>>);

    impl StageRecorder for ObservedStages {
        fn observe_stage(&self, stage: JobStage, _: std::time::Duration) {
            self.0.lock().unwrap().push(stage);
        }
    }

    #[tokio::test]
    async fn hydrate_fetches_one_batch_then_works_offline() {
        let source = tempfile::tempdir().unwrap();
        let source_path = source.path().to_str().unwrap();
        run_git_with_input(
            None,
            &["init", "--bare", "--quiet", "-b", "main", source_path],
            None,
            None,
            true,
        )
        .await
        .unwrap();
        for key in ["uploadpack.allowFilter", "uploadpack.allowAnySHA1InWant"] {
            run_git_with_input(
                Some(source.path()),
                &["config", key, "true"],
                None,
                None,
                true,
            )
            .await
            .unwrap();
        }
        let mut tree = String::new();
        for (path, content) in [("a", b"first".as_slice()), ("b", b"second".as_slice())] {
            let oid = run_git_with_input(
                Some(source.path()),
                &["hash-object", "-w", "--stdin"],
                None,
                Some(content),
                true,
            )
            .await
            .unwrap();
            use std::fmt::Write;
            writeln!(tree, "100644 blob {}\t{path}", oid.trim()).unwrap();
        }
        let tree = run_git_with_input(
            Some(source.path()),
            &["mktree"],
            None,
            Some(tree.as_bytes()),
            true,
        )
        .await
        .unwrap();
        let commit = run_git_with_input(
            Some(source.path()),
            &[
                "-c",
                "user.name=Test User",
                "-c",
                "user.email=test@example.test",
                "commit-tree",
                tree.trim(),
                "-m",
                "test",
            ],
            None,
            None,
            true,
        )
        .await
        .unwrap();
        let commit = commit.trim();
        run_git_with_input(
            Some(source.path()),
            &["update-ref", "refs/heads/main", commit],
            None,
            None,
            true,
        )
        .await
        .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let mirror = cache.path().join("mirror.git");
        run_git_with_input(
            None,
            &[
                "clone",
                "--bare",
                "--filter=blob:none",
                &format!("file://{source_path}"),
                mirror.to_str().unwrap(),
            ],
            None,
            None,
            true,
        )
        .await
        .unwrap();

        assert_eq!(
            inspect_missing_blobs(&mirror, commit).await.unwrap().len(),
            2
        );
        let recorder = ObservedStages::default();
        hydrate_tree_blobs(&mirror, commit, None, &recorder)
            .await
            .unwrap();
        assert!(
            inspect_missing_blobs(&mirror, commit)
                .await
                .unwrap()
                .is_empty()
        );

        // Tear down the remote: a cache hit must not make a network call.
        source.close().unwrap();
        hydrate_tree_blobs(&mirror, commit, None, &recorder)
            .await
            .unwrap();
        assert_eq!(*recorder.0.lock().unwrap(), [JobStage::Fetch]);
    }
}

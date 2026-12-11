//! Materialize one commit's tree from a bare mirror into a scratch dir.

use std::path::Path;
use std::time::Duration;

use yg_oid::ObjectId;

/// Why a checkout could not be materialized.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TreeExtractionError {
    #[error("running {program} (is it installed on this worker?): {source}")]
    Launch {
        program: &'static str,
        source: std::io::Error,
    },
    #[error("waiting for git archive and tar: {0}")]
    Wait(#[source] std::io::Error),
    #[error(
        "checkout extraction for {commit} still running after {} minutes; \
         git archive and tar killed (hung mirror filesystem?)",
        TREE_EXTRACTION_TIMEOUT.as_secs() / 60
    )]
    TimedOut { commit: ObjectId },
    /// `git archive` rejected the tree while tar was content.
    #[error("archiving {commit}: git archive failed: {}", .archive.diagnostic)]
    Archive {
        commit: ObjectId,
        archive: ArchiveFailure,
    },
    /// tar failed. When git failed too, how it ended is kept: a corrupt
    /// object truncates the archive, and tar then fails as well.
    #[error("unpacking the checkout failed: {tar}{}", git_said(.archive.as_ref()))]
    Unpack {
        tar: String,
        archive: Option<ArchiveFailure>,
    },
}

/// How an unsuccessful `git archive` ended.
#[derive(Debug)]
pub(crate) struct ArchiveFailure {
    /// `None` when a signal ended git — as the closed pipe of a tar that
    /// died first does.
    exit_code: Option<i32>,
    diagnostic: String,
}

impl TreeExtractionError {
    /// Whether `git archive` itself rejected the tree: it ran to an exit
    /// code of its own. A failure that belongs to tar leaves git killed
    /// by the closed pipe, or successful.
    pub(crate) fn git_rejected_local_read(&self) -> bool {
        match self {
            Self::Archive { archive, .. }
            | Self::Unpack {
                archive: Some(archive),
                ..
            } => archive.exit_code.is_some(),
            Self::Unpack { archive: None, .. }
            | Self::Launch { .. }
            | Self::Wait(_)
            | Self::TimedOut { .. } => false,
        }
    }
}

fn git_said(archive: Option<&ArchiveFailure>) -> String {
    archive
        .filter(|archive| !archive.diagnostic.is_empty())
        .map_or_else(String::new, |archive| {
            format!(" (git archive: {})", archive.diagnostic)
        })
}

/// Maximum time for materializing a checkout. Both `git archive` and `tar`
/// run under this one deadline so neither can retain the mirror lock forever.
const TREE_EXTRACTION_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Materialize `commit`'s tree from a bare mirror into `dest`, without
/// touching the mirror: `git archive` piped through `tar`.
pub(crate) async fn extract_tree(
    mirror: &Path,
    commit: &ObjectId,
    dest: &Path,
) -> Result<(), TreeExtractionError> {
    tokio::time::timeout(
        TREE_EXTRACTION_TIMEOUT,
        extract_tree_pipeline(mirror, commit, dest),
    )
    .await
    .map_err(|_| TreeExtractionError::TimedOut {
        commit: commit.clone(),
    })?
}

async fn extract_tree_pipeline(
    mirror: &Path,
    commit: &ObjectId,
    dest: &Path,
) -> Result<(), TreeExtractionError> {
    use std::process::Stdio;
    let mut archive_cmd = yg_sync::local_git_command(mirror);
    archive_cmd
        // The ^{tree} suffix matters: archiving a commit embeds a pax
        // global header carrying the commit id, which some tar
        // implementations (busybox) extract as a phantom file — the same
        // revision would then index differently across worker images.
        .args(["archive", &format!("{commit}^{{tree}}")])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut archive = archive_cmd
        .spawn()
        .map_err(|source| TreeExtractionError::Launch {
            program: "git archive",
            source,
        })?;
    let mut archive_stdout = archive.stdout.take().expect("stdout was piped above");
    let mut unpack_cmd = tokio::process::Command::new("tar");
    unpack_cmd
        // -f - pins the archive to stdin: without it, an inherited TAPE
        // env var (or an odd compiled-in default) makes tar ignore the
        // pipe entirely.
        .args(["-x", "-f", "-"])
        .arg("-C")
        .arg(dest)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut unpack = match unpack_cmd.spawn() {
        Ok(unpack) => unpack,
        Err(source) => {
            let _ = archive.kill().await;
            let _ = archive.wait().await;
            return Err(TreeExtractionError::Launch {
                program: "tar",
                source,
            });
        }
    };
    let mut unpack_stdin = unpack.stdin.take().expect("stdin was piped above");
    // Drain both stderr pipes and copy the archive concurrently. The outer
    // timeout owns this whole future, including both launches; cancellation
    // drops the kill-on-drop children.
    let (archive, unpack, _) = tokio::try_join!(
        archive.wait_with_output(),
        unpack.wait_with_output(),
        async move {
            // A tar failure closes the pipe and surfaces through tar's
            // status/stderr below; do not replace that useful error with
            // the copy's generic broken-pipe error.
            let _ = tokio::io::copy(&mut archive_stdout, &mut unpack_stdin).await;
            drop(unpack_stdin);
            Ok::<(), std::io::Error>(())
        }
    )
    .map_err(TreeExtractionError::Wait)?;
    let archive_failure = (!archive.status.success()).then(|| ArchiveFailure {
        exit_code: archive.status.code(),
        diagnostic: String::from_utf8_lossy(&archive.stderr).trim().to_owned(),
    });
    // tar's verdict first: when tar dies (disk full, unwritable dest),
    // git takes an EPIPE and "fails" with nothing on stderr — blaming
    // git would hide the actual cause.
    if !unpack.status.success() {
        return Err(TreeExtractionError::Unpack {
            tar: String::from_utf8_lossy(&unpack.stderr).trim().to_owned(),
            archive: archive_failure,
        });
    }
    match archive_failure {
        Some(archive) => Err(TreeExtractionError::Archive {
            commit: commit.clone(),
            archive,
        }),
        None => Ok(()),
    }
}

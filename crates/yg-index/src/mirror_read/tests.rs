use std::path::{Path, PathBuf};
use std::time::Duration;

use yg_oid::ObjectId;
use yg_sync::{BlobHydrationError, CloneUrl, MirrorSource};

use super::checked_local_read;
use crate::checkout::{TreeExtractionError, extract_tree};

fn fixture_git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Fixture"])
        .args(["-c", "user.email=fixture@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A served repository holding one committed file.
struct Remote {
    dir: tempfile::TempDir,
    url: CloneUrl,
    commit: ObjectId,
}

impl Remote {
    fn with_file(contents: &[u8]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fixture_git(path, &["init", "--quiet", "-b", "main"]);
        fixture_git(path, &["config", "uploadpack.allowFilter", "true"]);
        fixture_git(path, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        std::fs::write(path.join("file.txt"), contents).unwrap();
        fixture_git(path, &["add", "file.txt"]);
        fixture_git(path, &["commit", "--quiet", "-m", "initial"]);
        let commit = ObjectId::try_from(fixture_git(path, &["rev-parse", "HEAD"])).unwrap();
        let url = CloneUrl::join(
            &format!("file://{}", path.parent().unwrap().display()),
            path.file_name().unwrap().to_str().unwrap(),
        );
        Self { dir, url, commit }
    }

    fn source(&self) -> MirrorSource<'_> {
        MirrorSource {
            clone_url: &self.url,
            auth: None,
            depth: None,
        }
    }

    /// A bare clone at `mirror` over the transport; `extra` selects its kind.
    fn clone_to(&self, mirror: &Path, extra: &[&str]) {
        let mut args = vec!["clone", "--quiet", "--bare"];
        args.extend(extra);
        args.extend([self.url.as_str(), mirror.to_str().unwrap()]);
        fixture_git(self.dir.path(), &args);
    }

    /// An old-style, full clone by path: its objects stay loose files a
    /// test can damage one at a time.
    fn clone_loose_to(&self, mirror: &Path) {
        let origin = self.dir.path().to_str().unwrap();
        let args = ["clone", "--quiet", "--bare", "--no-hardlinks", origin];
        fixture_git(
            self.dir.path(),
            &[&args[..], &[mirror.to_str().unwrap()]].concat(),
        );
    }
}

fn loose_object(mirror: &Path, id: &str) -> PathBuf {
    mirror.join("objects").join(&id[..2]).join(&id[2..])
}

#[tokio::test]
async fn corrupt_blob_with_live_commit_marks_mirror_and_next_sync_rebuilds() {
    let remote = Remote::with_file(b"contents\n");
    let commit = &remote.commit;
    let blob = fixture_git(remote.dir.path(), &["rev-parse", "HEAD:file.txt"]);
    let cache = tempfile::tempdir().unwrap();
    let _guard = yg_sync::lock_mirror(cache.path(), 301, Duration::from_secs(5))
        .await
        .unwrap();
    let mirror = yg_sync::mirror_path(cache.path(), 301);
    // Damage the blob without changing the commit or tree objects.
    remote.clone_loose_to(&mirror);
    let corrupt = loose_object(&mirror, &blob);
    assert!(corrupt.is_file());
    std::fs::write(&corrupt, "not a git object").unwrap();

    let checkout = tempfile::tempdir().unwrap();
    let error = checked_local_read(&mirror, extract_tree(&mirror, commit, checkout.path()))
        .await
        .unwrap_err();
    assert!(error.git_rejected_local_read(), "{error}");
    assert!(yg_sync::mirror_needs_rebuild(&mirror));

    let source = remote.source();
    let recorder = yg_control::NoopStageRecorder;
    let rebuilt = yg_sync::GitFetcher::new(cache.path())
        .sync(301, &source, &recorder)
        .await
        .unwrap();
    assert_eq!(rebuilt.kind, yg_sync::SyncKind::Cloned);
    assert!(!yg_sync::mirror_needs_rebuild(&mirror));
    let hydration = yg_sync::hydrate_tree_blobs(&mirror, commit, &source, &recorder);
    checked_local_read(&mirror, hydration).await.unwrap();
    extract_tree(&mirror, commit, checkout.path())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(checkout.path().join("file.txt")).unwrap(),
        "contents\n"
    );
}

#[tokio::test]
async fn a_tar_side_failure_never_condemns_the_mirror() {
    // Larger than a pipe buffer and incompressible, so git archive is
    // still writing when tar gives up.
    let mut state = 1_u32;
    let noise: Vec<u8> = std::iter::repeat_with(|| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state.to_le_bytes()[3]
    })
    .take(1 << 20)
    .collect();
    let remote = Remote::with_file(&noise);
    let cache = tempfile::tempdir().unwrap();
    let mirror = cache.path().join("mirror.git");
    remote.clone_to(&mirror, &[]);

    let missing_dest = cache.path().join("no-such-checkout-dir");
    let extraction = extract_tree(&mirror, &remote.commit, &missing_dest);
    let error = checked_local_read(&mirror, extraction).await.unwrap_err();
    // git failed too, but only by the pipe tar closed on it.
    assert!(
        matches!(
            error,
            TreeExtractionError::Unpack {
                archive: Some(_),
                ..
            }
        ),
        "{error}"
    );
    assert!(!error.git_rejected_local_read(), "{error}");
    assert!(!yg_sync::mirror_needs_rebuild(&mirror));
}

#[tokio::test]
async fn a_failed_blob_fetch_never_condemns_the_mirror() {
    let remote = Remote::with_file(b"contents\n");
    let cache = tempfile::tempdir().unwrap();
    let mirror = cache.path().join("mirror.git");
    remote.clone_to(&mirror, &["--filter=blob:none"]);
    // The remote disappears: the blobs cannot be fetched, which is no
    // evidence against the mirror.
    std::fs::remove_dir_all(remote.dir.path().join(".git")).unwrap();

    let source = remote.source();
    let recorder = yg_control::NoopStageRecorder;
    let hydration = yg_sync::hydrate_tree_blobs(&mirror, &remote.commit, &source, &recorder);
    let error = checked_local_read(&mirror, hydration).await.unwrap_err();
    assert!(matches!(error, BlobHydrationError::Fetch(_)), "{error}");
    assert!(!yg_sync::mirror_needs_rebuild(&mirror));
}

#[tokio::test]
async fn a_rejected_history_walk_marks_the_mirror_and_other_failures_do_not() {
    let remote = Remote::with_file(b"contents\n");
    let cache = tempfile::tempdir().unwrap();
    let mirror = cache.path().join("mirror.git");
    remote.clone_loose_to(&mirror);

    let unrelated: anyhow::Result<()> = checked_local_read(&mirror, async {
        anyhow::bail!("history graph task panicked")
    })
    .await;
    assert!(unrelated.is_err());
    assert!(!yg_sync::mirror_needs_rebuild(&mirror));

    // git log needs the commit's tree to name the paths it touched.
    let tree = fixture_git(&mirror, &["rev-parse", "HEAD^{tree}"]);
    std::fs::write(loose_object(&mirror, &tree), "not a git object").unwrap();
    let walk = crate::history::walk_history(&mirror, &remote.commit, None);
    let error = checked_local_read(&mirror, walk).await.unwrap_err();
    assert!(format!("{error:#}").contains("git log failed"), "{error:#}");
    assert!(yg_sync::mirror_needs_rebuild(&mirror));
}

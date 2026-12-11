use std::path::Path;

use super::process::git_command;
use super::*;

#[derive(Default)]
struct ObservedStages(std::sync::Mutex<Vec<JobStage>>);

impl StageRecorder for ObservedStages {
    fn observe_stage(&self, stage: JobStage, _: Duration) {
        self.0.lock().unwrap().push(stage);
    }
}

fn fixture_git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Test User"])
        .args(["-c", "user.email=test@example.test"])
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

/// A remote with one empty commit on `main`; returns its head.
fn remote_with_one_commit(remote: &Path) -> String {
    fixture_git(remote, &["init", "--quiet", "-b", "main"]);
    fixture_git(
        remote,
        &[
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "--message=initial",
        ],
    );
    fixture_git(remote, &["rev-parse", "HEAD"])
}

fn source(clone_url: &str) -> MirrorSource<'_> {
    MirrorSource {
        clone_url,
        auth: None,
        depth: None,
    }
}

#[tokio::test]
async fn sync_records_clone_and_fetch_stages_including_failures() {
    let remote = tempfile::tempdir().unwrap();
    let remote_path = remote.path().to_str().unwrap();
    let expected_head = remote_with_one_commit(remote.path());
    let cache = tempfile::tempdir().unwrap();
    let fetcher = GitFetcher::new(cache.path());
    let recorder = ObservedStages::default();
    let _guard = lock_mirror(cache.path(), 1, Duration::from_secs(1))
        .await
        .unwrap();
    for kind in [SyncKind::Cloned, SyncKind::Fetched] {
        let result = fetcher
            .sync(1, &source(remote_path), &recorder)
            .await
            .unwrap();
        assert_eq!(result.head.as_str(), expected_head);
        assert_eq!(result.kind, kind);
    }
    let mirror = mirror_path(cache.path(), 1);
    // A malformed config leaves the bare skeleton intact, but makes
    // fetch fail and the integrity check with it. A reachable remote
    // permits exactly one re-clone.
    std::fs::write(mirror.join("config"), b"[broken\n").unwrap();
    let healed = fetcher
        .sync(1, &source(remote_path), &recorder)
        .await
        .unwrap();
    assert_eq!(healed.kind, SyncKind::Cloned);
    assert_eq!(healed.head.as_str(), expected_head);

    // The persistent marker must survive an unreachable remote, then
    // trigger a clone rather than another fetch when the remote returns.
    mark_mirror_for_rebuild(&mirror).unwrap();
    let missing = cache
        .path()
        .join("nonexistent")
        .to_string_lossy()
        .into_owned();
    assert!(fetcher.sync(1, &source(&missing), &recorder).await.is_err());
    assert!(mirror_needs_rebuild(&mirror));
    assert_eq!(
        fetcher
            .sync(1, &source(remote_path), &recorder)
            .await
            .unwrap()
            .kind,
        SyncKind::Cloned
    );
    assert!(!mirror_needs_rebuild(&mirror));
    remote.close().unwrap();
    let error = fetcher
        .sync(1, &source(&missing), &recorder)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("git fetch failed:"),
        "{error:#}"
    );
    assert!(mirror.join("HEAD").exists());
    let _other_guard = lock_mirror(cache.path(), 2, Duration::from_secs(1))
        .await
        .unwrap();
    assert!(fetcher.sync(2, &source(&missing), &recorder).await.is_err());
    assert_eq!(
        *recorder.0.lock().unwrap(),
        [
            JobStage::Clone,
            JobStage::Fetch,
            JobStage::Fetch,
            JobStage::Clone,
            JobStage::Clone,
            JobStage::Fetch,
            JobStage::Clone
        ],
    );
}

#[tokio::test]
async fn a_failed_fetch_keeps_a_healthy_mirror_and_reports_its_own_error() {
    let remote = tempfile::tempdir().unwrap();
    let remote_path = remote.path().to_str().unwrap();
    remote_with_one_commit(remote.path());
    let cache = tempfile::tempdir().unwrap();
    let fetcher = GitFetcher::new(cache.path());
    let recorder = ObservedStages::default();
    let _guard = lock_mirror(cache.path(), 1, Duration::from_secs(1))
        .await
        .unwrap();
    fetcher
        .sync(1, &source(remote_path), &recorder)
        .await
        .unwrap();
    let mirror = mirror_path(cache.path(), 1);
    // A re-clone replaces the whole directory; this file tells the two apart.
    let sentinel = mirror.join("survives-unless-recloned");
    std::fs::write(&sentinel, []).unwrap();

    // The remote stays reachable, but its HEAD now names a branch that
    // does not exist and the branch the mirror's HEAD names is gone.
    fixture_git(remote.path(), &["symbolic-ref", "HEAD", "refs/heads/gone"]);
    fixture_git(remote.path(), &["branch", "-m", "main", "other"]);

    for _retry in 0..2 {
        let error = fetcher
            .sync(1, &source(remote_path), &recorder)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("HEAD may be unborn or dangling"),
            "{error:#}"
        );
        assert!(sentinel.exists(), "a healthy mirror must not be re-cloned");
        assert!(!mirror_needs_rebuild(&mirror));
    }
    assert_eq!(
        *recorder.0.lock().unwrap(),
        [JobStage::Clone, JobStage::Fetch, JobStage::Fetch],
    );
}

#[cfg(unix)]
#[tokio::test]
async fn localized_git_stderr_still_exposes_an_english_rate_limit() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("git");
    std::fs::write(
        &fixture,
        include_str!("../../testdata/localized-git-stderr.sh"),
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&fixture).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&fixture, permissions).unwrap();

    // The child's PATH decides which `git` runs: the fixture stands in.
    let output = git_command()
        .env("PATH", dir.path())
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("The requested URL returned error: 429"));
    assert!(
        crate::forge::builtin()
            .for_kind("git")
            .is_rate_limit(&stderr),
        "C-locale git stderr must remain recognizable as a rate limit: {stderr:?}"
    );
}

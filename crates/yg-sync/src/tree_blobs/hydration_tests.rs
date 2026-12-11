use std::path::PathBuf;

use super::*;
use crate::CloneUrl;
use crate::test_git::fixture_git as git;

#[derive(Default)]
struct ObservedStages(std::sync::Mutex<Vec<JobStage>>);

impl StageRecorder for ObservedStages {
    fn observe_stage(&self, stage: JobStage, _: std::time::Duration) {
        self.0.lock().unwrap().push(stage);
    }
}

/// A served repository and a blobless mirror of it.
struct Fixture {
    root: tempfile::TempDir,
    url: CloneUrl,
}

impl Fixture {
    /// The server filters packs; `any_object` says whether it also serves
    /// requests for individual objects it did not advertise.
    fn serving(any_object: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "--quiet", "-b", "main"]);
        git(&source, &["config", "uploadpack.allowFilter", "true"]);
        let any_object = if any_object { "true" } else { "false" };
        git(
            &source,
            &["config", "uploadpack.allowAnySHA1InWant", any_object],
        );
        let url = CloneUrl::join(&format!("file://{}", root.path().display()), "source");
        Self { root, url }
    }

    fn source_dir(&self) -> PathBuf {
        self.root.path().join("source")
    }

    fn mirror(&self) -> PathBuf {
        self.root.path().join("mirror.git")
    }

    fn commit(&self, path: &str, contents: &str) -> ObjectId {
        std::fs::write(self.source_dir().join(path), contents).unwrap();
        git(&self.source_dir(), &["add", "."]);
        git(&self.source_dir(), &["commit", "--quiet", "-m", path]);
        ObjectId::try_from(git(&self.source_dir(), &["rev-parse", "HEAD"])).unwrap()
    }

    fn clone_blobless(&self) {
        let mirror = self.mirror();
        git(
            self.root.path(),
            &[
                "clone",
                "--quiet",
                "--bare",
                "--filter=blob:none",
                self.url.as_str(),
                mirror.to_str().unwrap(),
            ],
        );
    }

    /// Speak the protocol whose servers enforce the advertised-object rule.
    fn use_original_protocol(&self) {
        git(&self.mirror(), &["config", "protocol.version", "0"]);
    }

    fn source(&self) -> MirrorSource<'_> {
        MirrorSource {
            clone_url: &self.url,
            auth: None,
            depth: None,
        }
    }

    fn filter(&self) -> Option<String> {
        std::process::Command::new("git")
            .arg("--git-dir")
            .arg(self.mirror())
            .args(["config", "--get", "remote.origin.partialclonefilter"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    async fn missing(&self, commit: &ObjectId) -> usize {
        inspect_missing_blobs(&self.mirror(), commit)
            .await
            .unwrap()
            .len()
    }
}

#[tokio::test]
async fn hydrate_fetches_one_batch_then_works_offline() {
    let fixture = Fixture::serving(true);
    fixture.commit("a", "first");
    let commit = fixture.commit("b", "second");
    fixture.clone_blobless();
    let mirror = fixture.mirror();
    assert_eq!(fixture.missing(&commit).await, 2);

    let recorder = ObservedStages::default();
    hydrate_tree_blobs(&mirror, &commit, &fixture.source(), &recorder)
        .await
        .unwrap();
    assert_eq!(fixture.missing(&commit).await, 0);
    assert_eq!(
        fixture.filter().as_deref(),
        Some("blob:none"),
        "a served batch leaves the mirror blobless"
    );

    // Tear down the remote: a cache hit must not make a network call.
    std::fs::remove_dir_all(fixture.source_dir()).unwrap();
    hydrate_tree_blobs(&mirror, &commit, &fixture.source(), &recorder)
        .await
        .unwrap();
    assert_eq!(*recorder.0.lock().unwrap(), [JobStage::Fetch]);
}

#[tokio::test]
async fn a_refused_blob_request_makes_the_mirror_a_full_one() {
    let fixture = Fixture::serving(false);
    let old = fixture.commit("a", "first");
    fixture.commit("a", "rewritten in place");
    let commit = fixture.commit("b", "second");
    fixture.clone_blobless();
    fixture.use_original_protocol();
    let mirror = fixture.mirror();
    assert_eq!(fixture.missing(&commit).await, 2);
    let refused = fetch_blobs(
        &mirror,
        &inspect_missing_blobs(&mirror, &commit).await.unwrap(),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("unadvertised object"),
        "the fixture must refuse the batched request: {refused:#}"
    );

    let recorder = ObservedStages::default();
    hydrate_tree_blobs(&mirror, &commit, &fixture.source(), &recorder)
        .await
        .unwrap();
    assert_eq!(fixture.missing(&commit).await, 0);
    assert_eq!(fixture.missing(&old).await, 0, "history's blobs came too");
    assert_eq!(fixture.filter(), None, "later fetches must stay full");
    assert_eq!(*recorder.0.lock().unwrap(), [JobStage::Fetch]);

    // A later commit's blobs arrive with the ordinary branch fetch.
    let next = fixture.commit("c", "third");
    git(
        &mirror,
        &["fetch", "--quiet", "origin", "+refs/heads/*:refs/heads/*"],
    );
    assert_eq!(fixture.missing(&next).await, 0);
}

#[tokio::test]
async fn a_commit_no_branch_reaches_is_reported_as_unfetchable() {
    let fixture = Fixture::serving(false);
    fixture.commit("a", "first");
    let rewritten_away = fixture.commit("b", "second");
    fixture.clone_blobless();
    fixture.use_original_protocol();
    let source = fixture.source_dir();
    git(&source, &["reset", "--quiet", "--hard", "HEAD~1"]);
    fixture.commit("c", "replacement");

    let error = hydrate_tree_blobs(
        &fixture.mirror(),
        &rewritten_away,
        &fixture.source(),
        &ObservedStages::default(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            &error,
            BlobHydrationError::CommitUnfetchable { commit, missing: 1 }
                if commit == &rewritten_away
        ),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains("no longer fetchable from the remote"),
        "{error}"
    );
}

#[tokio::test]
async fn a_transient_fetch_failure_is_returned_without_refetching() {
    let fixture = Fixture::serving(true);
    let commit = fixture.commit("a", "first");
    fixture.clone_blobless();
    std::fs::remove_dir_all(fixture.source_dir()).unwrap();

    let recorder = ObservedStages::default();
    let error = hydrate_tree_blobs(&fixture.mirror(), &commit, &fixture.source(), &recorder)
        .await
        .unwrap_err();
    assert!(matches!(error, BlobHydrationError::Fetch(_)), "{error}");
    assert!(!error.git_rejected_local_read());
    // An unfiltered refetch would have failed under its own context.
    let message = error.to_string();
    assert!(message.contains("git fetch failed:"), "{message}");
    assert!(!message.contains("refetching"), "{message}");
    assert_eq!(fixture.filter().as_deref(), Some("blob:none"));
    assert_eq!(*recorder.0.lock().unwrap(), [JobStage::Fetch]);
}

#[tokio::test]
async fn a_mirror_git_cannot_read_is_a_rejected_local_read() {
    let fixture = Fixture::serving(true);
    let commit = fixture.commit("a", "first");
    fixture.clone_blobless();
    // The commit and its tree are gone: git exits with its own error.
    let packs = fixture.mirror().join("objects/pack");
    std::fs::remove_dir_all(&packs).unwrap();
    std::fs::create_dir(&packs).unwrap();

    let error = hydrate_tree_blobs(
        &fixture.mirror(),
        &commit,
        &fixture.source(),
        &ObservedStages::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, BlobHydrationError::Inspect(_)), "{error}");
    assert!(error.git_rejected_local_read(), "{error}");
}

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use object_store::ObjectStore;
use yg_control::{ControlPlane, JobStage, StageRecorder, time_stage};
use yg_sync::forge::GitAuth;
use yg_sync::{BlobHydrationError, GitExitError};

use crate::Metrics;
use crate::extraction_cache::DirectoryCache;
use crate::history::merge_history;
use crate::history_build::build_history;
use crate::pass::{PassProgress, PassRecording, timed_syntactic_pass_cached};
use crate::shard_lifecycle::{
    Publication, PublicationSettlement, publish_revision, settle_publication,
};
use yg_shard::CommitSha;

/// How long a worker may hold an index job before a crashed run becomes
/// claimable again. Budgeted for the worst case the path actually does:
/// self-healing the mirror — a cold full-history clone, the whole of
/// FETCH_LEASE's budget — plus checkout extraction plus the parse
/// (minutes, RFC 0001 §4). An overrun loses no result — write_shard
/// publishes before the fence, so a re-claim answers from storage — but
/// it does buy a duplicate cold clone on another host.
const INDEX_LEASE: Duration = Duration::from_secs(30 * 60);

/// An indexing worker: drains the index queue, running the syntactic
/// pass over synced checkouts and publishing Shards.
pub struct IndexWorker {
    control: ControlPlane,
    store: Arc<dyn ObjectStore>,
    git_cache: PathBuf,
    metrics: Metrics,
}

impl IndexWorker {
    pub fn new(
        control: ControlPlane,
        store: Arc<dyn ObjectStore>,
        git_cache: impl Into<PathBuf>,
    ) -> Self {
        Self::with_metrics(control, store, git_cache, Metrics::unregistered())
    }

    pub fn with_metrics(
        control: ControlPlane,
        store: Arc<dyn ObjectStore>,
        git_cache: impl Into<PathBuf>,
        metrics: Metrics,
    ) -> Self {
        Self {
            control,
            store,
            git_cache: git_cache.into(),
            metrics,
        }
    }

    /// Queue a re-index for every repo whose current Shard predates this
    /// binary's index schema — a deploy bumped [`yg_shard::SCHEMA_VERSION`]
    /// and the read path now refuses the older artifacts. Run once at
    /// worker boot: re-indexing republishes at the current (deterministic)
    /// revision and swaps the pointer, so the fleet self-heals. Returns
    /// how many repos were queued.
    pub async fn requeue_outdated_shards(&self) -> anyhow::Result<u64> {
        let queued = self
            .control
            .requeue_outdated_shards(&yg_shard::syntactic_revision_suffix())
            .await?;
        if queued > 0 {
            tracing::info!(
                repos = queued,
                "queued re-index for Shards from an older schema"
            );
        }
        Ok(queued)
    }

    /// Reclaim object storage from superseded Shards (issue #9): for every
    /// Shard no repo points at that has been superseded longer than
    /// `grace`, claim its row, delete its object-storage segments, and
    /// reap the row. A Shard that became current again between the scan
    /// and claim is skipped; failed cleanup leaves a reclaiming row for
    /// the next sweep to resume. Returns how many Shards were collected.
    pub async fn gc_once(&self, grace: Duration) -> anyhow::Result<u64> {
        crate::gc::collect_superseded(&self.control, self.store.as_ref(), grace).await
    }

    /// Remove terminal job rows finished longer ago than `retention`
    /// (issue #49): nothing reads a job row after it settles — even
    /// `yg admin status` excludes terminal rows — so retention exists
    /// purely to stop the queue table growing forever. Runs beside
    /// [`Self::gc_once`] on the GC cadence. Returns how many rows were
    /// removed.
    pub async fn retire_terminal_jobs(&self, retention: Duration) -> anyhow::Result<u64> {
        crate::gc::retire_terminal_jobs(&self.control, retention).await
    }

    /// Reclaim rowless Shard object prefixes left behind when a prior GC
    /// committed its row deletion but crashed before deleting the objects.
    /// This sweep has its own worker cadence and conservative object-age
    /// fence, independent of superseded-Shard GC.
    pub async fn reconcile_orphans_once(&self) -> anyhow::Result<u64> {
        Ok(
            crate::reconcile::reconcile_orphans(&self.control, self.store.as_ref())
                .await?
                .reclaimed,
        )
    }

    /// Claim and run one due index job. Returns whether there was work.
    /// A failed run is recorded (with backoff) rather than returned as an
    /// error — `Err` means the control plane itself is unreachable.
    pub async fn run_once(&self) -> anyhow::Result<bool> {
        self.run_once_with_optional_shutdown(None).await
    }

    /// Claim and run one due job while observing process shutdown. New
    /// claims stop immediately; an active index gets until the shared
    /// work cutoff to settle normally, then its lease is returned fresh
    /// to the queue before the work future is dropped.
    pub async fn run_once_with_shutdown(
        &self,
        shutdown: yg_sync::Shutdown,
    ) -> anyhow::Result<bool> {
        if shutdown.deadline().is_some() {
            return Ok(false);
        }
        self.run_once_with_optional_shutdown(Some(shutdown)).await
    }

    async fn run_once_with_optional_shutdown(
        &self,
        shutdown: Option<yg_sync::Shutdown>,
    ) -> anyhow::Result<bool> {
        let queue =
            yg_sync::ControlQueue::<yg_control::LeasedIndex>::new(&self.control, INDEX_LEASE);
        yg_sync::run_leased_job(&queue, shutdown, self).await
    }

    /// Run the syntactic pass over the job's commit and publish the
    /// resulting Shard.
    async fn index(
        &self,
        job: &yg_control::LeasedIndex,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<Publication<yg_control::ShardOperationGuard>> {
        let commit = commit_for_job(&job.commit)?;
        publish_revision(
            &self.control,
            self.store.as_ref(),
            job.repo_id,
            commit.as_str(),
            || self.prepare(job, &commit, recorder),
            recorder,
        )
        .await
    }

    async fn prepare(
        &self,
        job: &yg_control::LeasedIndex,
        commit: &CommitSha,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<yg_shard::PreparedShard> {
        let checkout = tempfile::tempdir().context("creating a scratch checkout dir")?;
        // Materialize the checkout and walk the git history while the
        // mirror is locked: both read mirror objects, so a concurrent
        // fetch reshaping the mirror — the availability check self-healing,
        // a `--prune` GC'ing objects — could yank the commit (or its
        // ancestors) out from under `git archive` or `git log`. The lock is
        // released before the parse: it reads only the private checkout,
        // and holding the repo's lock through minutes of parsing would
        // starve its fetches.
        let history = {
            let _serialize_same_mirror =
                yg_sync::lock_mirror(&self.git_cache, job.repo_id, INDEX_LEASE).await?;
            let clone_url = yg_sync::join_clone_url(job.base_url.as_str(), &job.slug);
            let forge = yg_sync::forge::builtin().for_kind(&job.forge_kind);
            let auth = yg_sync::forge_token(job.token_env.as_deref(), &clone_url)
                .map(|token| forge.git_auth(token));
            let mirror = self
                .ensure_mirror_has(job, commit, &clone_url, auth.as_ref(), recorder)
                .await?;
            if let Err(error) =
                yg_sync::hydrate_tree_blobs(&mirror, commit.as_str(), auth.as_ref(), recorder).await
            {
                record_hydration_failure(&mirror, &error).await;
                return Err(error.into());
            }
            // The async archive pipeline is timeout- and kill-guarded, and
            // remains under the mirror lock until both children settle.
            record_local_git_failure(
                &mirror,
                time_stage(
                    recorder,
                    JobStage::Archive,
                    extract_tree(&mirror, commit, checkout.path()),
                )
                .await,
            )
            .await?;
            // The history walk runs its own (timeout- and kill-guarded) git
            // log, still under the mirror lock so a concurrent prune can't
            // GC objects mid-walk.
            record_local_git_failure(
                &mirror,
                time_stage(
                    recorder,
                    JobStage::History,
                    build_history(
                        &self.control,
                        self.store.as_ref(),
                        &self.metrics,
                        job,
                        &mirror,
                        commit,
                    ),
                )
                .await,
            )
            .await?
        };
        let (mut graph, search_docs) = {
            let git_cache = self.git_cache.clone();
            let repo_id = job.repo_id;
            let progress = Arc::new(PassProgress::default());
            let recording = PassRecording::new(&progress, recorder);
            let task_progress = progress.clone();
            let (graph, docs, timings, extractions) = tokio::task::spawn_blocking(move || {
                let mut cache = DirectoryCache::for_repo(&git_cache, repo_id);
                // Keep the checkout alive even if the async waiter is
                // cancelled and the blocking pass finishes detached.
                timed_syntactic_pass_cached(checkout.path(), &task_progress, &mut cache)
            })
            .await
            .context("syntactic pass task panicked")??;
            recording.complete(timings);
            self.metrics.record_extractions(extractions);
            (graph, docs)
        };
        // Fold history in once the syntactic File nodes exist — they are
        // the ground truth for which TOUCHES edges may keep their target.
        merge_history(&mut graph, history.graph);
        time_stage(
            recorder,
            JobStage::SegmentBuild,
            yg_shard::prepare_shard(graph, search_docs),
        )
        .await
        .map(|prepared| prepared.with_history_facts(history.reusable_facts))
    }

    /// The local mirror, guaranteed to contain the job's commit. The
    /// cache is worker-local while the queue is not: a job can land on a
    /// host whose cache never saw the repo (or saw an older commit), so
    /// an indexing worker fetches the mirror itself when it must.
    async fn ensure_mirror_has(
        &self,
        job: &yg_control::LeasedIndex,
        commit: &CommitSha,
        clone_url: &str,
        auth: Option<&GitAuth>,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<PathBuf> {
        let mirror = yg_sync::mirror_path(&self.git_cache, job.repo_id);
        // A different worker may still hold a shallow mirror from an
        // earlier depth override even though this job wants full history.
        let needs_deepening = job.fetch_depth.is_none() && mirror.join("shallow").exists();
        if !yg_sync::mirror_needs_rebuild(&mirror)
            && !needs_deepening
            && commit_available(&mirror, commit).await
        {
            return Ok(mirror);
        }
        tracing::info!(slug = %job.slug, "local mirror lacks the commit, needs deepening or rebuilding; fetching");
        yg_sync::GitFetcher::new(&self.git_cache)
            .sync(job.repo_id, clone_url, auth, job.fetch_depth, recorder)
            .await
            .context("fetching the mirror for indexing")?;
        // A fetch brings the remote's *current* state, which is not
        // necessarily the job's commit: a shallow depth override prunes
        // older commits, and rewritten history drops them entirely. Say
        // so instead of letting git archive fail cryptically downstream.
        if !commit_available(&mirror, commit).await {
            anyhow::bail!(
                "commit {} is still missing after fetching {clone_url} — \
                 a shallow fetch depth that no longer reaches it, or \
                 rewritten history; re-adding the repo queues a fresh \
                 fetch whose newer commit supersedes this job",
                commit
            );
        }
        Ok(mirror)
    }
}

impl yg_sync::LeasedWork<yg_control::LeasedIndex> for IndexWorker {
    type Output = Publication<yg_control::ShardOperationGuard>;

    async fn run(
        &self,
        job: &yg_control::LeasedIndex,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<Self::Output> {
        self.index(job, recorder).await
    }

    async fn settle(
        &self,
        job: &yg_control::LeasedIndex,
        publication: Self::Output,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<yg_control::JobOutcome> {
        let slug = &job.slug;
        Ok(
            match settle_publication(&self.control, job, &job.commit, publication, recorder).await?
            {
                PublicationSettlement::Applied { shard } => {
                    tracing::info!(%slug, revision = %shard.revision, "indexed");
                    yg_control::JobOutcome::Success
                }
                PublicationSettlement::NotApplied => {
                    tracing::warn!(%slug, "index result was fenced or its lease lapsed; job will retry when needed");
                    yg_control::JobOutcome::Discarded
                }
                PublicationSettlement::Deferred => {
                    tracing::info!(%slug, "deferred index while its Shard revision is being reclaimed");
                    yg_control::JobOutcome::Discarded
                }
                PublicationSettlement::DeferralLostLease => {
                    tracing::warn!(%slug, "index reclamation deferral lost its lease");
                    yg_control::JobOutcome::Discarded
                }
            },
        )
    }
}

/// Parse the untyped control-plane payload before the worker performs storage,
/// filesystem, network, or subprocess work. Every git helper below requires
/// the resulting type, so an invalid queue value cannot reach `git`.
fn commit_for_job(commit: &str) -> anyhow::Result<CommitSha> {
    Ok(CommitSha::try_from(commit)?)
}

/// Whether `commit` is present in the (possibly absent) bare mirror.
/// `--git-dir`, not `-C`: discovery would climb out of a missing
/// mirror into whatever repository encloses the cache dir and answer
/// for the wrong repo.
async fn commit_available(mirror: &Path, commit: &CommitSha) -> bool {
    let mut cmd = yg_sync::local_git_command(mirror);
    cmd.args(["cat-file", "-e", &format!("{commit}^{{commit}}")]);
    commit_probe_succeeds_before(mirror, COMMIT_PROBE_TIMEOUT, cmd.status()).await
}

/// Maximum time for the cheap local commit-presence probe. A slow probe is a
/// sick mirror or filesystem, not evidence that the commit is available.
const COMMIT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

async fn commit_probe_succeeds_before(
    mirror: &Path,
    timeout: Duration,
    status: impl Future<Output = std::io::Result<std::process::ExitStatus>>,
) -> bool {
    match tokio::time::timeout(timeout, status).await {
        Ok(Ok(status)) => status.success(),
        Ok(Err(_)) => false,
        Err(_) => {
            tracing::warn!(
                mirror = %mirror.display(),
                timeout_seconds = timeout.as_secs(),
                "git commit availability probe timed out; treating commit as unavailable"
            );
            false
        }
    }
}

/// Mark a mirror that failed a local object read for the next job to
/// rebuild. Never discard it here or on transport errors: the sync path
/// first checks that the remote is reachable before replacing it.
async fn record_local_git_failure<T>(
    mirror: &Path,
    result: anyhow::Result<T>,
) -> anyhow::Result<T> {
    if let Err(error) = &result {
        if error.is::<ArchiveUnpackFailure>() {
            // A tar failure can close the pipe while git is still
            // running; even git's diagnostics may be unrelated to the
            // actual cause. Confirm corruption before marking.
            mark_if_fsck_fails(mirror).await;
        } else if error.is::<GitExitError>() {
            mark_suspect_mirror(mirror);
        }
    }
    result
}

fn mark_suspect_mirror(mirror: &Path) {
    if let Err(error) = yg_sync::mark_mirror_for_rebuild(mirror) {
        tracing::warn!(mirror = %mirror.display(), %error, "could not mark mirror for rebuilding");
    }
}

async fn record_hydration_failure(mirror: &Path, error: &BlobHydrationError) {
    match error {
        BlobHydrationError::Inspect(error) if error.is::<GitExitError>() => {
            mark_suspect_mirror(mirror);
        }
        // A failed inspection or blob fetch may mean corrupt local
        // objects, or simply a transient process/network/auth failure.
        // Check the local store without lazy fetching before blaming it.
        BlobHydrationError::Inspect(_) | BlobHydrationError::Fetch(_) => {
            mark_if_fsck_fails(mirror).await;
        }
    }
}

async fn mark_if_fsck_fails(mirror: &Path) {
    let mut cmd = yg_sync::local_git_command(mirror);
    cmd.args(["fsck", "--no-dangling", "--no-progress"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Ok(Ok(status)) = tokio::time::timeout(TREE_EXTRACTION_TIMEOUT, cmd.status()).await
        && status.code().is_some_and(|code| code != 0)
    {
        mark_suspect_mirror(mirror);
    }
}

/// Both halves of the archive pipeline failed, so git's exit status alone
/// is not evidence of a damaged mirror.
#[derive(Debug)]
struct ArchiveUnpackFailure(String);

impl std::fmt::Display for ArchiveUnpackFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Maximum time for materializing a checkout. Both `git archive` and `tar`
/// run under this one deadline so neither can retain the mirror lock forever.
const TREE_EXTRACTION_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Materialize `commit`'s tree from a bare mirror into `dest`, without
/// touching the mirror: `git archive` piped through `tar`.
async fn extract_tree(mirror: &Path, commit: &CommitSha, dest: &Path) -> anyhow::Result<()> {
    tokio::time::timeout(
        TREE_EXTRACTION_TIMEOUT,
        extract_tree_pipeline(mirror, commit, dest),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "checkout extraction for {commit} still running after {} minutes; \
             git archive and tar killed (hung mirror filesystem?)",
            TREE_EXTRACTION_TIMEOUT.as_secs() / 60
        )
    })?
}

async fn extract_tree_pipeline(
    mirror: &Path,
    commit: &CommitSha,
    dest: &Path,
) -> anyhow::Result<()> {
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
        .context("running git archive (is git installed on this worker?)")?;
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
        Err(error) => {
            let _ = archive.kill().await;
            let _ = archive.wait().await;
            return Err(error).context("running tar (is tar installed on this worker?)");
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
    .context("waiting for git archive and tar")?;
    let archive_stderr = String::from_utf8_lossy(&archive.stderr);
    // tar's verdict first: when tar dies (disk full, unwritable dest),
    // git takes an EPIPE and "fails" with nothing on stderr — blaming
    // git would hide the actual cause.
    if !unpack.status.success() {
        let tar_stderr = String::from_utf8_lossy(&unpack.stderr);
        let git_said = if archive.status.success() || archive_stderr.trim().is_empty() {
            String::new()
        } else {
            format!(" (git archive: {})", archive_stderr.trim())
        };
        let message = format!(
            "unpacking the checkout failed: {}{git_said}",
            tar_stderr.trim()
        );
        if !git_said.is_empty() {
            // A corrupt object can truncate the archive, causing tar to
            // fail as well. Preserve the local git failure as its cause.
            return Err(GitExitError::new(
                "archive",
                archive_stderr.trim().to_owned(),
            ))
            .context(ArchiveUnpackFailure(message));
        }
        anyhow::bail!("{message}");
    }
    if !archive.status.success() {
        return Err(GitExitError::new(
            "archive",
            archive_stderr.trim().to_owned(),
        ))
        .with_context(|| format!("archiving {commit}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn commit_probe_timeout_is_not_available() {
        let available = commit_probe_succeeds_before(
            Path::new("/stalled-mirror"),
            Duration::ZERO,
            std::future::pending::<std::io::Result<std::process::ExitStatus>>(),
        )
        .await;

        assert!(!available);
    }

    fn fixture_git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(dir)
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

    #[tokio::test]
    async fn corrupt_blob_with_live_commit_marks_mirror_and_next_sync_rebuilds() {
        let source = tempfile::tempdir().unwrap();
        let source_path = source.path();
        fixture_git(source_path, &["init", "--quiet", "-b", "main"]);
        fixture_git(source_path, &["config", "uploadpack.allowFilter", "true"]);
        fixture_git(
            source_path,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        std::fs::write(source_path.join("file.txt"), "contents\n").unwrap();
        fixture_git(source_path, &["add", "file.txt"]);
        fixture_git(
            source_path,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "--no-gpg-sign",
                "-m",
                "initial",
            ],
        );
        let sha = fixture_git(source_path, &["rev-parse", "HEAD"]);
        let commit = CommitSha::try_from(sha.as_str()).unwrap();
        let blob = fixture_git(source_path, &["rev-parse", "HEAD:file.txt"]);
        let cache = tempfile::tempdir().unwrap();
        let _guard = yg_sync::lock_mirror(cache.path(), 301, Duration::from_secs(5))
            .await
            .unwrap();
        let mirror = yg_sync::mirror_path(cache.path(), 301);
        // Use an old-style, full clone to put the blob in a loose file
        // we can damage without changing the commit or tree objects.
        fixture_git(
            cache.path(),
            &[
                "clone",
                "--bare",
                "--no-hardlinks",
                source_path.to_str().unwrap(),
                mirror.to_str().unwrap(),
            ],
        );
        record_hydration_failure(
            &mirror,
            &BlobHydrationError::Fetch(anyhow::anyhow!("network unavailable")),
        )
        .await;
        assert!(!yg_sync::mirror_needs_rebuild(&mirror));

        let corrupt = mirror.join("objects").join(&blob[..2]).join(&blob[2..]);
        assert!(corrupt.is_file());
        std::fs::write(&corrupt, "not a git object").unwrap();
        assert!(commit_available(&mirror, &commit).await);

        let checkout = tempfile::tempdir().unwrap();
        let result = extract_tree(&mirror, &commit, checkout.path()).await;
        let error = record_local_git_failure(&mirror, result).await.unwrap_err();
        assert!(error.is::<GitExitError>(), "{error:#}");
        assert!(yg_sync::mirror_needs_rebuild(&mirror));

        let url = format!("file://{}", source_path.display());
        let recorder = yg_control::NoopStageRecorder;
        let rebuilt = yg_sync::GitFetcher::new(cache.path())
            .sync(301, &url, None, None, &recorder)
            .await
            .unwrap();
        assert_eq!(rebuilt.kind, yg_sync::SyncKind::Cloned);
        assert!(!yg_sync::mirror_needs_rebuild(&mirror));
        yg_sync::hydrate_tree_blobs(&mirror, commit.as_str(), None, &recorder)
            .await
            .unwrap();
        extract_tree(&mirror, &commit, checkout.path())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(checkout.path().join("file.txt")).unwrap(),
            "contents\n"
        );

        // Inspection can also fail at the parser after git exits zero
        // (e.g. an object reports an unexpected type). Check the mirror
        // instead of trusting that either parser or fetch failures imply
        // corruption. Make a corrupt loose object alongside the pack.
        let parse_error = BlobHydrationError::Inspect(anyhow::anyhow!("unexpected object type"));
        record_hydration_failure(&mirror, &parse_error).await;
        assert!(!yg_sync::mirror_needs_rebuild(&mirror));
        std::fs::create_dir_all(corrupt.parent().unwrap()).unwrap();
        std::fs::write(&corrupt, "not a git object").unwrap();
        record_hydration_failure(&mirror, &parse_error).await;
        assert!(yg_sync::mirror_needs_rebuild(&mirror));
    }

    #[test]
    fn malformed_commit_is_rejected_at_worker_boundary_before_git_can_spawn() {
        let error = commit_for_job("--exec=x").expect_err("option-like commit must be rejected");

        assert_eq!(error.to_string(), "invalid commit sha \"--exec=x\"");
    }
}

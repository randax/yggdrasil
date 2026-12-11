use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use object_store::ObjectStore;
use yg_control::{ControlPlane, JobStage, StageRecorder, time_stage};
use yg_sync::{BlobHydrationError, MirrorSource};

use crate::Metrics;
use crate::checkout::extract_tree;
use crate::extraction_cache::DirectoryCache;
use crate::history::merge_history;
use crate::history_build::{HistoryBuild, HistorySource, build_history};
use crate::pass::{self, PassOutput};
use crate::shard_lifecycle::{
    Publication, PublicationSettlement, publish_revision, settle_publication,
};
use yg_oid::ObjectId;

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
        commit: &ObjectId,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<yg_shard::PreparedShard> {
        let checkout = tempfile::tempdir().context("creating a scratch checkout dir")?;
        let history = self
            .materialise(job, commit, checkout.path(), recorder)
            .await?;
        let PassOutput {
            mut graph,
            search_docs,
            extractions,
        } = self.syntactic_pass(job.repo_id, checkout, recorder).await?;
        self.metrics.record_extractions(extractions);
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

    /// Everything that reads the mirror: bring the commit and its blobs
    /// in, materialize the checkout, and build the history. All of it
    /// runs under the mirror lock — a concurrent fetch reshaping the
    /// mirror (the availability check self-healing, a `--prune` GC'ing
    /// objects) could yank the commit or its ancestors out from under
    /// `git archive` or `git log`. The lock is released before the
    /// parse, which reads only the private checkout: holding the repo's
    /// lock through minutes of parsing would starve its fetches.
    async fn materialise(
        &self,
        job: &yg_control::LeasedIndex,
        commit: &ObjectId,
        checkout: &Path,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<HistoryBuild> {
        let _serialize_same_mirror =
            yg_sync::lock_mirror(&self.git_cache, job.repo_id, INDEX_LEASE).await?;
        let clone_url = yg_sync::join_clone_url(job.base_url.as_str(), &job.slug);
        let forge = yg_sync::forge::builtin().for_kind(&job.forge_kind);
        let auth = yg_sync::forge_token(job.token_env.as_deref(), &clone_url)
            .map(|token| forge.git_auth(token));
        let source = MirrorSource {
            clone_url: &clone_url,
            auth: auth.as_ref(),
            depth: job.fetch_depth,
        };
        let mirror = self
            .ensure_mirror_has(job, commit, &source, recorder)
            .await?;
        hydrate_checked(&mirror, commit, &source, recorder).await?;
        // The async archive pipeline is timeout- and kill-guarded, and
        // remains under the mirror lock until both children settle.
        let archive = time_stage(
            recorder,
            JobStage::Archive,
            extract_tree(&mirror, commit, checkout),
        );
        checked_local_read(&mirror, archive).await?;
        // The history walk runs its own (timeout- and kill-guarded) git log.
        let history = HistorySource {
            control: &self.control,
            store: self.store.as_ref(),
            metrics: &self.metrics,
            job,
            mirror: &mirror,
        };
        let history = time_stage(recorder, JobStage::History, build_history(&history, commit));
        checked_local_read(&mirror, history).await
    }

    /// Run both phases of the syntactic pass off the async executor, each
    /// timed as its own stage — the stage timers also cover a failed or
    /// cancelled phase.
    async fn syntactic_pass(
        &self,
        repo_id: i64,
        checkout: tempfile::TempDir,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<PassOutput> {
        let git_cache = self.git_cache.clone();
        // The blocking task owns the checkout: dropping this future
        // detaches the task, and the files it is reading must outlive it.
        let parse = tokio::task::spawn_blocking(move || {
            let mut cache = DirectoryCache::for_repo(&git_cache, repo_id);
            pass::parse(checkout.path(), &mut cache)
        });
        let parsed = time_stage(recorder, JobStage::Parse, parse)
            .await
            .context("syntactic parse task panicked")??;
        let resolve = tokio::task::spawn_blocking(move || pass::resolve(parsed));
        time_stage(recorder, JobStage::Resolve, resolve)
            .await
            .context("syntactic resolve task panicked")
    }

    /// The local mirror, guaranteed to contain the job's commit. The
    /// cache is worker-local while the queue is not: a job can land on a
    /// host whose cache never saw the repo (or saw an older commit), so
    /// an indexing worker fetches the mirror itself when it must.
    async fn ensure_mirror_has(
        &self,
        job: &yg_control::LeasedIndex,
        commit: &ObjectId,
        source: &MirrorSource<'_>,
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
            .sync(job.repo_id, source, recorder)
            .await
            .context("fetching the mirror for indexing")?;
        // A fetch brings the remote's *current* state, which is not
        // necessarily the job's commit: a shallow depth override prunes
        // older commits, and rewritten history drops them entirely. Say
        // so instead of letting git archive fail cryptically downstream.
        if !commit_available(&mirror, commit).await {
            anyhow::bail!(
                "commit {commit} is still missing after fetching {} — \
                 a shallow fetch depth that no longer reaches it, or \
                 rewritten history; re-adding the repo queues a fresh \
                 fetch whose newer commit supersedes this job",
                source.clone_url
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
fn commit_for_job(commit: &str) -> anyhow::Result<ObjectId> {
    Ok(ObjectId::try_from(commit)?)
}

/// Whether `commit` is present in the (possibly absent) bare mirror.
/// `--git-dir`, not `-C`: discovery would climb out of a missing
/// mirror into whatever repository encloses the cache dir and answer
/// for the wrong repo.
async fn commit_available(mirror: &Path, commit: &ObjectId) -> bool {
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

/// Run a stage that reads the mirror's objects. When it fails, ask git
/// whether the mirror is damaged and, only then, mark it for the next
/// sync to rebuild. The error alone never condemns a mirror — a full
/// scratch disk or a killed child fails the same stages — and the mirror
/// is never discarded here: the sync path first confirms the remote is
/// reachable before replacing it.
async fn checked_local_read<T, E>(
    mirror: &Path,
    read: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let result = read.await;
    if result.is_err() {
        yg_sync::mark_mirror_if_damaged(mirror).await;
    }
    result
}

/// Hydrate the commit's blobs. Only a failed local inspection puts the
/// mirror under suspicion; a failed network fetch says nothing about it.
async fn hydrate_checked(
    mirror: &Path,
    commit: &ObjectId,
    source: &MirrorSource<'_>,
    recorder: &dyn StageRecorder,
) -> Result<(), BlobHydrationError> {
    let result = yg_sync::hydrate_tree_blobs(mirror, commit, source, recorder).await;
    if matches!(result, Err(BlobHydrationError::Inspect(_))) {
        yg_sync::mark_mirror_if_damaged(mirror).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::checkout::TreeExtractionError;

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
        let commit = ObjectId::try_from(sha.as_str()).unwrap();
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
        // A local read that fails against a healthy mirror leaves it alone.
        let unrelated: Result<(), &str> =
            checked_local_read(&mirror, async { Err("disk full") }).await;
        assert!(unrelated.is_err());
        assert!(!yg_sync::mirror_needs_rebuild(&mirror));

        let corrupt = mirror.join("objects").join(&blob[..2]).join(&blob[2..]);
        assert!(corrupt.is_file());
        std::fs::write(&corrupt, "not a git object").unwrap();
        assert!(commit_available(&mirror, &commit).await);

        let checkout = tempfile::tempdir().unwrap();
        let error = checked_local_read(&mirror, extract_tree(&mirror, &commit, checkout.path()))
            .await
            .unwrap_err();
        assert!(
            matches!(
                error,
                TreeExtractionError::Archive { .. }
                    | TreeExtractionError::Unpack {
                        archive: Some(_),
                        ..
                    }
            ),
            "{error}"
        );
        assert!(yg_sync::mirror_needs_rebuild(&mirror));

        let url = format!("file://{}", source_path.display());
        let source = MirrorSource {
            clone_url: &url,
            auth: None,
            depth: None,
        };
        let recorder = yg_control::NoopStageRecorder;
        let rebuilt = yg_sync::GitFetcher::new(cache.path())
            .sync(301, &source, &recorder)
            .await
            .unwrap();
        assert_eq!(rebuilt.kind, yg_sync::SyncKind::Cloned);
        assert!(!yg_sync::mirror_needs_rebuild(&mirror));
        hydrate_checked(&mirror, &commit, &source, &recorder)
            .await
            .unwrap();
        extract_tree(&mirror, &commit, checkout.path())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(checkout.path().join("file.txt")).unwrap(),
            "contents\n"
        );
    }

    #[tokio::test]
    async fn a_failed_blob_fetch_never_condemns_the_mirror() {
        let source = tempfile::tempdir().unwrap();
        let source_path = source.path();
        fixture_git(source_path, &["init", "--quiet", "-b", "main"]);
        fixture_git(source_path, &["config", "uploadpack.allowFilter", "true"]);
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
        let commit = ObjectId::try_from(sha.as_str()).unwrap();
        let cache = tempfile::tempdir().unwrap();
        let mirror = cache.path().join("mirror.git");
        let url = format!("file://{}", source_path.display());
        fixture_git(
            cache.path(),
            &[
                "clone",
                "--bare",
                "--filter=blob:none",
                &url,
                mirror.to_str().unwrap(),
            ],
        );
        // The remote disappears: the blobs cannot be fetched, which is
        // no evidence against the mirror.
        std::fs::remove_dir_all(source_path.join(".git")).unwrap();
        let source = MirrorSource {
            clone_url: &url,
            auth: None,
            depth: None,
        };
        let error = hydrate_checked(&mirror, &commit, &source, &yg_control::NoopStageRecorder)
            .await
            .unwrap_err();
        assert!(matches!(error, BlobHydrationError::Fetch(_)), "{error}");
        assert!(!yg_sync::mirror_needs_rebuild(&mirror));
    }

    #[test]
    fn malformed_commit_is_rejected_at_worker_boundary_before_git_can_spawn() {
        let error = commit_for_job("--exec=x").expect_err("option-like commit must be rejected");

        assert_eq!(error.to_string(), "invalid git object id \"--exec=x\"");
    }
}

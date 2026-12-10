//! Git plumbing: the mirror cache, its locks, and non-interactive git.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use yg_control::{JobStage, StageRecorder, StageTimer};

use crate::forge::GitAuth;

mod process;

pub(crate) use process::run_git_with_input;
use process::{GIT_TIMEOUT, run_git};
pub use process::{GitExitError, local_git_command};

/// A failed local object read can leave a mirror with a valid commit but
/// corrupt tree or blob objects. Remember that across job retries.
pub fn mirror_needs_rebuild(mirror: &std::path::Path) -> bool {
    mirror.join("yg-needs-rebuild").exists()
}

pub fn mark_mirror_for_rebuild(mirror: &std::path::Path) -> anyhow::Result<()> {
    std::fs::write(mirror.join("yg-needs-rebuild"), [])
        .context("marking a damaged mirror for rebuild")
}

/// Resolve the Forge token for a clone: read the env var the control
/// plane names, if any. Defense in depth: whatever the control plane
/// says, a Forge token only ever travels over TLS.
pub fn forge_token(token_env: Option<&str>, clone_url: &str) -> Option<String> {
    token_env
        .and_then(|var| std::env::var(var).ok())
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
        .filter(|_| clone_url.starts_with("https://"))
}

/// The commit a remote's default branch (HEAD) points at, read with a
/// single `git ls-remote` — the cheap conditional request the poll loop
/// spends to detect a moved head without transferring objects. `None`
/// when the remote advertises no HEAD commit (an empty repo, an unborn
/// default branch).
pub async fn remote_head_commit(
    clone_url: &str,
    auth: Option<&GitAuth>,
) -> anyhow::Result<Option<String>> {
    let out = run_git(None, &["ls-remote", clone_url, "HEAD"], auth)
        .await
        .with_context(|| format!("polling {clone_url} for its head"))?;
    // ls-remote (no --symref) prints one line, `<sha>\tHEAD`; take the sha.
    let head = out.lines().find_map(|line| {
        let (oid, name) = line.split_once('\t')?;
        (name == "HEAD" && oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| oid.to_string())
    });
    Ok(head)
}

/// Where repo `repo_id`'s bare mirror lives inside a worker's git cache.
/// The one definition of the cache layout — the fetch side writes here
/// and the indexing side reads here.
pub fn mirror_path(cache_dir: &std::path::Path, repo_id: i64) -> PathBuf {
    cache_dir.join(format!("{repo_id}.git"))
}

/// The operation performed on the local mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    Cloned,
    Fetched,
}

/// A commit resolved by Git after syncing the mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedCommit(Box<str>);

impl SyncedCommit {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SyncedCommit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The synced default-branch commit and whether the mirror was cloned or fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncResult {
    pub head: SyncedCommit,
    pub kind: SyncKind,
}

/// Mirrors remote repositories into a local cache of bare clones, one
/// per repo at [`mirror_path`]. Used by the Sync worker on every fetch
/// job, and by indexing workers to populate their local cache when a
/// job lands on a host that hasn't fetched the repo.
pub struct GitFetcher {
    cache_dir: PathBuf,
}

impl GitFetcher {
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
        }
    }

    /// The cache dir this fetcher mirrors into — what [`lock_mirror`]
    /// guards and [`mirror_path`] resolves against.
    pub fn cache_dir(&self) -> &std::path::Path {
        &self.cache_dir
    }

    /// Bare-clone `clone_url` on first sight, fetch it afterwards; either
    /// way the cache ends at the remote's current state. Returns the
    /// commit the remote's default branch points at and the operation
    /// performed, whose stage duration is recorded even on failure.
    ///
    /// A mirror that exists but isn't usable (interrupted clone, stray
    /// deletion) is discarded and re-cloned rather than left to fail
    /// every retry forever.
    ///
    /// Callers hold the repo's [`lock_mirror`] guard across this call
    /// (and any reads of the mirror they do around it) — the lock is not
    /// taken here so a caller can keep it across a fetch-then-read
    /// sequence.
    pub async fn sync(
        &self,
        repo_id: i64,
        clone_url: &str,
        auth: Option<&GitAuth>,
        depth: Option<i32>,
        recorder: &dyn StageRecorder,
    ) -> anyhow::Result<SyncResult> {
        let local = mirror_path(&self.cache_dir, repo_id);
        let depth_arg = depth.map(|n| format!("--depth={n}"));
        sweep_stale_partials(&self.cache_dir, repo_id).await;
        // A bare repo's skeleton: a well-formed HEAD plus objects/ and
        // refs/. Anything less is wreckage to re-clone — a crash can
        // leave HEAD zero-byte or NUL-filled, a torn restore can drop
        // objects/ — and git would fail "not a git repository" on
        // every retry forever. Deliberately file reads, not a git
        // probe: a probe conflates "git said no" with "git could not
        // run" (missing binary, fd pressure) and would delete a
        // healthy mirror over an environmental blip — and a HEAD that
        // exists but dangles is healed after the fetch by the re-point
        // below, not by re-downloading history that would dangle again.
        let usable = head_names_a_ref(&local.join("HEAD"))
            && local.join("objects").is_dir()
            && local.join("refs").is_dir();
        let (kind, head) = if usable && !mirror_needs_rebuild(&local) {
            let fetched = {
                let _stage = StageTimer::new(recorder, JobStage::Fetch);
                Self::fetch(&local, clone_url, auth, depth_arg.as_deref()).await
            };
            match fetched {
                Ok(head) => (SyncKind::Fetched, head),
                Err(error) => {
                    // Do not discard the cache if the remote cannot be reached.
                    // Preserve the original fetch diagnostics for rate-limit detection.
                    if remote_head(clone_url, auth).await.is_err() {
                        return Err(error);
                    }
                    tracing::warn!(%clone_url, error = format!("{error:#}"), "fetch failed but remote answered; rebuilding mirror");
                    let _stage = StageTimer::new(recorder, JobStage::Clone);
                    let head = self
                        .clone_mirror(repo_id, &local, clone_url, auth, depth_arg.as_deref())
                        .await?;
                    (SyncKind::Cloned, head)
                }
            }
        } else {
            // A marked mirror still has a usable skeleton. Confirm the remote
            // is reachable before discarding it.
            if usable {
                remote_head(clone_url, auth).await?;
            }
            let _stage = StageTimer::new(recorder, JobStage::Clone);
            let head = self
                .clone_mirror(repo_id, &local, clone_url, auth, depth_arg.as_deref())
                .await?;
            (SyncKind::Cloned, head)
        };
        Ok(SyncResult { head, kind })
    }

    async fn resolve_head(local: &std::path::Path) -> anyhow::Result<SyncedCommit> {
        // --verify HEAD^{commit}: on a dangling HEAD, plain `rev-parse
        // HEAD` exits 0 and prints the literal string "HEAD" — which
        // would be recorded as the synced commit. Fail loudly instead.
        let head = run_git_with_input(
            Some(local),
            &["rev-parse", "--verify", "HEAD^{commit}"],
            None,
            None,
            true,
        )
        .await
        .context("resolving the synced commit — the remote's HEAD may be unborn or dangling")?;
        Ok(SyncedCommit(head.trim().into()))
    }

    async fn fetch(
        local: &std::path::Path,
        clone_url: &str,
        auth: Option<&GitAuth>,
        depth_arg: Option<&str>,
    ) -> anyhow::Result<SyncedCommit> {
        let mut args: Vec<&str> = vec!["fetch", "--prune", "--quiet"];
        // Git reuses remote.origin.partialclonefilter for subsequent fetches.
        // Existing full mirrors have no filter and stay full.
        args.extend(depth_arg);
        // git never deepens a shallow mirror on its own: when the
        // depth override is gone but the mirror is still shallow,
        // ask for the rest of history explicitly.
        if depth_arg.is_none() && local.join("shallow").exists() {
            args.push("--unshallow");
        }
        // clone --bare configures no fetch refspec; mirror branches
        // explicitly (refs/heads only — not refs/*, which on GitHub
        // would drag in every change request's head).
        args.extend(["origin", "+refs/heads/*:refs/heads/*"]);
        run_git_with_input(Some(local), &args, auth, None, true)
            .await
            .with_context(|| format!("fetching {clone_url}"))?;
        // git fetch never moves a bare mirror's HEAD — it stays
        // wherever clone set it. After a remote default-branch
        // rename, HEAD would dangle (--prune deleted the old ref)
        // or silently pin the old branch; re-derive it from the
        // remote on every fetch. Best-effort: the fetch itself
        // succeeded, and a HEAD left dangling fails the resolve
        // below loudly — a hiccup here must not fail a healthy
        // fetch.
        match remote_head(clone_url, auth).await {
            // Only re-point at a branch this fetch actually brought:
            // one created-and-made-default after the fetch
            // enumerated refs would leave HEAD dangling until the
            // next sync fetches it.
            Ok(RemoteHead::Branch(branch)) => {
                let target = format!("refs/heads/{branch}");
                if git_says_yes(local, &["rev-parse", "--verify", "--quiet", &target])
                    .await
                    .unwrap_or(false)
                    && let Err(e) =
                        run_git(Some(local), &["symbolic-ref", "HEAD", &target], None).await
                {
                    tracing::warn!(%clone_url, error = format!("{e:#}"), "could not re-point the mirror's HEAD; keeping the old one");
                }
            }
            // The server hides the symref (old protocol, stripping
            // proxy) but still advertises HEAD's commit. A healthy
            // symref HEAD is left alone — never pinned to today's
            // tip — but a dangling one is detached at that commit,
            // and an already-detached one (a previous heal here) is
            // advanced to it, or the synced commit would freeze at
            // detach time forever. Probe failures err toward not
            // writing.
            Ok(RemoteHead::Commit(oid)) => {
                let healthy_symref = git_says_yes(local, &["symbolic-ref", "-q", "HEAD"])
                    .await
                    .unwrap_or(true)
                    && git_says_yes(
                        local,
                        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
                    )
                    .await
                    .unwrap_or(true);
                let have_commit =
                    git_says_yes(local, &["cat-file", "-e", &format!("{oid}^{{commit}}")])
                        .await
                        .unwrap_or(false);
                if !healthy_symref
                    && have_commit
                    && let Err(e) = run_git(
                        Some(local),
                        &["update-ref", "--no-deref", "HEAD", &oid],
                        None,
                    )
                    .await
                {
                    tracing::warn!(%clone_url, error = format!("{e:#}"), "could not point the mirror's HEAD at the remote's HEAD commit");
                }
            }
            // An unborn or hidden remote HEAD: keep what we have.
            Ok(RemoteHead::Unknown) => {}
            Err(e) => {
                tracing::warn!(%clone_url, error = format!("{e:#}"), "could not read the remote HEAD; keeping the mirror's");
            }
        }
        Self::resolve_head(local).await
    }

    async fn clone_mirror(
        &self,
        repo_id: i64,
        local: &std::path::Path,
        clone_url: &str,
        auth: Option<&GitAuth>,
        depth_arg: Option<&str>,
    ) -> anyhow::Result<SyncedCommit> {
        tokio::fs::create_dir_all(&self.cache_dir)
            .await
            .context("creating the git cache directory")?;
        // Clone beside the final path, then rename: the real path
        // only ever holds a complete mirror, however the clone dies.
        // Each attempt gets its own partial dir (pid + counter), so
        // interrupted attempts never write into the live mirror.
        static ATTEMPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let partial = self.cache_dir.join(format!(
            "{}.{}-{}",
            partial_prefix(repo_id),
            std::process::id(),
            ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut args: Vec<&str> = vec!["clone", "--bare", "--quiet", "--filter=blob:none"];
        args.extend(depth_arg);
        let partial_str = partial.to_str().context("git cache path is not UTF-8")?;
        args.extend([clone_url, partial_str]);
        let cloned_into_place = async {
            run_git(None, &args, auth)
                .await
                .with_context(|| format!("cloning {clone_url}"))?;
            let head = Self::resolve_head(&partial).await?;
            // A successful remote probe does not guarantee the subsequent
            // transfer will succeed. Keep the old cache until replacement
            // has been downloaded, so a network failure cannot discard it.
            remove_dir_if_present(local)
                .await
                .context("clearing an unusable mirror from the git cache")?;
            tokio::fs::rename(&partial, local)
                .await
                .context("moving the finished clone into place")?;
            Ok(head)
        }
        .await;
        if cloned_into_place.is_err() {
            let _ = remove_dir_if_present(&partial).await;
        }
        cloned_into_place
    }
}

/// Whether a HEAD file plausibly names a ref ("ref: refs/…") or a
/// commit (a hex oid) — the two shapes git itself writes. A crash can
/// leave HEAD existing but NUL-filled or truncated (the journal
/// replays the rename without the data); such a mirror must re-clone,
/// not fail "not a git repository" on every retry forever. Judged on
/// bytes: refnames may legally hold non-UTF-8, and a healthy mirror
/// must never be condemned over its default branch's spelling.
fn head_names_a_ref(path: &std::path::Path) -> bool {
    let Ok(head) = std::fs::read(path) else {
        return false; // unreadable: wreckage
    };
    let head = head.trim_ascii_end();
    // One logical line, no embedded NULs: a partial write can splice
    // garbage after a valid-looking prefix, and accepting it would keep
    // reusing (and failing on) a mirror the re-clone path should heal.
    if head.iter().any(|b| matches!(b, 0 | b'\n' | b'\r')) {
        return false;
    }
    match head.strip_prefix(b"ref: refs/") {
        Some(target) => target.iter().any(|b| !b.is_ascii_whitespace()),
        // Detached form: exactly a sha1 or sha256 — git writes nothing
        // else, and an unbounded hex check would accept garbage blobs.
        None => {
            (head.len() == 40 || head.len() == 64) && head.iter().all(|b| b.is_ascii_hexdigit())
        }
    }
}

/// Where a remote's HEAD points, as `ls-remote --symref` advertises it.
enum RemoteHead {
    /// The default branch, from the symref capability.
    Branch(String),
    /// The server hid the symref but still listed HEAD's commit.
    Commit(String),
    /// No HEAD advertised at all (unborn HEAD, empty repo).
    Unknown,
}

async fn remote_head(clone_url: &str, auth: Option<&GitAuth>) -> anyhow::Result<RemoteHead> {
    let out = run_git(None, &["ls-remote", "--symref", clone_url, "HEAD"], auth)
        .await
        .with_context(|| format!("asking {clone_url} where its HEAD points"))?;
    let symref = out.lines().find_map(|line| {
        let target = line.strip_prefix("ref: ")?.strip_suffix("\tHEAD")?;
        Some(target.strip_prefix("refs/heads/")?.to_string())
    });
    if let Some(branch) = symref {
        return Ok(RemoteHead::Branch(branch));
    }
    let oid = out.lines().find_map(|line| {
        let oid = line.strip_suffix("\tHEAD")?;
        (oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit())).then(|| oid.to_string())
    });
    Ok(oid.map_or(RemoteHead::Unknown, RemoteHead::Commit))
}

/// Run git for a yes/no question, `Ok` only when git actually ran. A
/// git that could not run (missing binary, spawn pressure, timeout) is
/// an `Err`, never a "no" — callers must not let an environmental blip
/// answer a question about repository state. `--git-dir` for the same
/// no-discovery reason as [`run_git`].
async fn git_says_yes(dir: &std::path::Path, args: &[&str]) -> anyhow::Result<bool> {
    let mut cmd = local_git_command(dir);
    cmd.args(args);
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    let status = tokio::time::timeout(GIT_TIMEOUT, cmd.status())
        .await
        .map_err(|_| anyhow::anyhow!("git {} timed out", args.first().unwrap_or(&"?")))?
        .context("running git (is it installed on this worker?)")?;
    Ok(status.success())
}

/// Holds one repo's mirror lock; work on the mirror — populating it
/// *and* reading it — happens only under a live guard.
pub struct MirrorGuard {
    /// The OS releases the advisory lock when the file closes — guard
    /// drop and worker crash alike.
    _lock_file: std::fs::File,
    _serialize_in_process: tokio::sync::OwnedMutexGuard<()>,
}

/// Serializes work on one repo's mirror — populating it *and* reading
/// it (`git archive` mid-fetch sees half a mirror). The per-kind job
/// leases don't prevent a fetch job and an index job from running
/// concurrently on one repo, in one process or in two sharing a cache
/// dir; two layers close both: an in-process mutex, then an advisory
/// file lock beside the mirror. Advisory locks are unreliable on
/// network filesystems — give a shared cache a local disk.
///
/// Acquisition is bounded by `timeout` — callers pass their job's
/// lease, past which a completion would be fenced off anyway. A hung
/// holder (a stuck git in another process) then fails this one job
/// into backoff instead of wedging the worker's whole queue behind an
/// unbounded wait.
pub async fn lock_mirror(
    cache_dir: &std::path::Path,
    repo_id: i64,
    timeout: Duration,
) -> anyhow::Result<MirrorGuard> {
    let started = std::time::Instant::now();
    // In-process contenders queue on the mutex, so at most one task per
    // process polls the file lock below.
    let in_process = tokio::time::timeout(timeout, mirror_mutex(repo_id).lock_owned())
        .await
        .map_err(|_| {
            anyhow::anyhow!("timed out waiting for this process's work on the repo's mirror")
        })?;
    let in_process_wait = started.elapsed();
    let remaining = timeout.saturating_sub(in_process_wait);
    let lock_path = cache_dir.join(format!("{repo_id}.git.lock"));
    let cache_dir = cache_dir.to_path_buf();
    let lock_task = tokio::task::spawn_blocking(move || -> anyhow::Result<std::fs::File> {
        std::fs::create_dir_all(&cache_dir).context("creating the git cache directory")?;
        let file = open_lock_file(&lock_path)?;
        let file_wait_started = std::time::Instant::now();
        let deadline = file_wait_started + remaining;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if std::time::Instant::now() >= deadline {
                        anyhow::bail!(
                            "gave up on the mirror lock {} after queueing in-process for \
                             {}s and waiting {}s on another process — often a long cold \
                             clone that will still land the mirror; retrying after backoff",
                            lock_path.display(),
                            in_process_wait.as_secs(),
                            file_wait_started.elapsed().as_secs()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(e).with_context(|| {
                        format!("locking the mirror lock {}", lock_path.display())
                    });
                }
            }
        }
    });
    // The poll loop above bounds itself, but only once it is running: a
    // hung filesystem call before it (create_dir_all, the open) or a
    // saturated blocking pool would otherwise wedge this future — and
    // the in-process guard it holds — past every deadline. Bound the
    // whole blocking task by the same budget. On timeout the detached
    // task's eventual result is dropped, closing (and so releasing) a
    // lock it may still win.
    let lock_file = tokio::time::timeout(remaining, lock_task)
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "timed out before the mirror lock poll could run — a hung cache \
                 filesystem or a saturated blocking pool; retrying after backoff"
            )
        })?
        .context("mirror lock task panicked")??;
    Ok(MirrorGuard {
        _lock_file: lock_file,
        _serialize_in_process: in_process,
    })
}

/// Open (creating if needed) a mirror lock file. A stray *directory*
/// squatting on the path is discarded and the open retried once: like
/// the mirrors beside it, the lock heals rather than failing the
/// repo's every job forever. Plain files are never unlinked, however
/// the open failed — unlink-and-recreate would split the lock across
/// two inodes, with the old file's holder and the new file's holder
/// each believing they own the mirror. (A healthy lock file always
/// opens — advisory locks don't block opens — so this can only cost us
/// healing exotic file wreckage, which stays a visible per-job error.)
fn open_lock_file(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
    let open = |path: &std::path::Path| {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false) // the file carries no content, only the lock
            .write(true)
            .open(path)
    };
    open(path).or_else(|_| {
        let _ = std::fs::remove_dir_all(path);
        open(path).with_context(|| format!("opening the mirror lock {}", path.display()))
    })
}

/// The in-process layer of [`lock_mirror`]. Entries are tiny and live
/// for the process — a registry of every repo this worker ever touched.
fn mirror_mutex(repo_id: i64) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<i64, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    > = std::sync::LazyLock::new(Default::default);
    LOCKS
        .lock()
        .expect("mirror lock registry poisoned")
        .entry(repo_id)
        .or_default()
        .clone()
}

/// Name prefix of repo `repo_id`'s in-progress clone attempts — minted
/// by the cloning path, matched by the sweep.
fn partial_prefix(repo_id: i64) -> String {
    format!("{repo_id}.git.partial")
}

/// Best-effort removal of wreckage from clone attempts that never made
/// it into place — crashed workers and rename-race losers leave
/// `<repo>.git.partial.*` directories behind. Callers run under the
/// repo's [`lock_mirror`] guard, which keeps the live clones of every
/// lock-taking process out of the sweep; a writer that bypasses the
/// lock (a pre-upgrade binary mid-rolling-deploy, a cache on a
/// filesystem whose advisory locks are no-ops, manual git) can still
/// lose its in-flight clone here — it fails, is fenced, and retries.
async fn sweep_stale_partials(cache_dir: &std::path::Path, repo_id: i64) {
    let prefix = partial_prefix(repo_id);
    let Ok(mut entries) = tokio::fs::read_dir(cache_dir).await else {
        return; // no cache dir yet — nothing to sweep
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = remove_dir_if_present(&entry.path()).await;
        }
    }
}

/// Clear whatever squats on a cache path — directory tree, plain file,
/// or nothing. "Already gone" is success: two workers whose leases
/// overlapped may race to clear the same wreckage, and losing that race
/// is fine.
async fn remove_dir_if_present(path: &std::path::Path) -> std::io::Result<()> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match tokio::fs::remove_dir_all(path).await {
        Err(e) if e.kind() == NotFound => Ok(()),
        Err(e) if e.kind() == NotADirectory => match tokio::fs::remove_file(path).await {
            Err(e) if e.kind() == NotFound => Ok(()),
            result => result,
        },
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::process::git_command;
    use super::*;

    #[derive(Default)]
    struct ObservedStages(std::sync::Mutex<Vec<JobStage>>);

    impl StageRecorder for ObservedStages {
        fn observe_stage(&self, stage: JobStage, _: Duration) {
            self.0.lock().unwrap().push(stage);
        }
    }

    #[tokio::test]
    async fn sync_records_clone_and_fetch_stages_including_failures() {
        let remote = tempfile::tempdir().unwrap();
        let remote_path = remote.path().to_str().unwrap();
        run_git(
            None,
            &["-C", remote_path, "init", "--quiet", "-b", "main"],
            None,
        )
        .await
        .unwrap();
        run_git(
            None,
            &[
                "-C",
                remote_path,
                "-c",
                "user.name=Test User",
                "-c",
                "user.email=test@example.test",
                "commit",
                "--allow-empty",
                "--no-gpg-sign",
                "--message=initial",
            ],
            None,
        )
        .await
        .unwrap();
        let expected_head = run_git(None, &["-C", remote_path, "rev-parse", "HEAD"], None)
            .await
            .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let fetcher = GitFetcher::new(cache.path());
        let recorder = ObservedStages::default();
        let _guard = lock_mirror(cache.path(), 1, Duration::from_secs(1))
            .await
            .unwrap();
        for kind in [SyncKind::Cloned, SyncKind::Fetched] {
            let result = fetcher
                .sync(1, remote_path, None, None, &recorder)
                .await
                .unwrap();
            assert_eq!(result.head.as_str(), expected_head.trim());
            assert_eq!(result.kind, kind);
        }
        let mirror = mirror_path(cache.path(), 1);
        // A malformed config leaves the bare skeleton intact, but makes
        // fetch fail. A reachable remote permits exactly one re-clone.
        std::fs::write(mirror.join("config"), b"[broken\n").unwrap();
        let healed = fetcher
            .sync(1, remote_path, None, None, &recorder)
            .await
            .unwrap();
        assert_eq!(healed.kind, SyncKind::Cloned);
        assert_eq!(healed.head.as_str(), expected_head.trim());

        // The persistent marker must survive an unreachable remote, then
        // trigger a clone rather than another fetch when the remote returns.
        mark_mirror_for_rebuild(&mirror).unwrap();
        let missing = cache
            .path()
            .join("nonexistent")
            .to_string_lossy()
            .into_owned();
        assert!(
            fetcher
                .sync(1, &missing, None, None, &recorder)
                .await
                .is_err()
        );
        assert!(mirror_needs_rebuild(&mirror));
        assert_eq!(
            fetcher
                .sync(1, remote_path, None, None, &recorder)
                .await
                .unwrap()
                .kind,
            SyncKind::Cloned
        );
        assert!(!mirror_needs_rebuild(&mirror));
        remote.close().unwrap();
        let error = fetcher
            .sync(1, &missing, None, None, &recorder)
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
        assert!(
            fetcher
                .sync(2, &missing, None, None, &recorder)
                .await
                .is_err()
        );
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

    #[cfg(unix)]
    #[tokio::test]
    async fn localized_git_stderr_still_exposes_an_english_rate_limit() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("git");
        std::fs::write(
            &fixture,
            include_str!("../testdata/localized-git-stderr.sh"),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&fixture).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&fixture, permissions).unwrap();

        let output = git_command(&fixture).output().await.unwrap();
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

    #[test]
    fn head_validation_rejects_crash_artifacts_and_accepts_gits_shapes() {
        let dir = tempfile::tempdir().unwrap();
        let head = dir.path().join("HEAD");
        let names_a_ref = |bytes: &[u8]| {
            std::fs::write(&head, bytes).unwrap();
            head_names_a_ref(&head)
        };
        // The shapes git writes.
        assert!(names_a_ref(b"ref: refs/heads/main\n"));
        assert!(
            names_a_ref(b"ref: refs/heads/caf\xe9\n"),
            "refnames may legally hold non-UTF-8"
        );
        assert!(
            names_a_ref(b"0123456789abcdef0123456789abcdef01234567\n"),
            "detached sha1"
        );
        assert!(
            names_a_ref(format!("{}\n", "a".repeat(64)).as_bytes()),
            "detached sha256"
        );
        // Crash artifacts and garbage.
        assert!(!names_a_ref(b""), "empty");
        assert!(!names_a_ref(b"\0\0\0\0\0"), "NUL-filled");
        assert!(
            !names_a_ref(b"ref: refs/heads/main\0\0\0"),
            "NULs spliced after a valid-looking prefix"
        );
        assert!(!names_a_ref(b"ref: refs/   "), "no target after the prefix");
        assert!(!names_a_ref(b"ref: re"), "truncated mid-prefix");
        assert!(
            !names_a_ref(b"ref: refs/heads/a\nref: refs/heads/b\n"),
            "more than one line"
        );
        assert!(
            !names_a_ref(b"0123456789abcdef\n"),
            "hex but not an oid length"
        );
        assert!(
            !names_a_ref("a".repeat(70).as_bytes()),
            "hex garbage block of non-oid length"
        );
        assert!(!names_a_ref(b"not a head at all"), "prose");
    }
}

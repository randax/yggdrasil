//! Shared invocation, authentication and process-lifetime policy for Git.

use std::path::Path;
use std::time::Duration;

use base64::Engine;

use crate::forge::GitAuth;

/// Locale used for git's human-readable diagnostics, which rate-limit
/// detection subsequently matches as English prose.
const GIT_LOCALE: &str = "C";

/// Construct every git child with the process-wide contract applied in
/// one place: non-interactive, English diagnostics, reaped when dropped,
/// and never fetching a missing promised object implicitly — a blobless
/// mirror is only ever filled by an explicit fetch.
pub(super) fn git_command() -> tokio::process::Command {
    let mut command = tokio::process::Command::new("git");
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("LC_ALL", GIT_LOCALE);
    // The explicit option also rejects Git versions that predate it
    // instead of silently ignoring an unsupported environment variable.
    command.arg("--no-lazy-fetch").env("GIT_NO_LAZY_FETCH", "1");
    // A fetch ends with auto-maintenance, detached by default: it would
    // keep writing the mirror, and taking git's lock files, after the
    // caller released the mirror lock. Keep it in the foreground.
    command.args(["-c", "gc.autoDetach=false"]);
    command.args(["-c", "maintenance.autoDetach=false"]);
    command.kill_on_drop(true);
    command
}

/// A git command reading or writing the bare repository at `dir`.
///
/// `dir` is passed as `--git-dir`, not `-C`: `-C` *discovers* the
/// repository, climbing parent directories when `dir` isn't one — a
/// torn mirror inside some enclosing checkout would have its destructive
/// fetch run against that checkout instead of failing.
pub fn local_git_command(dir: &Path) -> tokio::process::Command {
    let mut command = git_command();
    command.arg("--git-dir").arg(dir);
    command
}

/// Last-resort cap on a single git invocation. Network stalls — the
/// realistic hang, a blackholed connection that never RSTs — are
/// killed within ~a minute by the low-speed guard in [`GitRun::run`];
/// this backstop only fires on non-network hangs (a dead cache
/// filesystem), so it is sized to never kill a legitimately slow cold
/// clone of a huge repo. Such a clone outlives its job's lease, but it
/// still lands the mirror — the re-claimed job then needs only a cheap
/// fetch. The timeout drops the future and `kill_on_drop` reaps git.
pub(super) const GIT_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);

/// The git subcommands this crate runs, named in failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitOperation {
    CatFile,
    Clone,
    Config,
    Fetch,
    LsRemote,
    LsTree,
    RevParse,
    SymbolicRef,
    UpdateRef,
}

impl GitOperation {
    fn as_str(self) -> &'static str {
        match self {
            Self::CatFile => "cat-file",
            Self::Clone => "clone",
            Self::Config => "config",
            Self::Fetch => "fetch",
            Self::LsRemote => "ls-remote",
            Self::LsTree => "ls-tree",
            Self::RevParse => "rev-parse",
            Self::SymbolicRef => "symbolic-ref",
            Self::UpdateRef => "update-ref",
        }
    }
}

impl std::fmt::Display for GitOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Git ran and did not succeed, as distinct from a launch or timeout failure.
#[derive(Debug, thiserror::Error)]
#[error("git {operation} failed: {diagnostic}")]
pub struct GitExitError {
    operation: GitOperation,
    /// `None` when a signal ended git before it could exit.
    code: Option<i32>,
    diagnostic: String,
}

impl GitExitError {
    /// Whether git ran to completion and exited with a failure code of
    /// its own — its verdict on the operation, not a kill.
    pub(crate) fn exited_with_code(&self) -> bool {
        self.code.is_some()
    }

    /// Git's stderr, in the C locale.
    pub(crate) fn diagnostic(&self) -> &str {
        &self.diagnostic
    }
}

/// Why one git invocation produced no output.
#[derive(Debug, thiserror::Error)]
pub enum GitRunError {
    #[error(
        "git {operation} still running after {} hours; killed (hung filesystem?)",
        GIT_TIMEOUT.as_secs() / 3600
    )]
    TimedOut { operation: GitOperation },
    #[error("running git (is it installed on this worker?)")]
    Launch(#[source] std::io::Error),
    #[error(transparent)]
    Exit(#[from] GitExitError),
}

impl GitRunError {
    /// The failure, when git itself ran and reported one.
    pub(crate) fn exit(&self) -> Option<&GitExitError> {
        match self {
            Self::Exit(exit) => Some(exit),
            Self::TimedOut { .. } | Self::Launch(_) => None,
        }
    }
}

/// One non-interactive git invocation, run to completion for its stdout.
/// The Forge token travels via `GIT_CONFIG_*` environment variables —
/// never the command line (visible in `ps`) and never the on-disk config.
pub(crate) struct GitRun<'a> {
    operation: GitOperation,
    dir: Option<&'a Path>,
    args: &'a [&'a str],
    auth: Option<&'a GitAuth>,
    stdin: Option<&'a [u8]>,
}

impl<'a> GitRun<'a> {
    /// A command inside the bare mirror at `dir`.
    pub(crate) fn in_mirror(dir: &'a Path, operation: GitOperation, args: &'a [&'a str]) -> Self {
        Self {
            dir: Some(dir),
            ..Self::without_repository(operation, args)
        }
    }

    /// A command that names its own target (`clone`, `ls-remote`).
    pub(crate) fn without_repository(operation: GitOperation, args: &'a [&'a str]) -> Self {
        Self {
            operation,
            dir: None,
            args,
            auth: None,
            stdin: None,
        }
    }

    /// Authenticate against the remote this command contacts.
    pub(crate) fn auth(self, auth: Option<&'a GitAuth>) -> Self {
        Self { auth, ..self }
    }

    /// Feed `input` to git's stdin.
    pub(crate) fn stdin(self, input: &'a [u8]) -> Self {
        Self {
            stdin: Some(input),
            ..self
        }
    }

    fn command(&self) -> tokio::process::Command {
        let mut cmd = match self.dir {
            Some(dir) => local_git_command(dir),
            None => git_command(),
        };
        cmd.args(self.args);
        // Transfers that stall — under 1 KB/s for a minute straight — are
        // dead connections, not slow ones; have git kill them itself so a
        // blackholed remote fails the job in ~a minute instead of holding
        // the worker loop and the mirror lock until GIT_TIMEOUT.
        let mut config = vec![
            ("http.lowSpeedLimit", "1024".to_string()),
            ("http.lowSpeedTime", "60".to_string()),
        ];
        if let Some(auth) = self.auth {
            // The forge adapter dictates the username its tokens pair with.
            let basic = base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{}", auth.username, auth.token));
            config.push(("http.extraHeader", format!("Authorization: Basic {basic}")));
        }
        cmd.env("GIT_CONFIG_COUNT", config.len().to_string());
        for (i, (key, value)) in config.iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), key);
            cmd.env(format!("GIT_CONFIG_VALUE_{i}"), value);
        }
        cmd
    }

    pub(crate) async fn run(self) -> Result<String, GitRunError> {
        let operation = self.operation;
        let out = tokio::time::timeout(GIT_TIMEOUT, output(self.command(), self.stdin))
            .await
            .map_err(|_| GitRunError::TimedOut { operation })?
            .map_err(GitRunError::Launch)?;
        if !out.status.success() {
            return Err(GitExitError {
                operation,
                code: out.status.code(),
                diagnostic: String::from_utf8_lossy(&out.stderr).trim().into(),
            }
            .into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

async fn output(
    mut cmd: tokio::process::Command,
    stdin: Option<&[u8]>,
) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let Some(input) = stdin else {
        return cmd.output().await;
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("stdin piped");
    let (output, written) = tokio::join!(child.wait_with_output(), async move {
        stdin.write_all(input).await
    });
    let output = output?;
    // Preserve git's diagnostic if it closed stdin on failure.
    if output.status.success() {
        written?;
    }
    Ok(output)
}

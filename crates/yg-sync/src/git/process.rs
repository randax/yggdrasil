//! Shared invocation, authentication and process-lifetime policy for Git.

use std::time::Duration;

use anyhow::Context;
use base64::Engine;

use crate::forge::GitAuth;

/// Locale used for git's human-readable diagnostics, which rate-limit
/// detection subsequently matches as English prose.
const GIT_LOCALE: &str = "C";

/// Construct every git child with the process-wide non-interactive and
/// diagnostic-language contract applied in one place.
pub(super) fn git_command(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("LC_ALL", GIT_LOCALE);
    command.kill_on_drop(true);
    command
}

/// Construct a local-only Git read. Missing promised objects must not
/// trigger implicit network requests.
pub fn local_git_command(dir: &std::path::Path) -> tokio::process::Command {
    git_command_for(Some(dir), true)
}

fn git_command_for(dir: Option<&std::path::Path>, no_lazy: bool) -> tokio::process::Command {
    let mut cmd = git_command("git");
    if no_lazy {
        // The explicit option also rejects older Git versions instead of
        // silently ignoring an unsupported environment variable.
        cmd.arg("--no-lazy-fetch").env("GIT_NO_LAZY_FETCH", "1");
    }
    if let Some(dir) = dir {
        cmd.arg("--git-dir").arg(dir);
    }
    cmd
}

/// Last-resort cap on a single git invocation. Network stalls — the
/// realistic hang, a blackholed connection that never RSTs — are
/// killed within ~a minute by the low-speed guard in [`run_git`]; this
/// backstop only fires on non-network hangs (a dead cache filesystem),
/// so it is sized to never kill a legitimately slow cold clone of a
/// huge repo. Such a clone outlives its job's lease, but it still
/// lands the mirror — the re-claimed job then needs only a cheap
/// fetch. The timeout drops the future and `kill_on_drop` reaps git.
pub(super) const GIT_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);

/// Git ran and rejected the operation, as distinct from a launch or timeout failure.
#[derive(Debug, thiserror::Error)]
#[error("git {operation} failed: {diagnostic}")]
pub struct GitExitError {
    operation: String,
    diagnostic: String,
}

impl GitExitError {
    pub fn new(operation: &str, diagnostic: String) -> Self {
        Self {
            operation: operation.into(),
            diagnostic,
        }
    }
}

/// Run git non-interactively, returning stdout. The Forge token travels
/// via `GIT_CONFIG_*` environment variables — never the command line
/// (visible in `ps`) and never the on-disk config.
///
/// `dir` is passed as `--git-dir`, not `-C`: `-C` *discovers* the
/// repository, climbing parent directories when `dir` isn't one — a
/// torn mirror inside some enclosing checkout would have its destructive
/// fetch run against that checkout instead of failing.
pub(super) async fn run_git(
    dir: Option<&std::path::Path>,
    args: &[&str],
    auth: Option<&GitAuth>,
) -> anyhow::Result<String> {
    run_git_with_input(dir, args, auth, None, false).await
}

pub(crate) async fn run_git_with_input(
    dir: Option<&std::path::Path>,
    args: &[&str],
    auth: Option<&GitAuth>,
    input: Option<&[u8]>,
    no_lazy: bool,
) -> anyhow::Result<String> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let mut cmd = git_command_for(dir, no_lazy);
    cmd.args(args);
    let operation = match args {
        ["-c", _, operation, ..] => *operation,
        [operation, ..] => *operation,
        [] => "?",
    };
    // Transfers that stall — under 1 KB/s for a minute straight — are
    // dead connections, not slow ones; have git kill them itself so a
    // blackholed remote fails the job in ~a minute instead of holding
    // the worker loop and the mirror lock until GIT_TIMEOUT.
    let mut config = vec![
        ("http.lowSpeedLimit", "1024".to_string()),
        ("http.lowSpeedTime", "60".to_string()),
    ];
    if let Some(auth) = auth {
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
    let out = tokio::time::timeout(GIT_TIMEOUT, async {
        if let Some(input) = input {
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
        } else {
            cmd.output().await
        }
    })
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "git {} still running after {} hours; killed (hung filesystem?)",
            operation,
            GIT_TIMEOUT.as_secs() / 3600
        )
    })?
    .context("running git (is it installed on this worker?)")?;
    if !out.status.success() {
        return Err(GitExitError::new(
            operation,
            String::from_utf8_lossy(&out.stderr).trim().into(),
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

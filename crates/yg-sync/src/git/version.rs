//! The installed git, checked once at worker boot.

use anyhow::Context;

/// A git release, as `git --version` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GitVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl GitVersion {
    /// The oldest git workers run on: every local read of a blobless
    /// mirror relies on `--no-lazy-fetch` and `GIT_NO_LAZY_FETCH`, and
    /// this release has both.
    pub const MINIMUM: Self = Self {
        major: 2,
        minor: 45,
        patch: 0,
    };

    /// Parse `git --version` output. Vendors append their own suffixes
    /// (`2.54.0 (Apple Git-157)`, `2.47.2.windows.1`, `2.46.0-rc1`);
    /// only the leading numeric components matter, and a missing patch
    /// level counts as zero.
    pub(crate) fn parse(output: &str) -> Result<Self, GitVersionError> {
        let unrecognized = || GitVersionError::Unrecognized(output.trim().into());
        let version = output
            .trim()
            .strip_prefix("git version ")
            .and_then(|rest| rest.split_whitespace().next())
            .ok_or_else(unrecognized)?;
        let mut components = version.split('.').map(leading_number);
        let major = components.next().flatten().ok_or_else(unrecognized)?;
        let minor = components.next().flatten().ok_or_else(unrecognized)?;
        let patch = components.next().flatten().unwrap_or(0);
        Ok(Self {
            major,
            minor,
            patch,
        })
    }
}

impl std::fmt::Display for GitVersion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum GitVersionError {
    #[error("could not read a version from `git --version` output {0:?}")]
    Unrecognized(Box<str>),
    #[error(
        "git {found} is too old: workers need git {} or newer to read blobless mirrors",
        GitVersion::MINIMUM
    )]
    TooOld { found: GitVersion },
}

fn leading_number(component: &str) -> Option<u32> {
    let digits = component
        .find(|c: char| !c.is_ascii_digit())
        .map_or(component, |end| &component[..end]);
    digits.parse().ok()
}

fn require_supported(found: GitVersion) -> Result<GitVersion, GitVersionError> {
    if found < GitVersion::MINIMUM {
        return Err(GitVersionError::TooOld { found });
    }
    Ok(found)
}

/// Fail a worker at boot, not on every job: a git that predates
/// [`GitVersion::MINIMUM`] rejects every local mirror read.
pub async fn require_supported_git() -> anyhow::Result<GitVersion> {
    // Deliberately not the shared command: a git too old for its
    // `--no-lazy-fetch` rejects the option before answering `--version`.
    let output = tokio::process::Command::new("git")
        .arg("--version")
        .env("LC_ALL", "C")
        .kill_on_drop(true)
        .output()
        .await
        .context("running git --version (is git installed on this worker?)")?;
    let found = GitVersion::parse(&String::from_utf8_lossy(&output.stdout))?;
    Ok(require_supported(found)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(major: u32, minor: u32, patch: u32) -> GitVersion {
        GitVersion {
            major,
            minor,
            patch,
        }
    }

    #[test]
    fn parses_plain_and_vendor_suffixed_versions() {
        for (output, expected) in [
            ("git version 2.45.0\n", version(2, 45, 0)),
            ("git version 2.54.0 (Apple Git-157)\n", version(2, 54, 0)),
            ("git version 2.47.2.windows.1\n", version(2, 47, 2)),
            ("git version 2.46.0-rc1\n", version(2, 46, 0)),
            ("git version 2.50.GIT\n", version(2, 50, 0)),
            ("git version 3.0\n", version(3, 0, 0)),
        ] {
            assert_eq!(GitVersion::parse(output), Ok(expected), "{output:?}");
        }
    }

    #[test]
    fn rejects_output_without_a_version() {
        for output in ["", "git version", "git version next", "hg 6.1", "2.45.0"] {
            assert_eq!(
                GitVersion::parse(output),
                Err(GitVersionError::Unrecognized(output.into())),
                "{output:?}"
            );
        }
    }

    #[test]
    fn only_versions_with_lazy_fetch_control_are_supported() {
        assert_eq!(require_supported(version(2, 45, 0)), Ok(version(2, 45, 0)));
        assert_eq!(require_supported(version(3, 0, 0)), Ok(version(3, 0, 0)));
        let error = require_supported(version(2, 44, 9)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "git 2.44.9 is too old: workers need git 2.45.0 or newer to read blobless mirrors"
        );
    }

    #[tokio::test]
    async fn the_installed_git_is_supported() {
        require_supported_git().await.unwrap();
    }
}

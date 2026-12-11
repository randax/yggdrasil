//! A file's path inside a repository, as git names it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A repository-relative path git reported for a commit. Never empty and
/// never containing NUL, the byte that frames paths in git's output, so a
/// misframed record cannot be stored as a path.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct RepoPath(Box<str>);

impl RepoPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for RepoPath {
    type Error = InvalidRepoPath;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        if is_repo_path(value) {
            Ok(Self(value.into()))
        } else {
            Err(InvalidRepoPath(value.into()))
        }
    }
}

impl TryFrom<String> for RepoPath {
    type Error = InvalidRepoPath;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if is_repo_path(&value) {
            Ok(Self(value.into_boxed_str()))
        } else {
            Err(InvalidRepoPath(value.into_boxed_str()))
        }
    }
}

impl PartialEq<&str> for RepoPath {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl fmt::Display for RepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct InvalidRepoPath(Box<str>);

impl fmt::Display for InvalidRepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid repository path {:?}", self.0)
    }
}

impl std::error::Error for InvalidRepoPath {}

fn is_repo_path(value: &str) -> bool {
    !value.is_empty() && !value.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_any_name_git_can_report() {
        for value in ["a.go", "dir/with space/ö.rs", "line\nbreak"] {
            assert_eq!(RepoPath::try_from(value).unwrap(), value);
        }
    }

    #[test]
    fn rejects_empty_and_misframed_paths_from_input_and_storage() {
        for value in ["", "a\0b"] {
            assert!(RepoPath::try_from(value).is_err());
            assert!(RepoPath::try_from(value.to_string()).is_err());
        }
        assert!(serde_json::from_str::<RepoPath>(r#""""#).is_err());
        assert_eq!(
            serde_json::from_str::<RepoPath>(r#""a.go""#).unwrap(),
            "a.go"
        );
    }
}

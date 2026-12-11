//! The validated identity of an immutable Shard revision.

use std::fmt;

use serde::{Deserialize, Serialize};
use yg_oid::ObjectId;

/// A Shard revision id, also a single segment of its object-store prefix
/// `shards/<repo_id>/<revision>/`.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Revision(Box<str>);

impl Revision {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Derive the same revision for a commit, compile-time pass name, and
    /// schema version. The pass must not contain path separators, whitespace,
    /// or control characters.
    ///
    /// # Panics
    ///
    /// Panics if the pass does not produce a valid revision id.
    pub fn for_commit(commit: &ObjectId, pass: &str, schema_version: u32) -> Self {
        Self::try_from(format!("{commit}-{pass}-v{schema_version}"))
            .expect("compile-time pass name must form a valid Shard revision")
    }
}

impl TryFrom<&str> for Revision {
    type Error = InvalidRevision;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        if is_revision(value) {
            Ok(Self(value.into()))
        } else {
            Err(InvalidRevision(value.into()))
        }
    }
}

impl TryFrom<String> for Revision {
    type Error = InvalidRevision;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if is_revision(&value) {
            Ok(Self(value.into_boxed_str()))
        } else {
            Err(InvalidRevision(value.into_boxed_str()))
        }
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct InvalidRevision(Box<str>);

impl fmt::Display for InvalidRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid Shard revision {:?}", self.0)
    }
}

impl std::error::Error for InvalidRevision {}

fn is_revision(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && !value.chars().any(|character| {
            character == '/' || character.is_whitespace() || character.is_control()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserialization_uses_the_same_validation_as_inputs() {
        let revision = Revision::try_from("revision-v1").unwrap();
        let json = serde_json::to_string(&revision).unwrap();
        assert_eq!(json, r#""revision-v1""#);
        assert_eq!(serde_json::from_str::<Revision>(&json).unwrap(), revision);
        assert!(serde_json::from_str::<Revision>(r#""../revision""#).is_err());
    }

    #[test]
    fn accepts_single_nonempty_segments() {
        for value in ["revision", "abc-syntactic-v7", "rev.1", "révision"] {
            let revision = Revision::try_from(value).unwrap();
            assert_eq!(revision.as_str(), value);
            assert_eq!(revision.to_string(), value);
            assert_eq!(Revision::try_from(value.to_string()).unwrap(), revision);
        }
    }

    #[test]
    fn rejects_empty_dot_and_non_segment_values() {
        for value in [
            "", ".", "..", "a/b", "a b", "a\t", "a\n", "a\u{a0}", "a\0", "a\u{7f}",
        ] {
            let error = Revision::try_from(value).expect_err("invalid revision must be rejected");
            assert_eq!(
                error.to_string(),
                format!("invalid Shard revision {value:?}")
            );
            assert_eq!(Revision::try_from(value.to_string()).unwrap_err(), error);
        }
    }

    #[test]
    fn derives_commit_pass_and_schema_version() {
        let commit = ObjectId::try_from("0123456789abcdef0123456789abcdef01234567").unwrap();
        let revision = Revision::for_commit(&commit, "syntactic", 7);
        assert_eq!(
            revision.as_str(),
            "0123456789abcdef0123456789abcdef01234567-syntactic-v7"
        );
    }

    #[test]
    #[should_panic(expected = "compile-time pass name must form a valid Shard revision")]
    fn invalid_pass_cannot_create_an_invalid_revision() {
        let commit = ObjectId::try_from("0123456789abcdef0123456789abcdef01234567").unwrap();
        Revision::for_commit(&commit, "invalid/pass", 7);
    }
}

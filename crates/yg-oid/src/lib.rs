//! The one validated git object id: commits queued for indexing, heads
//! resolved by a sync, blobs requested from a remote, and the commits of
//! stored history all share this definition.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A full, lowercase git object id (SHA-1 or SHA-256). Only a validated
/// id may be passed to git as a revision or written to its stdin.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ObjectId(Box<str>);

impl ObjectId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for ObjectId {
    type Error = InvalidObjectId;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        if is_full_object_id(value) {
            Ok(Self(value.into()))
        } else {
            Err(InvalidObjectId(value.into()))
        }
    }
}

impl TryFrom<String> for ObjectId {
    type Error = InvalidObjectId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if is_full_object_id(&value) {
            Ok(Self(value.into_boxed_str()))
        } else {
            Err(InvalidObjectId(value.into_boxed_str()))
        }
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct InvalidObjectId(Box<str>);

impl fmt::Display for InvalidObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid git object id {:?}", self.0)
    }
}

impl std::error::Error for InvalidObjectId {}

/// Git's full object ids are 40 (SHA-1) or 64 (SHA-256) lowercase hex
/// characters.
fn is_full_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserialization_uses_the_same_validation_as_git_inputs() {
        let valid = "0123456789abcdef0123456789abcdef01234567";
        let expected = ObjectId::try_from(valid).unwrap();
        let json = serde_json::to_string(&expected).unwrap();
        assert_eq!(serde_json::from_str::<ObjectId>(&json).unwrap(), expected);
        assert!(serde_json::from_str::<ObjectId>(r#""--exec=x""#).is_err());
    }

    #[test]
    fn accepts_full_lowercase_sha1_and_sha256_object_ids() {
        assert!(ObjectId::try_from("0123456789abcdef0123456789abcdef01234567").is_ok());
        assert!(
            ObjectId::try_from("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
                .is_ok()
        );
    }

    #[test]
    fn rejects_option_like_short_non_hex_and_uppercase_values() {
        for value in [
            "--exec=x",
            "deadbeef",
            "g123456789abcdef0123456789abcdef01234567",
            "0123456789ABCDEF0123456789ABCDEF01234567",
        ] {
            let error = ObjectId::try_from(value).expect_err("malformed id must be rejected");
            assert_eq!(
                error.to_string(),
                format!("invalid git object id {value:?}")
            );
        }
    }
}

//! Parsing and formatting external node identifiers and repo qualifiers.

use serde::{Deserialize, Serialize};

/// Where a qualifier ends inside `rest`: at the first ':', except a
/// colon introducing a port — digits then '/' — which is part of the
/// authority (`git.corp.example:8443/acme/widgets`), pushing the
/// boundary to the next colon. Returns `(qualifier, after)`.
fn split_qualifier(rest: &str) -> Option<(&str, &str)> {
    let first = rest.find(':')?;
    let after = &rest[first + 1..];
    // A port colon sits inside the authority: nothing before it may be
    // a path yet (no '/'), and digits then '/' must follow.
    let port_like = !rest[..first].contains('/')
        && matches!(after.find('/'),
            Some(slash) if slash > 0 && after[..slash].bytes().all(|b| b.is_ascii_digit()));
    let boundary = if port_like {
        first + 1 + after.find(':')?
    } else {
        first
    };
    Some((&rest[..boundary], &rest[boundary + 1..]))
}

/// Whether `qualifier` is a complete qualifier on its own (for `repo:`
/// ids, which carry no local part): colon-free, except a port.
fn whole_qualifier(qualifier: &str) -> bool {
    !qualifier.is_empty() && split_qualifier(qualifier).is_none()
}

/// Whether a repo qualifier is addressable by this grammar: it must
/// round-trip through both the bare form (`repo:<qualifier>`) and the
/// prefixed form (`file:<qualifier>:<path>`). Qualifiers with a colon
/// outside a port — an IPv6 host, a path containing `:` — are not.
/// Registration checks this up front, so an unaddressable forge URL is
/// rejected with a reason instead of indexing a repo no id can reach.
pub fn addressable_qualifier(qualifier: &str) -> bool {
    whole_qualifier(qualifier)
        && split_qualifier(&format!("{qualifier}:x"))
            .is_some_and(|(repo, local)| repo == qualifier && local == "x")
}

/// A parsed external node id: which repo's Shard to ask, and the
/// Shard-internal id within it (`None` for the Repo node itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerbId {
    /// Repo qualifier, e.g. `github.com/acme/widgets`.
    pub repo: String,
    /// Shard-internal id, e.g. `sym:cmd/main.go#Hello`.
    pub local: Option<String>,
}

impl VerbId {
    /// Parse an external id. Errors are client-facing: they say what a
    /// well-formed id looks like, not where parsing stopped.
    pub fn parse(id: &str) -> Result<Self, String> {
        let malformed = || {
            format!(
                "malformed node id {id:?}: expected repo:<repo>, \
                 file:<repo>:<path>, sym:<repo>:<path>#<name>, \
                 pkg:<repo>:<import-path>, commit:<repo>:<sha>, or \
                 contributor:<repo>:<email>"
            )
        };
        let (kind, rest) = id.split_once(':').ok_or_else(malformed)?;
        match kind {
            "repo" => {
                if !whole_qualifier(rest) {
                    return Err(malformed());
                }
                Ok(Self {
                    repo: rest.to_string(),
                    local: None,
                })
            }
            "file" | "sym" | "pkg" | "commit" | "contributor" => {
                let (repo, local) = split_qualifier(rest).ok_or_else(malformed)?;
                if repo.is_empty() || local.is_empty() {
                    return Err(malformed());
                }
                Ok(Self {
                    repo: repo.to_string(),
                    local: Some(format!("{kind}:{local}")),
                })
            }
            _ => Err(malformed()),
        }
    }

    /// The external form of a Shard-internal id within this id's repo:
    /// the repo qualifier spliced in after the kind prefix.
    pub(crate) fn qualify(&self, local: &str) -> String {
        match local.split_once(':') {
            Some((kind, rest)) => format!("{kind}:{}:{rest}", self.repo),
            // Shards only hold prefixed ids; pass anything else through
            // rather than inventing a shape for it.
            None => local.to_string(),
        }
    }

    /// This id's external form.
    pub fn external(&self) -> String {
        match &self.local {
            Some(local) => self.qualify(local),
            None => format!("repo:{}", self.repo),
        }
    }
}

impl Serialize for VerbId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.external())
    }
}

impl<'de> Deserialize<'de> for VerbId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let id = String::deserialize(deserializer)?;
        Self::parse(&id).map_err(serde::de::Error::custom)
    }
}

impl std::fmt::Display for VerbId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.external())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_with_port_bearing_qualifiers_round_trip() {
        let id = "sym:git.corp.example:8443/acme/widgets:cmd/main.go#Hello";
        let parsed = VerbId::parse(id).unwrap();
        assert_eq!(parsed.repo, "git.corp.example:8443/acme/widgets");
        assert_eq!(parsed.local.as_deref(), Some("sym:cmd/main.go#Hello"));
        assert_eq!(parsed.external(), id);

        let repo = VerbId::parse("repo:git.corp.example:8443/acme/widgets").unwrap();
        assert_eq!(repo.repo, "git.corp.example:8443/acme/widgets");
        assert_eq!(repo.local, None);
    }

    #[test]
    fn contributor_ids_round_trip_with_colons_in_the_email() {
        // A Contributor id carries the author's email as its local part,
        // and an email can contain a colon. The repo qualifier always holds
        // a '/', so the repo/local boundary lands at the first colon and the
        // whole email survives — even one that itself looks port-like.
        for email in [
            "alice@example.com",
            "weird:user@example.com",
            "9999/bot@x.io",
        ] {
            let id = format!("contributor:github.com/acme/widgets:{email}");
            let parsed = VerbId::parse(&id).unwrap_or_else(|e| panic!("{id:?}: {e}"));
            assert_eq!(parsed.repo, "github.com/acme/widgets");
            assert_eq!(
                parsed.local.as_deref(),
                Some(format!("contributor:{email}").as_str())
            );
            assert_eq!(parsed.external(), id, "{id:?} must round-trip");
        }
    }

    #[test]
    fn commit_ids_round_trip() {
        let id = "commit:github.com/acme/widgets:1a2b3c4d5e6f";
        let parsed = VerbId::parse(id).unwrap();
        assert_eq!(parsed.repo, "github.com/acme/widgets");
        assert_eq!(parsed.local.as_deref(), Some("commit:1a2b3c4d5e6f"));
        assert_eq!(parsed.external(), id);
    }

    #[test]
    fn pkg_ids_round_trip_with_slashes_in_the_import_path() {
        let id = "pkg:github.com/acme/widgets:golang.org/x/net/html";
        let parsed = VerbId::parse(id).unwrap();
        assert_eq!(parsed.repo, "github.com/acme/widgets");
        assert_eq!(parsed.local.as_deref(), Some("pkg:golang.org/x/net/html"));
        assert_eq!(parsed.external(), id);
    }

    #[test]
    fn ids_with_path_qualifiers_round_trip() {
        // file:// fixtures: the qualifier is a filesystem path, whose
        // leading '/' must not be mistaken for an authority.
        let id = "file:/tmp/fixtures/acme/widgets:main.go";
        let parsed = VerbId::parse(id).unwrap();
        assert_eq!(parsed.repo, "/tmp/fixtures/acme/widgets");
        assert_eq!(parsed.local.as_deref(), Some("file:main.go"));
        assert_eq!(parsed.external(), id);
    }

    #[test]
    fn malformed_ids_are_rejected_with_the_expected_shapes() {
        for bad in [
            "not-an-id",
            "repo:",
            "sym:no-local-part",
            "file::empty-repo",
            "sym:repo:",
            "unknown:repo:x",
            // A non-port colon inside a repo: id's qualifier.
            "repo:github.com/a:b",
        ] {
            assert!(VerbId::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }
}

//! Unfiltered commit facts used by index workers, never by Shard readers.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use yg_oid::ObjectId;

use crate::RepoPath;

/// The history of one head, before projection onto the current tree.
///
/// Always in canonical order — commits by descending committer time then
/// ascending sha, each commit's paths ascending — whatever order they
/// were collected, merged or stored in. This is the one place history
/// is ordered: everything derived from facts is independent of git's
/// traversal order because the facts themselves are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "CollectedFacts")]
pub struct HistoryFacts {
    commits: Vec<CommitFact>,
}

impl HistoryFacts {
    pub fn new(mut commits: Vec<CommitFact>) -> Self {
        for commit in &mut commits {
            commit.paths.sort_unstable();
        }
        commits.sort_unstable_by(canonical_order);
        Self { commits }
    }

    pub fn commits(&self) -> &[CommitFact] {
        &self.commits
    }

    pub fn into_commits(self) -> Vec<CommitFact> {
        self.commits
    }
}

/// Facts as read from storage, before the canonical order is restored.
#[derive(Deserialize)]
struct CollectedFacts {
    commits: Vec<CommitFact>,
}

impl From<CollectedFacts> for HistoryFacts {
    fn from(collected: CollectedFacts) -> Self {
        Self::new(collected.commits)
    }
}

/// Descending committer time, then ascending full sha: independent of
/// ancestry traversal or the order in which facts are collected.
fn canonical_order(a: &CommitFact, b: &CommitFact) -> Ordering {
    b.committed_at
        .cmp(&a.committed_at)
        .then_with(|| a.sha.cmp(&b.sha))
}

/// One commit's metadata and all touched paths, including deleted files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFact {
    pub sha: ObjectId,
    pub committed_at: i64,
    pub author_name: String,
    pub author_email: String,
    pub subject: String,
    pub paths: Vec<RepoPath>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(sha: char, committed_at: i64) -> CommitFact {
        CommitFact {
            sha: ObjectId::try_from(sha.to_string().repeat(40).as_str()).unwrap(),
            committed_at,
            author_name: "Alice".into(),
            author_email: "alice@example.com".into(),
            subject: "edit".into(),
            paths: ["b.go", "a.go"]
                .map(|path| RepoPath::try_from(path).unwrap())
                .into(),
        }
    }

    #[test]
    fn facts_are_canonical_however_they_were_collected_or_stored() {
        let facts = HistoryFacts::new(vec![fact('c', 1), fact('b', 2), fact('a', 2)]);
        let order: Vec<_> = facts
            .commits()
            .iter()
            .map(|commit| &commit.sha.as_str()[..1])
            .collect();
        assert_eq!(order, ["a", "b", "c"], "newest first, then ascending sha");
        assert!(
            facts
                .commits()
                .iter()
                .all(|commit| commit.paths == ["a.go", "b.go"])
        );

        let stored = serde_json::json!({
            "commits": [fact('b', 2), fact('c', 1), fact('a', 2)]
        });
        assert_eq!(
            serde_json::from_value::<HistoryFacts>(stored).unwrap(),
            facts
        );
    }
}

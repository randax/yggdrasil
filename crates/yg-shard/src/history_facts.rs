//! Unfiltered commit facts used by index workers, never by Shard readers.

use serde::{Deserialize, Serialize};

use crate::CommitSha;

/// The history of one head, before projection onto the current tree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFacts {
    pub commits: Vec<CommitFact>,
}

/// One commit's metadata and all touched paths, including deleted files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFact {
    pub sha: CommitSha,
    pub committed_at: i64,
    pub author_name: String,
    pub author_email: String,
    pub subject: String,
    pub paths: Vec<String>,
}

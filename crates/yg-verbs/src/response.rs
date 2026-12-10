//! Response node views and directional edge summaries shared by Verbs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::VerbId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResponseNodeKind {
    Repo,
    File,
    Symbol,
    Package,
    Commit,
    Contributor,
}

impl ResponseNodeKind {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "Repo" => Some(Self::Repo),
            "File" => Some(Self::File),
            "Symbol" => Some(Self::Symbol),
            "Package" => Some(Self::Package),
            "Commit" => Some(Self::Commit),
            "Contributor" => Some(Self::Contributor),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "Repo",
            Self::File => "File",
            Self::Symbol => "Symbol",
            Self::Package => "Package",
            Self::Commit => "Commit",
            Self::Contributor => "Contributor",
        }
    }
}

impl From<yg_shard::NodeKind> for ResponseNodeKind {
    fn from(kind: yg_shard::NodeKind) -> Self {
        match kind {
            yg_shard::NodeKind::File => Self::File,
            yg_shard::NodeKind::Symbol => Self::Symbol,
            yg_shard::NodeKind::Package => Self::Package,
            yg_shard::NodeKind::Commit => Self::Commit,
            yg_shard::NodeKind::Contributor => Self::Contributor,
        }
    }
}

impl std::fmt::Display for ResponseNodeKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A node as Verb responses carry it: the external id plus everything
/// the Shard knows about the node itself. A Commit's committer date is
/// deliberately not here — it is surfaced by the `history` Verb, the one
/// place commit dates are answered; `node`/`neighbors` describe structure.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeView {
    pub id: VerbId,
    pub kind: ResponseNodeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// One edge kind's worth of a node's edges, with how those edges were
/// derived: `{"kind": "DEFINES", "count": 2, "provenance": {"syntactic": 2}}`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeKindSummary {
    pub kind: yg_shard::EdgeKind,
    pub count: i64,
    /// Edge count per provenance value (CONTEXT.md: how an edge was
    /// derived).
    pub provenance: BTreeMap<yg_shard::Provenance, i64>,
}

/// A node's edges grouped by direction then kind.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeSummary {
    #[serde(rename = "in")]
    pub inbound: Vec<EdgeKindSummary>,
    pub out: Vec<EdgeKindSummary>,
}

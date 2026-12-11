//! The Shard graph model, node and edge kinds, and provenance.

use serde::{Deserialize, Serialize};

/// Name of the M0 indexing pass, as recorded in revision ids, manifests,
/// and the control plane's `provenance_level`. The precise pass (M1)
/// adds its own.
pub const SYNTACTIC_PASS: &str = "syntactic";

/// Confidence ceiling for one heuristic syntactic name resolution.
///
/// ADR 0006 defines this value and its N-way spread for syntactic-pass
/// edges. Fuzzy node addressing borrows the same convention.
pub const SYNTACTIC_MATCH: f64 = 0.9;

/// How a graph edge was derived (ADR 0002, CONTEXT.md). Carried by every
/// edge from day one, even while only syntactic values exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provenance {
    /// Compiler-grade indexer (SCIP) — arrives with the M1 precise pass.
    Precise,
    /// Heuristic parsing (tree-sitter).
    Syntactic,
    /// Deterministically derived from non-code sources.
    Extracted,
    /// Heuristic guess, reversible.
    Inferred,
}

impl Provenance {
    /// Every provenance level, in one place, so tests can assert the
    /// control plane's CHECK constraint mirrors exactly this vocabulary.
    pub const ALL: [Provenance; 4] = [
        Provenance::Precise,
        Provenance::Syntactic,
        Provenance::Extracted,
        Provenance::Inferred,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Provenance::Precise => "precise",
            Provenance::Syntactic => "syntactic",
            Provenance::Extracted => "extracted",
            Provenance::Inferred => "inferred",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|item| item.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NodeKind {
    File,
    Symbol,
    /// An imported package, named by import path (RFC 0001 §5) — the
    /// target IMPORTS edges point at whether or not the package's source
    /// is in this repo.
    Package,
    /// A commit on the default branch (RFC 0001 §5), keyed by its sha;
    /// carries the commit subject and committer date. TOUCHES edges fan
    /// out to the Files it changed.
    Commit,
    /// A person appearing in the repo's history (CONTEXT.md), keyed by
    /// email within this repo's Shard — cross-Forge identity merge is M2.
    /// AUTHORED edges point at the Commits they wrote.
    Contributor,
}

/// Compile-time backstop for `NodeKind::ALL`: a new variant makes this
/// match non-exhaustive (build error), forcing whoever adds it to come
/// here — next to `ALL` and its length assert — rather than silently
/// leaving `ALL` short. The assert pins the count so a forgotten `ALL`
/// entry fails the build too. (Set *equality* with the variants — e.g.
/// catching a duplicate that masks a drop — is enforced by the
/// cross-crate drift test in yg-api, which compares against the writer.)
const _: () = {
    fn count(kind: NodeKind) -> usize {
        match kind {
            NodeKind::File => 1,
            NodeKind::Symbol => 1,
            NodeKind::Package => 1,
            NodeKind::Commit => 1,
            NodeKind::Contributor => 1,
        }
    }
    let _ = count;
    assert!(NodeKind::ALL.len() == 5);
};

impl NodeKind {
    /// Every node kind, for exhaustive checks (a cross-crate test holds
    /// the id grammar in yg-verbs to this list; the `const _` block
    /// above pins its length, the yg-api drift test its contents).
    pub const ALL: &'static [NodeKind] = &[
        NodeKind::File,
        NodeKind::Symbol,
        NodeKind::Package,
        NodeKind::Commit,
        NodeKind::Contributor,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::File => "File",
            NodeKind::Symbol => "Symbol",
            NodeKind::Package => "Package",
            NodeKind::Commit => "Commit",
            NodeKind::Contributor => "Contributor",
        }
    }

    /// Parse the wire spelling (the [`Self::as_str`] form) back to a kind
    /// — the `search` Verb's `kinds` filter validates against this.
    pub fn parse(kind: &str) -> Option<NodeKind> {
        NodeKind::ALL.iter().copied().find(|k| k.as_str() == kind)
    }

    /// The id prefix a node of this kind carries (`file:…`, `sym:…`,
    /// `pkg:…`) — the one place the wire prefix is defined, used by the
    /// `Node` constructors and matched by yg-verbs' id grammar.
    pub fn id_prefix(self) -> &'static str {
        match self {
            NodeKind::File => "file",
            NodeKind::Symbol => "sym",
            NodeKind::Package => "pkg",
            NodeKind::Commit => "commit",
            NodeKind::Contributor => "contributor",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EdgeKind {
    Defines,
    Calls,
    Imports,
    Extends,
    Implements,
    /// Commit → File: the commit changed this file (RFC 0001 §5).
    Touches,
    /// Contributor → Commit: this contributor authored the commit.
    Authored,
}

/// Compile-time backstop for `EdgeKind::ALL` — see the guard above
/// [`NodeKind::ALL`] for the mechanism and its limits.
const _: () = {
    fn count(kind: EdgeKind) -> usize {
        match kind {
            EdgeKind::Defines => 1,
            EdgeKind::Calls => 1,
            EdgeKind::Imports => 1,
            EdgeKind::Extends => 1,
            EdgeKind::Implements => 1,
            EdgeKind::Touches => 1,
            EdgeKind::Authored => 1,
        }
    }
    let _ = count;
    assert!(EdgeKind::ALL.len() == 7);
};

impl EdgeKind {
    /// Every edge kind, for exhaustive checks (yg-verbs reads its
    /// `edge_kinds` filter vocabulary straight from this list; the
    /// `const _` block above pins its length).
    pub const ALL: &'static [EdgeKind] = &[
        EdgeKind::Defines,
        EdgeKind::Calls,
        EdgeKind::Imports,
        EdgeKind::Extends,
        EdgeKind::Implements,
        EdgeKind::Touches,
        EdgeKind::Authored,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EdgeKind::Defines => "DEFINES",
            EdgeKind::Calls => "CALLS",
            EdgeKind::Imports => "IMPORTS",
            EdgeKind::Extends => "EXTENDS",
            EdgeKind::Implements => "IMPLEMENTS",
            EdgeKind::Touches => "TOUCHES",
            EdgeKind::Authored => "AUTHORED",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|item| item.as_str() == value)
    }
}

/// A graph node. IDs are stable content-derived strings relative to the
/// repo (`file:<path>`, `sym:<path>#<name>`) so Shard rebuilds don't
/// invalidate references held by agents mid-session (RFC 0001 §5).
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: String,
    pub kind: NodeKind,
    /// Human name: a Symbol's name, a Package's import path, a Commit's
    /// subject line, a Contributor's display name. None for nodes whose
    /// id says it all (Files).
    pub name: Option<String>,
    /// Repo-relative path for file-anchored nodes (File, Symbol).
    pub path: Option<String>,
    /// Committer date in unix seconds — set on Commit nodes, the key the
    /// `history` Verb orders by and filters `since` against. None for
    /// every other kind.
    pub committed_at: Option<i64>,
}

impl Node {
    /// The File node for a repo-relative path: id `file:<path>`.
    pub fn file(path: &str) -> Self {
        Self {
            id: format!("{}:{path}", NodeKind::File.id_prefix()),
            kind: NodeKind::File,
            name: None,
            path: Some(path.to_string()),
            committed_at: None,
        }
    }

    /// The Package node for an import path: id `pkg:<import-path>`.
    pub fn package(import_path: &str) -> Self {
        Self {
            id: format!("{}:{import_path}", NodeKind::Package.id_prefix()),
            kind: NodeKind::Package,
            name: Some(import_path.to_string()),
            path: None,
            committed_at: None,
        }
    }

    /// The Commit node for a commit sha: id `commit:<sha>`, name the
    /// commit subject (first line of the message), `committed_at` the
    /// committer date in unix seconds.
    pub fn commit(sha: &str, subject: &str, committed_at: i64) -> Self {
        Self {
            id: format!("{}:{sha}", NodeKind::Commit.id_prefix()),
            kind: NodeKind::Commit,
            name: Some(subject.to_string()),
            path: None,
            committed_at: Some(committed_at),
        }
    }

    /// The Contributor node for an email: id `contributor:<email>` (the
    /// dedup key within this repo's Shard), name the display name. A blank
    /// or whitespace-only name is stored as `None`, not `Some("")`, so the
    /// optional field's absence is honest and consumers (the `history`
    /// response, the CLI) fall back to the email instead of a blank name.
    pub fn contributor(email: &str, name: &str) -> Self {
        let name = name.trim();
        Self {
            id: format!("{}:{email}", NodeKind::Contributor.id_prefix()),
            kind: NodeKind::Contributor,
            name: (!name.is_empty()).then(|| name.to_string()),
            path: None,
            committed_at: None,
        }
    }

    /// A Symbol declared in `path`: id `sym:<path>#<name>`. `ordinal`
    /// disambiguates same-named declarations in one file (multiple
    /// `func init()`): the first is 1 (no suffix), later ones get `~n`.
    pub fn symbol(path: &str, name: &str, ordinal: u32) -> Self {
        let prefix = NodeKind::Symbol.id_prefix();
        let id = if ordinal <= 1 {
            format!("{prefix}:{path}#{name}")
        } else {
            format!("{prefix}:{path}#{name}~{ordinal}")
        };
        Self {
            id,
            kind: NodeKind::Symbol,
            name: Some(name.to_string()),
            path: Some(path.to_string()),
            committed_at: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    pub src: String,
    pub dst: String,
    pub kind: EdgeKind,
    pub provenance: Provenance,
    /// In [0, 1]: how sure the producing pass is (ADR 0002). f64
    /// because the artifact stores REAL and the wire serves f64: an f32
    /// here would put float noise (0.8999999…) on every response.
    pub confidence: f64,
    /// Where in the source this edge was witnessed
    /// (`<path>:<line>:<col>`, 1-based; `col` is a byte offset within
    /// the line), for edges that have a site — a CALLS edge's call
    /// site. RFC 0001 §5: "locations where applicable".
    pub location: Option<String>,
}

/// The graph segment of one Shard, as produced by an indexing pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contributor_blank_name_is_none_so_the_email_can_stand_in() {
        // A real, non-blank name is kept (and surrounding whitespace trimmed).
        assert_eq!(
            Node::contributor("alice@example.com", "Alice")
                .name
                .as_deref(),
            Some("Alice")
        );
        assert_eq!(
            Node::contributor("bob@example.com", "  Bob  ")
                .name
                .as_deref(),
            Some("Bob")
        );
        // A blank or whitespace-only name becomes None, not Some("") — so
        // the `history` response omits it and the CLI falls back to email
        // rather than printing a blank author.
        assert_eq!(Node::contributor("x@example.com", "").name, None);
        assert_eq!(Node::contributor("y@example.com", "   ").name, None);
    }
}

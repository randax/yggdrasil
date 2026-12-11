use std::collections::HashSet;

use yg_shard::{Edge, EdgeKind, Graph, HistoryFacts, Node, NodeKind, Provenance};

use super::facts::commit_order;

/// Build every Commit and Contributor and every unfiltered TOUCHES edge.
/// The newest commit by committer date (then ascending sha) supplies a
/// Contributor's display name, independently of git traversal order.
/// Projection onto the current tree happens only in `merge_history`.
pub(crate) fn graph_from_facts(facts: &HistoryFacts) -> Graph {
    let mut graph = Graph::default();
    let mut commits: Vec<_> = facts.commits.iter().collect();
    commits.sort_unstable_by(|a, b| commit_order(a, b));
    let mut seen_contributors = HashSet::new();
    for commit in commits {
        let node = Node::commit(commit.sha.as_str(), &commit.subject, commit.committed_at);
        let commit_id = node.id.clone();
        graph.nodes.push(node);

        // Empty email cannot key an addressable Contributor; still keep
        // the commit and every touched path.
        let email = commit.author_email.trim();
        if !email.is_empty() {
            let contributor = Node::contributor(email, &commit.author_name);
            let contributor_id = contributor.id.clone();
            if seen_contributors.insert(email) {
                graph.nodes.push(contributor);
            }
            graph.edges.push(Edge {
                src: contributor_id,
                dst: commit_id.clone(),
                kind: EdgeKind::Authored,
                provenance: Provenance::Extracted,
                confidence: 1.0,
                location: None,
            });
        }
        let mut paths: Vec<_> = commit.paths.iter().filter(|p| !p.is_empty()).collect();
        paths.sort_unstable();
        for path in paths {
            graph.edges.push(Edge {
                src: commit_id.clone(),
                dst: Node::file(path).id,
                kind: EdgeKind::Touches,
                provenance: Provenance::Extracted,
                confidence: 1.0,
                location: None,
            });
        }
    }
    graph
}

/// Fold an extracted [`super::extract_history`] graph into the syntactic `graph`,
/// keeping only TOUCHES edges that reach a File node the syntactic pass
/// actually minted. The syntactic graph's File nodes are ground truth for
/// what the current tree holds, so this one rule drops every TOUCHES the
/// read path would choke on — a since-deleted file, a path skipped as
/// non-UTF-8, a submodule gitlink — without the history walk needing to
/// know why. Commit and Contributor nodes and AUTHORED edges always carry
/// over: full history is ingested even for commits that touch nothing in
/// the current tree.
pub(crate) fn merge_history(graph: &mut Graph, history: Graph) {
    let file_ids: HashSet<&str> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::File)
        .map(|n| n.id.as_str())
        .collect();
    let kept_edges: Vec<Edge> = history
        .edges
        .into_iter()
        .filter(|e| e.kind != EdgeKind::Touches || file_ids.contains(e.dst.as_str()))
        .collect();
    drop(file_ids);
    graph.nodes.extend(history.nodes);
    graph.edges.extend(kept_edges);
}

#[cfg(test)]
mod projection_tests {
    use super::*;

    /// Folding history into the syntactic graph keeps a TOUCHES only when
    /// the syntactic pass minted a File node for its target — a since-
    /// deleted (or otherwise skipped) path is pruned so the read path never
    /// meets an edge to an absent node. Commit/Contributor nodes and
    /// AUTHORED edges always carry over (full history is ingested).
    #[test]
    fn merge_history_prunes_touches_to_files_the_syntactic_graph_lacks() {
        let mut graph = Graph::default();
        graph.nodes.push(Node::file("foo.go"));

        let mut history = Graph::default();
        history.nodes.push(Node::commit("abc123", "edit", 1_000));
        history
            .nodes
            .push(Node::contributor("alice@example.com", "Alice"));
        history.edges.push(Edge {
            src: "contributor:alice@example.com".into(),
            dst: "commit:abc123".into(),
            kind: EdgeKind::Authored,
            provenance: Provenance::Extracted,
            confidence: 1.0,
            location: None,
        });
        // The commit touched foo.go (a current File) and scratch.txt (none).
        for path in ["foo.go", "scratch.txt"] {
            history.edges.push(Edge {
                src: "commit:abc123".into(),
                dst: format!("file:{path}"),
                kind: EdgeKind::Touches,
                provenance: Provenance::Extracted,
                confidence: 1.0,
                location: None,
            });
        }

        merge_history(&mut graph, history);

        assert!(graph.nodes.iter().any(|n| n.id == "commit:abc123"));
        assert!(
            graph
                .nodes
                .iter()
                .any(|n| n.id == "contributor:alice@example.com")
        );
        assert_eq!(
            graph
                .edges
                .iter()
                .filter(|e| e.kind == EdgeKind::Authored)
                .count(),
            1,
            "AUTHORED always carries over"
        );
        let touched: Vec<&str> = graph
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Touches)
            .map(|e| e.dst.as_str())
            .collect();
        assert_eq!(
            touched,
            ["file:foo.go"],
            "the absent file's TOUCHES is pruned"
        );
    }
}

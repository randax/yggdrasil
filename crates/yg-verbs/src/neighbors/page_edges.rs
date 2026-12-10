//! Page-edge assembly: the edges that join one page to the traversal so far.

use std::collections::HashMap;

use anyhow::Context;

use super::edges::{EdgeMemo, RawEdge};
use super::{Direction, GraphEdge};
use crate::{MAX_NEIGHBORS_EDGES_PER_PAGE, VerbId};

/// One page's joining edges.
pub(super) struct PageEdges {
    pub(super) edges: Vec<GraphEdge>,
    /// Whether a per-node or per-page cap was hit while assembling them.
    /// Conservative: a per-node cap may only have dropped edges that would
    /// not have joined this page.
    pub(super) truncated: bool,
}

/// Every kind-filtered edge joining a page node to anything earlier in the
/// traversal (origin, earlier pages, or earlier in this page), regardless
/// of orientation — the direction filter constrains which edges the
/// traversal *crosses*, not which edges of the reached subgraph are
/// reported; an induced subgraph with its back-edges hidden would silently
/// lie about connectivity. A self-loop's "other end" is the node itself,
/// earlier than nothing: it belongs to its own node's page (the origin's to
/// the first page, via `origin_on_page`). A self-loop sits on both of a
/// node's sides, so the origin's are read from the traversal's `direction`
/// alone: a hub's unrequested side is never loaded.
pub(super) fn page_edges(
    id: &VerbId,
    memo: &mut EdgeMemo,
    rank: &HashMap<String, usize>,
    page: &[(u32, String, String)],
    origin_on_page: Option<&str>,
    direction: Direction,
) -> anyhow::Result<PageEdges> {
    let mut truncated = false;
    let mut edges = Vec::new();
    let mut push_edge = |edge: &RawEdge| -> anyhow::Result<bool> {
        if edges.len() == MAX_NEIGHBORS_EDGES_PER_PAGE {
            return Ok(false);
        }
        let src = VerbId::parse(&id.qualify(&edge.src))
            .map_err(|error| anyhow::anyhow!("invalid stored edge source: {error}"))?;
        let dst = VerbId::parse(&id.qualify(&edge.dst))
            .map_err(|error| anyhow::anyhow!("invalid stored edge destination: {error}"))?;
        let kind = yg_shard::EdgeKind::parse(&edge.kind)
            .with_context(|| format!("the edge has unknown kind {:?}", edge.kind))?;
        let provenance = yg_shard::Provenance::parse(&edge.provenance)
            .with_context(|| format!("the edge has unknown provenance {:?}", edge.provenance))?;
        edges.push(GraphEdge {
            src,
            dst,
            kind,
            provenance,
            confidence: edge.confidence,
            location: edge.location.clone(),
        });
        Ok(true)
    };
    if let Some(local) = origin_on_page {
        let incident = memo.edges_of(local, direction)?;
        truncated |= incident.truncated;
        for edge in incident.edges {
            if edge.src == edge.dst && !push_edge(edge)? {
                truncated = true;
                break;
            }
        }
    }
    'page_nodes: for (_, _, local) in page {
        let my_rank = rank[local];
        let incident = memo.edges_of(local, Direction::Both)?;
        truncated |= incident.truncated;
        for edge in incident.edges {
            let qualifies = edge.src == edge.dst
                || rank
                    .get(edge.other_end(local))
                    .is_some_and(|&far_rank| far_rank < my_rank);
            if qualifies && !push_edge(edge)? {
                truncated = true;
                break 'page_nodes;
            }
        }
    }
    Ok(PageEdges { edges, truncated })
}

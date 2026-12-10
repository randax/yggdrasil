//! Page assembly: which of the window's nodes one page holds, and the edges
//! that join them to the traversal so far.

use std::borrow::Cow;
use std::collections::HashMap;

use anyhow::Context;

use super::edges::{EdgeMemo, Incident, RawEdge, sort_in_response_order};
use super::traversal::Reached;
use super::{Direction, GraphEdge};
use crate::{MAX_NEIGHBORS_EDGES_PER_PAGE, VerbId};

/// One assembled page: a prefix of the window's nodes and their edges.
pub(super) struct AssembledPage {
    /// How many of the window's nodes the page holds.
    pub(super) nodes: usize,
    pub(super) edges: Vec<GraphEdge>,
    /// Whether a per-node cap was hit while reading the page's nodes.
    /// Conservative: the cap may only have dropped edges that would not
    /// have joined this page.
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
///
/// The page takes whole window nodes, each with all its joining edges, and
/// ends before the node that would carry it past
/// [`MAX_NEIGHBORS_EDGES_PER_PAGE`] (it always takes at least one). Which
/// edges a node brings never depends on the page it lands on, so `limit`
/// only splits one traversal into pages.
pub(super) fn assemble_page(
    id: &VerbId,
    memo: &mut EdgeMemo,
    reached: &HashMap<String, Reached>,
    window: &[(u32, String, String)],
    origin_on_page: Option<&str>,
    direction: Direction,
) -> anyhow::Result<AssembledPage> {
    let mut truncated = false;
    let mut edges = Vec::new();
    if let Some(local) = origin_on_page {
        let incident = memo.edges_of(local, direction)?;
        truncated |= incident.truncated;
        for edge in incident
            .edges
            .into_iter()
            .filter(|edge| edge.src == edge.dst)
        {
            edges.push(graph_edge(id, edge)?);
        }
    }
    let mut nodes = 0;
    for (_, _, local) in window {
        let joining = joining_edges(memo, reached, local)?;
        if nodes > 0 && edges.len() + joining.edges.len() > MAX_NEIGHBORS_EDGES_PER_PAGE {
            break;
        }
        truncated |= joining.truncated;
        for edge in &joining.edges {
            edges.push(graph_edge(id, edge)?);
        }
        nodes += 1;
    }
    Ok(AssembledPage {
        nodes,
        edges,
        truncated,
    })
}

/// The edges `local` brings to its page: those whose other end the
/// traversal ranked earlier, its self-loops, and always the edge discovery
/// reached it by — even when `local`'s own capped incident list missed it.
fn joining_edges<'a>(
    memo: &'a EdgeMemo,
    reached: &'a HashMap<String, Reached>,
    local: &str,
) -> anyhow::Result<Incident<Cow<'a, RawEdge>>> {
    let me = &reached[local];
    let mut joining = memo.kept_edges_of(local, |edge| {
        edge.src == edge.dst
            || reached
                .get(edge.other_end(local))
                .is_some_and(|far| far.rank < me.rank)
    })?;
    if let Some(via) = me.via
        && !joining.edges.iter().any(|edge| edge.rowid == via)
    {
        joining.edges.push(Cow::Owned(memo.edge(via)?));
        sort_in_response_order(&mut joining.edges);
    }
    Ok(joining)
}

/// A stored edge in response form: endpoints qualified to external ids.
fn graph_edge(id: &VerbId, edge: &RawEdge) -> anyhow::Result<GraphEdge> {
    let src = VerbId::parse(&id.qualify(&edge.src))
        .map_err(|error| anyhow::anyhow!("invalid stored edge source: {error}"))?;
    let dst = VerbId::parse(&id.qualify(&edge.dst))
        .map_err(|error| anyhow::anyhow!("invalid stored edge destination: {error}"))?;
    let kind = yg_shard::EdgeKind::parse(&edge.kind)
        .with_context(|| format!("the edge has unknown kind {:?}", edge.kind))?;
    let provenance = yg_shard::Provenance::parse(&edge.provenance)
        .with_context(|| format!("the edge has unknown provenance {:?}", edge.provenance))?;
    Ok(GraphEdge {
        src,
        dst,
        kind,
        provenance,
        confidence: edge.confidence,
        location: edge.location.clone(),
    })
}

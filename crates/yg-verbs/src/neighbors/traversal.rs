//! Breadth-first discovery: which nodes a traversal reaches, in page order.

use std::collections::HashMap;

use super::NeighborsOptions;
use super::edges::{EdgeMemo, RawEdge};
use crate::{MAX_TRAVERSAL_EDGES, VerbId};

/// The nodes one traversal reached, as far as the requested page needs.
pub(super) struct Discovery {
    /// Reached nodes in `(depth, external id)` order, origin excluded:
    /// `(depth, external, local)`.
    pub(super) order: Vec<(u32, String, String)>,
    /// How the traversal reached each node, by local id.
    pub(super) reached: HashMap<String, Reached>,
    /// Whether a per-node cap or the traversal budget omitted edges.
    pub(super) truncated: bool,
    /// Whether discovery stopped at [`MAX_TRAVERSAL_EDGES`].
    pub(super) budget_exhausted: bool,
    /// Where the requested page starts in `order`.
    pub(super) start: usize,
}

/// How the traversal reached one node.
pub(super) struct Reached {
    /// The node's position in traversal order; the origin holds 0.
    pub(super) rank: usize,
    /// The first edge discovery crossed to reach it (`None` for the
    /// origin): it joins the node to an earlier one, so the node is never
    /// returned without an edge, even when its own incident list is capped.
    pub(super) via: Option<RawEdge>,
}

/// Breadth-first over the filtered edges from `local`, recomputed per page:
/// the Shard is immutable, so the traversal is deterministic and a page is
/// just a window into it. Each node's incident edges are queried at most
/// once per request (the memo also serves page assembly); levels past
/// the page's window are never expanded — deeper nodes can only sort after
/// it.
pub(super) fn discover(
    id: &VerbId,
    local: &str,
    options: &NeighborsOptions,
    memo: &mut EdgeMemo,
) -> anyhow::Result<Discovery> {
    let mut truncated = false;
    let mut order: Vec<(u32, String, String)> = Vec::new(); // (depth, external, local)
    let mut reached = HashMap::from([(local.to_string(), Reached { rank: 0, via: None })]);
    let mut frontier: Vec<String> = vec![local.to_string()];
    let mut edges_examined = 0;
    let mut traversal_budget_exhausted = false;
    for depth in 1..=options.depth {
        let mut discovered: Vec<(String, String)> = Vec::new(); // (external, local)
        for near in &frontier {
            let incident = memo.edges_of(near, options.direction)?;
            truncated |= incident.truncated;
            for edge in incident.edges {
                if edges_examined == MAX_TRAVERSAL_EDGES {
                    traversal_budget_exhausted = true;
                    break;
                }
                edges_examined += 1;
                let far = edge.other_end(near);
                if !reached.contains_key(far) {
                    let via = Some(edge.clone());
                    // Placeholder rank, set below once the level is sorted.
                    let rank = usize::MAX;
                    reached.insert(far.to_string(), Reached { rank, via });
                    discovered.push((id.qualify(far), far.to_string()));
                }
            }
            if traversal_budget_exhausted {
                break;
            }
        }
        // Sorted by *external* id — the order the cursor's binary search
        // runs over; local-id order need not coincide for future kinds.
        discovered.sort_unstable();
        for (external, far) in &discovered {
            let position = order.len() + 1; // origin holds 0
            reached.get_mut(far).expect("just inserted").rank = position;
            order.push((depth, external.clone(), far.clone()));
        }
        frontier = discovered.into_iter().map(|(_, local)| local).collect();
        if traversal_budget_exhausted {
            truncated = true;
            break;
        }
        if frontier.is_empty() {
            break;
        }
        if order.len() > window_start(&order, options.after.as_ref()) + options.limit {
            // The window is already full and overflowing: the page's
            // `next` sees more-than-a-page either way, and deeper levels
            // only append after the window.
            break;
        }
    }
    let start = window_start(&order, options.after.as_ref());
    Ok(Discovery {
        order,
        reached,
        truncated,
        budget_exhausted: traversal_budget_exhausted,
        start,
    })
}

/// Where the page window starts in `order`: just after the cursor position.
/// A position that isn't in the traversal (a cursor replayed with different
/// filters, say) degrades gracefully: the search's insertion point resumes
/// at the next position in order.
fn window_start(order: &[(u32, String, String)], after: Option<&(u32, String)>) -> usize {
    match after {
        Some((depth, external)) => order
            .binary_search_by(|(d, ext, _)| (d, ext.as_str()).cmp(&(depth, external.as_str())))
            .map(|i| i + 1)
            .unwrap_or_else(|i| i),
        None => 0,
    }
}

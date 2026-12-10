//! The neighbors Verb: one page of a node's subgraph, from discovery to
//! hydrated nodes and joining edges.

mod edges;
mod options;
mod page;
mod traversal;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use yg_shard::graph_schema::{NODE_ID, NODE_KIND, NODE_NAME, NODE_PATH, NODES};

use crate::{NodeView, ResponseNodeKind, VerbId};

use edges::EdgeMemo;
pub use options::{Direction, NeighborsOptions};
use page::assemble_page;
use traversal::discover;

/// An edge as Verb responses carry it: endpoints in external form, plus
/// how the edge was derived and how sure the deriving pass was.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphEdge {
    pub src: VerbId,
    pub dst: VerbId,
    pub kind: yg_shard::EdgeKind,
    pub provenance: yg_shard::Provenance,
    pub confidence: f64,
    /// Where the edge was witnessed (`<path>:<line>:<col>`,
    /// repo-relative, 1-based; `col` is a byte offset within the line),
    /// for edges that have a site — a CALLS edge's call site.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// One page of the `neighbors` Verb's answer: the next slice of the
/// origin's subgraph (RFC 0001 §7) in traversal order, plus edges joining
/// this page to the subgraph already returned. Unless [`Self::truncated`]
/// is true, the pages of one traversal union to the full induced subgraph,
/// each edge exactly once.
///
/// `next` is the resume position — `(depth, external id)` of the last
/// node here — for the caller to wrap into its opaque cursor; `None`
/// means the traversal is exhausted.
#[derive(Debug, Serialize)]
pub struct NeighborsPage {
    pub nodes: Vec<NodeView>,
    pub edges: Vec<GraphEdge>,
    /// Whether this page is incomplete because a cap omitted edges or discovery-time nodes;
    /// callers must OR this flag across pages.
    pub truncated: bool,
    /// Whether discovery stopped at [`crate::MAX_TRAVERSAL_EDGES`], so
    /// nodes past the last one reached may be missing. Set on every page
    /// whose read reached the cut, the final page always included: a page
    /// whose window filled before then can't know, so callers must OR this
    /// flag across pages too.
    pub traversal_budget_exhausted: bool,
    #[serde(skip)]
    pub next: Option<(u32, String)>,
}

/// The `neighbors` Verb: one page of the origin's subgraph within
/// `options.depth` hops, or `None` when the Shard holds no such origin.
///
/// The traversal is breadth-first following only edges that pass the
/// direction and kind filters, with nodes ordered by `(depth, id)` — a
/// total, Shard-stable order, so a cursor resumed against the same
/// revision sees exactly the pages a single uninterrupted read would
/// have. Each edge belongs to the page of its later-ordered endpoint:
/// every edge of the induced subgraph arrives exactly once unless the
/// returned page carries its truncation marker.
pub fn neighbors(
    conn: &rusqlite::Connection,
    id: &VerbId,
    options: &NeighborsOptions,
) -> anyhow::Result<Option<NeighborsPage>> {
    let empty = NeighborsPage {
        nodes: vec![],
        edges: vec![],
        truncated: false,
        traversal_budget_exhausted: false,
        next: None,
    };
    let Some(local) = &id.local else {
        // The Repo node exists (see `node`), and M0 Shards hold no
        // repo-level edges: an empty subgraph, not a missing origin.
        return Ok(Some(empty));
    };
    let origin_exists: bool = conn
        .query_row(
            &format!("SELECT count(*) FROM {NODES} WHERE {NODE_ID} = ?1"),
            [local],
            |row| row.get::<_, i64>(0).map(|n| n > 0),
        )
        .context("looking up the origin node")?;
    if !origin_exists {
        return Ok(None);
    }

    let mut memo = EdgeMemo::new(conn, options.edge_kinds.as_deref());
    let discovery = discover(id, local, options, &mut memo)?;
    let order = &discovery.order;
    let start = discovery.start;
    let window = &order[start.min(order.len())..(start + options.limit).min(order.len())];

    // Edge assembly reads at most one capped incident list per window node,
    // whether or not discovery ran out of budget: a node returned without
    // the edges that join it is useless to the caller.
    let assembled = assemble_page(
        id,
        &mut memo,
        &discovery.reached,
        window,
        (start == 0).then_some(local.as_str()),
        options.direction,
    )?;
    let page = &window[..assembled.nodes];
    let next = if start + page.len() < order.len() {
        page.last()
            .map(|(depth, external, _)| (*depth, external.clone()))
    } else {
        None
    };
    let truncated = discovery.truncated || assembled.truncated;
    let edges = assembled.edges;

    let nodes = node_views(conn, page)?;
    Ok(Some(NeighborsPage {
        nodes,
        edges,
        truncated,
        traversal_budget_exhausted: discovery.budget_exhausted,
        next,
    }))
}

/// One page's nodes, hydrated in one batched query and returned in page
/// order. A page id the Shard's nodes table doesn't hold means an edge
/// points at a node that doesn't exist — fail loudly, naming it.
fn node_views(
    conn: &rusqlite::Connection,
    page: &[(u32, String, String)],
) -> anyhow::Result<Vec<NodeView>> {
    if page.is_empty() {
        return Ok(vec![]);
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT {NODE_ID}, {NODE_KIND}, {NODE_NAME}, {NODE_PATH} FROM {NODES} \
         WHERE {NODE_ID} IN ({})",
        vec!["?"; page.len()].join(", ")
    ))?;
    let rows = stmt
        .query_map(
            rusqlite::params_from_iter(page.iter().map(|(_, _, local)| local)),
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ),
                ))
            },
        )?
        .collect::<Result<std::collections::HashMap<_, _>, _>>()
        .context("reading the page's nodes")?;
    page.iter()
        .map(|(_, external, local)| {
            let (kind, name, path) = rows.get(local).with_context(|| {
                format!("the Shard has an edge to {local} but no such node; refusing to serve an inconsistent graph")
            })?;
            let id = VerbId::parse(external)
                .map_err(|error| anyhow::anyhow!("invalid traversed node id: {error}"))?;
            let kind = ResponseNodeKind::parse(kind)
                .with_context(|| format!("the node has unknown kind {kind:?}"))?;
            Ok(NodeView {
                id,
                kind,
                name: name.clone(),
                path: path.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        EdgeKind, MAX_NEIGHBORS_EDGES_PER_NODE, MAX_NEIGHBORS_EDGES_PER_PAGE, MAX_NEIGHBORS_LIMIT,
        MAX_TRAVERSAL_EDGES,
    };
    use yg_shard::graph_schema::{
        EDGE_CONFIDENCE, EDGE_DST, EDGE_KIND, EDGE_LOCATION, EDGE_PROVENANCE, EDGE_SRC, EDGES,
        NODE_COMMITTED_AT,
    };

    fn graph_connection(node_count: usize, complete_graph: bool) -> rusqlite::Connection {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE {NODES} (
                 {NODE_ID} TEXT PRIMARY KEY,
                 {NODE_KIND} TEXT NOT NULL,
                 {NODE_NAME} TEXT,
                 {NODE_PATH} TEXT,
                 {NODE_COMMITTED_AT} INTEGER
             );
             CREATE TABLE {EDGES} (
                 {EDGE_SRC} TEXT NOT NULL,
                 {EDGE_DST} TEXT NOT NULL,
                 {EDGE_KIND} TEXT NOT NULL,
                 {EDGE_PROVENANCE} TEXT NOT NULL,
                 {EDGE_CONFIDENCE} REAL NOT NULL,
                 {EDGE_LOCATION} TEXT
             );
             CREATE INDEX edges_src ON {EDGES} ({EDGE_SRC});
             CREATE INDEX edges_dst ON {EDGES} ({EDGE_DST});"
        ))
        .unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut insert_node = tx
                .prepare(&format!(
                    "INSERT INTO {NODES} ({NODE_ID}, {NODE_KIND}, {NODE_NAME}, {NODE_PATH}, \
                     {NODE_COMMITTED_AT}) VALUES (?1, ?2, ?3, ?4, NULL)"
                ))
                .unwrap();
            insert_node
                .execute(rusqlite::params![
                    "file:hub.rs",
                    "File",
                    Option::<String>::None,
                    "hub.rs"
                ])
                .unwrap();
            for ordinal in 1..node_count {
                insert_node
                    .execute(rusqlite::params![
                        format!("sym:hub.rs#leaf{ordinal:04}"),
                        "Symbol",
                        format!("leaf{ordinal:04}"),
                        "hub.rs"
                    ])
                    .unwrap();
            }

            let mut insert_edge = tx
                .prepare(&format!(
                    "INSERT INTO {EDGES} ({EDGE_SRC}, {EDGE_DST}, {EDGE_KIND}, {EDGE_PROVENANCE}, \
                     {EDGE_CONFIDENCE}, {EDGE_LOCATION}) VALUES (?1, ?2, 'DEFINES', \
                     'syntactic', 1.0, NULL)"
                ))
                .unwrap();
            if complete_graph {
                for left in 0..node_count {
                    let src = if left == 0 {
                        "file:hub.rs".to_string()
                    } else {
                        format!("sym:hub.rs#leaf{left:04}")
                    };
                    for right in left + 1..node_count {
                        let dst = format!("sym:hub.rs#leaf{right:04}");
                        insert_edge.execute(rusqlite::params![src, dst]).unwrap();
                    }
                }
            } else {
                for right in 1..node_count {
                    let dst = format!("sym:hub.rs#leaf{right:04}");
                    insert_edge
                        .execute(rusqlite::params!["file:hub.rs", dst])
                        .unwrap();
                }
            }
        }
        tx.commit().unwrap();
        conn
    }

    fn hub_id() -> VerbId {
        VerbId::parse("file:github.com/acme/widgets:hub.rs").unwrap()
    }

    fn insert_symbol(conn: &rusqlite::Connection, local: &str) {
        conn.execute(
            &format!(
                "INSERT INTO {NODES} ({NODE_ID}, {NODE_KIND}, {NODE_NAME}, {NODE_PATH}, \
                 {NODE_COMMITTED_AT}) VALUES (?1, 'Symbol', ?1, 'hub.rs', NULL)"
            ),
            [local],
        )
        .unwrap();
    }

    fn insert_calls(conn: &rusqlite::Connection, src: &str, dst: &str) {
        conn.execute(
            &format!(
                "INSERT INTO {EDGES} ({EDGE_SRC}, {EDGE_DST}, {EDGE_KIND}, {EDGE_PROVENANCE}, \
                 {EDGE_CONFIDENCE}, {EDGE_LOCATION}) VALUES (?1, ?2, 'CALLS', \
                 'syntactic', 1.0, NULL)"
            ),
            [src, dst],
        )
        .unwrap();
    }

    /// The hub (`file:hub.rs`) with more edges than the per-node cap on its
    /// `wide` side, stored first so they own the lowest rowids, and 12 on
    /// the other.
    fn lopsided_hub(wide: Direction) -> rusqlite::Connection {
        let conn = graph_connection(1, false);
        let wide_out = match wide {
            Direction::Out => true,
            Direction::In => false,
            Direction::Both => panic!("a lopsided hub has one wide side"),
        };
        let link = |far: &str, out: bool| {
            insert_symbol(&conn, far);
            if out {
                insert_calls(&conn, "file:hub.rs", far);
            } else {
                insert_calls(&conn, far, "file:hub.rs");
            }
        };
        for ordinal in 0..MAX_NEIGHBORS_EDGES_PER_NODE + 5 {
            link(&format!("sym:hub.rs#wide{ordinal:04}"), wide_out);
        }
        for ordinal in 0..12 {
            link(&format!("sym:hub.rs#narrow{ordinal:02}"), !wide_out);
        }
        conn
    }

    fn node_ids(page: &NeighborsPage) -> Vec<String> {
        page.nodes.iter().map(|node| node.id.to_string()).collect()
    }

    /// A tree under the hub (`file:hub.rs`): each node at depth `d` calls
    /// `fanouts[d]` children of its own. Expanding its second level exhausts
    /// [`MAX_TRAVERSAL_EDGES`] partway through, so a depth-3 traversal
    /// returns some depth-3 nodes and then stops.
    fn hub_tree(fanouts: [usize; 3]) -> rusqlite::Connection {
        let [first, second, third] = fanouts;
        let before_third = first + first * (second + 1);
        assert!(before_third < MAX_TRAVERSAL_EDGES);
        assert!(before_third + first * second * (third + 1) > MAX_TRAVERSAL_EDGES);
        let mut conn = graph_connection(1, false);
        let tx = conn.transaction().unwrap();
        // (node, the prefix its children's ids extend)
        let mut level = vec![("file:hub.rs".to_string(), "sym:hub.rs#n".to_string())];
        for fanout in fanouts {
            let mut next = Vec::new();
            for (parent, prefix) in &level {
                for child in 0..fanout {
                    let id = format!("{prefix}{child:02}");
                    insert_symbol(&tx, &id);
                    insert_calls(&tx, parent, &id);
                    next.push((id.clone(), format!("{id}.")));
                }
            }
            level = next;
        }
        tx.commit().unwrap();
        conn
    }

    /// How deep in [`hub_tree`] a node id sits.
    fn tree_depth(id: &str) -> usize {
        id.rsplit('#').next().unwrap().matches('.').count() + 1
    }

    /// Every page of one traversal, read by following each page's `next`.
    fn drain(conn: &rusqlite::Connection, options: &NeighborsOptions) -> Vec<NeighborsPage> {
        let mut pages = Vec::new();
        let mut after = None;
        loop {
            let page = neighbors(
                conn,
                &hub_id(),
                &NeighborsOptions {
                    after,
                    ..options.clone()
                },
            )
            .unwrap()
            .unwrap();
            after = page.next.clone();
            pages.push(page);
            if after.is_none() {
                return pages;
            }
        }
    }

    /// The concatenated pages of one traversal: node ids, then edges.
    fn concatenated(pages: &[NeighborsPage]) -> (Vec<String>, Vec<String>) {
        let nodes = pages.iter().flat_map(node_ids).collect();
        let edges = pages
            .iter()
            .flat_map(|page| &page.edges)
            .map(|edge| {
                format!(
                    "{} -{}-> {} @{:?}",
                    edge.src,
                    edge.kind.as_str(),
                    edge.dst,
                    edge.location
                )
            })
            .collect();
        (nodes, edges)
    }

    #[test]
    fn a_node_whose_own_edges_are_capped_keeps_the_edge_that_reached_it() {
        let conn = graph_connection(1, false);
        let popular = "sym:hub.rs#popular";
        insert_symbol(&conn, popular);
        for fan in 0..=MAX_NEIGHBORS_EDGES_PER_NODE {
            let fan_id = format!("sym:hub.rs#fan{fan:04}");
            insert_symbol(&conn, &fan_id);
            insert_calls(&conn, &fan_id, popular);
        }
        // Stored last, so the popular node's capped in-side drops it.
        insert_calls(&conn, "file:hub.rs", popular);
        let page = neighbors(
            &conn,
            &hub_id(),
            &NeighborsOptions {
                direction: Direction::Out,
                ..NeighborsOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            node_ids(&page),
            ["sym:github.com/acme/widgets:hub.rs#popular"]
        );
        assert_eq!(page.edges.len(), 1);
        assert_eq!(page.edges[0].src, hub_id());
        assert!(page.truncated, "the popular node's in-side was capped");
    }

    #[test]
    fn page_size_only_splits_one_stable_traversal() {
        let complete = graph_connection(143, true);
        let tree = hub_tree([30, 30, 20]);
        for (conn, depth) in [(&complete, 1), (&tree, 3)] {
            let read = |limit| {
                concatenated(&drain(
                    conn,
                    &NeighborsOptions {
                        depth,
                        limit,
                        ..NeighborsOptions::default()
                    },
                ))
            };
            let (small_nodes, small_edges) = read(100);
            let (large_nodes, large_edges) = read(MAX_NEIGHBORS_LIMIT);
            assert_eq!(small_nodes, large_nodes, "depth {depth}: nodes");
            assert_eq!(small_edges, large_edges, "depth {depth}: edges");
        }
    }

    #[test]
    fn deep_hub_traversal_past_the_budget_returns_an_edge_for_every_node() {
        let conn = hub_tree([30, 30, 20]);
        let pages = drain(
            &conn,
            &NeighborsOptions {
                depth: 3,
                limit: MAX_NEIGHBORS_LIMIT,
                ..NeighborsOptions::default()
            },
        );

        assert!(pages.len() > 1, "the reached tree spans several pages");
        assert!(
            pages
                .iter()
                .flat_map(node_ids)
                .any(|id| tree_depth(&id) == 3),
            "the budget runs out among depth-3 nodes"
        );
        for page in &pages {
            for node in &page.nodes {
                assert!(
                    page.edges
                        .iter()
                        .any(|edge| edge.src == node.id || edge.dst == node.id),
                    "{} is returned without an edge joining it",
                    node.id
                );
            }
        }
        let last = pages.last().unwrap();
        assert!(last.truncated);
        assert!(last.traversal_budget_exhausted, "the cut is stated");
    }

    /// Reading a lopsided hub's narrow side returns every narrow neighbor,
    /// each joined by its edge to the hub, with nothing marked missing.
    fn assert_narrow_side_is_complete(direction: Direction) {
        let (wide, hub_end): (_, fn(&GraphEdge) -> &VerbId) = match direction {
            Direction::In => (Direction::Out, |edge| &edge.dst),
            Direction::Out => (Direction::In, |edge| &edge.src),
            Direction::Both => panic!("a narrow side is one direction"),
        };
        let conn = lopsided_hub(wide);
        let page = neighbors(
            &conn,
            &hub_id(),
            &NeighborsOptions {
                direction,
                limit: MAX_NEIGHBORS_LIMIT,
                ..NeighborsOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        let expected: Vec<String> = (0..12)
            .map(|n| format!("sym:github.com/acme/widgets:hub.rs#narrow{n:02}"))
            .collect();
        assert_eq!(node_ids(&page), expected);
        assert_eq!(page.edges.len(), 12);
        assert!(page.edges.iter().all(|edge| *hub_end(edge) == hub_id()));
        assert!(!page.truncated);
        assert!(!page.traversal_budget_exhausted);
    }

    #[test]
    fn inbound_traversal_returns_every_caller_of_a_hub_with_capped_out_degree() {
        assert_narrow_side_is_complete(Direction::In);
    }

    #[test]
    fn outbound_traversal_returns_every_callee_of_a_hub_with_capped_in_degree() {
        assert_narrow_side_is_complete(Direction::Out);
    }

    #[test]
    fn both_directions_keep_the_narrow_side_of_a_lopsided_hub() {
        let conn = lopsided_hub(Direction::Out);
        let page = neighbors(
            &conn,
            &hub_id(),
            &NeighborsOptions {
                limit: MAX_NEIGHBORS_LIMIT,
                ..NeighborsOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        let ids = node_ids(&page);
        let callers = ids.iter().filter(|id| id.contains("#narrow")).count();
        assert_eq!(callers, 12, "every caller survives the out-side cap");
        assert!(page.truncated, "the out side held more than the cap");
    }

    #[test]
    fn neighbors_caps_each_hub_node_and_marks_the_page_truncated() {
        let conn = graph_connection(MAX_NEIGHBORS_EDGES_PER_NODE + 2, false);
        let page = neighbors(
            &conn,
            &hub_id(),
            &NeighborsOptions {
                limit: MAX_NEIGHBORS_LIMIT,
                ..NeighborsOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        assert_eq!(page.nodes.len(), MAX_NEIGHBORS_EDGES_PER_NODE);
        assert_eq!(page.edges.len(), MAX_NEIGHBORS_EDGES_PER_NODE);
        assert!(page.truncated);
        assert_eq!(page.next, None);
    }

    #[test]
    fn neighbors_caps_matching_hub_edges_after_a_selective_kind_filter() {
        let conn = graph_connection(MAX_NEIGHBORS_EDGES_PER_NODE + 2, false);
        for ordinal in 1..=5 {
            conn.execute(
                &format!(
                    "INSERT INTO {EDGES} ({EDGE_SRC}, {EDGE_DST}, {EDGE_KIND}, {EDGE_PROVENANCE}, \
                     {EDGE_CONFIDENCE}, {EDGE_LOCATION}) VALUES (?1, ?2, 'CALLS', \
                     'syntactic', 1.0, NULL)"
                ),
                rusqlite::params!["file:hub.rs", format!("sym:hub.rs#leaf{ordinal:04}")],
            )
            .unwrap();
        }
        let page = neighbors(
            &conn,
            &hub_id(),
            &NeighborsOptions {
                edge_kinds: Some(vec!["CALLS".to_string()]),
                limit: MAX_NEIGHBORS_LIMIT,
                ..NeighborsOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        assert_eq!(page.nodes.len(), 5);
        assert_eq!(page.edges.len(), 5);
        assert!(page.edges.iter().all(|edge| edge.kind == EdgeKind::Calls));
        assert!(!page.truncated);
    }

    #[test]
    fn discovery_past_the_traversal_budget_still_joins_every_returned_node() {
        let node_count = 102;
        let degree = node_count - 1;
        let discovery_examinations = degree + degree * degree;
        let returned_edges = node_count * (node_count - 1) / 2;
        assert!(degree < MAX_NEIGHBORS_EDGES_PER_NODE);
        assert!(discovery_examinations > MAX_TRAVERSAL_EDGES);
        assert!(returned_edges < MAX_NEIGHBORS_EDGES_PER_PAGE);
        let conn = graph_connection(node_count, true);
        let page = neighbors(
            &conn,
            &hub_id(),
            &NeighborsOptions {
                depth: 2,
                limit: MAX_NEIGHBORS_LIMIT,
                ..NeighborsOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        assert_eq!(page.nodes.len(), degree);
        assert_eq!(
            page.edges.len(),
            returned_edges,
            "the whole induced subgraph"
        );
        assert_eq!(page.next, None);
        assert!(page.truncated);
    }

    #[test]
    fn a_page_ends_before_the_node_that_would_overflow_its_edge_cap() {
        let node_count = 143;
        let induced_edges = node_count * (node_count - 1) / 2;
        assert!(node_count - 1 < MAX_NEIGHBORS_EDGES_PER_NODE);
        assert!(induced_edges > MAX_NEIGHBORS_EDGES_PER_PAGE);
        let conn = graph_connection(node_count, true);
        let options = NeighborsOptions {
            limit: MAX_NEIGHBORS_LIMIT,
            ..NeighborsOptions::default()
        };
        let first = neighbors(&conn, &hub_id(), &options).unwrap().unwrap();

        assert!(first.nodes.len() < node_count - 1);
        assert!(first.edges.len() <= MAX_NEIGHBORS_EDGES_PER_PAGE);
        assert!(!first.truncated, "ending a page early omits nothing");
        assert!(first.next.is_some());
        let pages = drain(&conn, &options);
        let (nodes, edges) = concatenated(&pages);
        assert_eq!(nodes.len(), node_count - 1);
        assert_eq!(edges.len(), induced_edges);
    }
}

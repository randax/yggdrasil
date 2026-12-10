//! The neighbors Verb: one page of a node's subgraph, from discovery to
//! hydrated nodes and joining edges.

mod edges;
mod options;
mod page_edges;
mod traversal;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use yg_shard::graph_schema::{NODE_ID, NODE_KIND, NODE_NAME, NODE_PATH, NODES};

use crate::{NodeView, ResponseNodeKind, VerbId};

use edges::EdgeMemo;
pub use options::{Direction, NeighborsOptions};
use page_edges::{PageEdges, page_edges};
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
    let page = &order[start.min(order.len())..(start + options.limit).min(order.len())];
    let next = if start + options.limit < order.len() {
        page.last()
            .map(|(depth, external, _)| (*depth, external.clone()))
    } else {
        None
    };

    // Once discovery exhausts its aggregate budget, do not let edge assembly
    // recreate the same unbounded scan through uncached page nodes. The page's
    // discovered nodes remain deterministic; its truncation marker discloses
    // that their induced edges were conservatively omitted.
    let joining = if discovery.budget_exhausted {
        PageEdges {
            edges: vec![],
            truncated: false,
        }
    } else {
        page_edges(
            id,
            &mut memo,
            &discovery.rank,
            page,
            (start == 0).then_some(local.as_str()),
            options.direction,
        )?
    };
    let truncated = discovery.truncated || joining.truncated;
    let edges = joining.edges;

    let nodes = node_views(conn, page)?;
    Ok(Some(NeighborsPage {
        nodes,
        edges,
        truncated,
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
             );"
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

    /// The hub (`file:hub.rs`) with `wide` edges on one side, stored first
    /// so they own the lowest rowids, and 12 on the other.
    fn lopsided_hub(wide: Direction) -> rusqlite::Connection {
        let conn = graph_connection(1, false);
        let link = |near: &str| match wide {
            Direction::Out => insert_calls(&conn, "file:hub.rs", near),
            _ => insert_calls(&conn, near, "file:hub.rs"),
        };
        for ordinal in 0..MAX_NEIGHBORS_EDGES_PER_NODE + 5 {
            let wide_end = format!("sym:hub.rs#wide{ordinal:04}");
            insert_symbol(&conn, &wide_end);
            link(&wide_end);
        }
        for ordinal in 0..12 {
            let narrow_end = format!("sym:hub.rs#narrow{ordinal:02}");
            insert_symbol(&conn, &narrow_end);
            match wide {
                Direction::Out => insert_calls(&conn, &narrow_end, "file:hub.rs"),
                _ => insert_calls(&conn, "file:hub.rs", &narrow_end),
            }
        }
        conn
    }

    fn narrow_ids(page: &NeighborsPage) -> Vec<String> {
        page.nodes.iter().map(|node| node.id.to_string()).collect()
    }

    #[test]
    fn inbound_traversal_returns_every_caller_of_a_hub_with_capped_out_degree() {
        let conn = lopsided_hub(Direction::Out);
        let page = neighbors(
            &conn,
            &hub_id(),
            &NeighborsOptions {
                direction: Direction::In,
                limit: MAX_NEIGHBORS_LIMIT,
                ..NeighborsOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        let expected: Vec<String> = (0..12)
            .map(|n| format!("sym:github.com/acme/widgets:hub.rs#narrow{n:02}"))
            .collect();
        assert_eq!(narrow_ids(&page), expected);
        assert_eq!(page.edges.len(), 12);
        assert!(page.edges.iter().all(|edge| edge.dst == hub_id()));
        assert!(!page.truncated);
    }

    #[test]
    fn outbound_traversal_returns_every_callee_of_a_hub_with_capped_in_degree() {
        let conn = lopsided_hub(Direction::In);
        let page = neighbors(
            &conn,
            &hub_id(),
            &NeighborsOptions {
                direction: Direction::Out,
                limit: MAX_NEIGHBORS_LIMIT,
                ..NeighborsOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        let expected: Vec<String> = (0..12)
            .map(|n| format!("sym:github.com/acme/widgets:hub.rs#narrow{n:02}"))
            .collect();
        assert_eq!(narrow_ids(&page), expected);
        assert_eq!(page.edges.len(), 12);
        assert!(page.edges.iter().all(|edge| edge.src == hub_id()));
        assert!(!page.truncated);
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

        let ids = narrow_ids(&page);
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
    fn neighbors_caps_aggregate_edges_examined_during_discovery() {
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
        assert!(page.edges.is_empty());
        assert_eq!(page.next, None);
        assert!(page.truncated);
    }

    #[test]
    fn neighbors_caps_total_page_edges_below_every_node_degree_cap() {
        let node_count = 143;
        assert!(node_count - 1 < MAX_NEIGHBORS_EDGES_PER_NODE);
        assert!(node_count * (node_count - 1) / 2 > MAX_NEIGHBORS_EDGES_PER_PAGE);
        let conn = graph_connection(node_count, true);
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

        assert_eq!(page.nodes.len(), node_count - 1);
        assert_eq!(page.edges.len(), MAX_NEIGHBORS_EDGES_PER_PAGE);
        assert!(page.truncated);
        assert_eq!(page.next, None);
    }
}

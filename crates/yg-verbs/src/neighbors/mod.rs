//! The neighbors Verb, including traversal and page assembly.

mod edges;
mod options;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use yg_shard::graph_schema::{NODE_ID, NODE_KIND, NODE_NAME, NODE_PATH, NODES};

use crate::{
    MAX_NEIGHBORS_EDGES_PER_PAGE, MAX_TRAVERSAL_EDGES, NodeView, ResponseNodeKind, VerbId,
};

use edges::{EdgeMemo, RawEdge};
pub use options::{Direction, NeighborsOptions};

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

    // Breadth-first over the filtered edges, recomputed per page: the
    // Shard is immutable, so the traversal is deterministic and a page
    // is just a window into it. Each node's incident edges are queried
    // at most once per request (the memo serves both discovery and the
    // edge phase below); levels past the page's window are never
    // expanded — deeper nodes can only sort after it.
    let mut memo = EdgeMemo::default();
    let mut truncated = false;
    let mut order: Vec<(u32, String, String)> = Vec::new(); // (depth, external, local)
    let mut rank: std::collections::HashMap<String, usize> =
        std::collections::HashMap::from([(local.clone(), 0)]);
    let mut frontier: Vec<String> = vec![local.clone()];
    let mut edges_examined = 0;
    let mut traversal_budget_exhausted = false;
    // The window starts after the cursor position. A position that
    // isn't in the traversal (a cursor replayed with different filters,
    // say) degrades gracefully: the search's insertion point resumes at
    // the next position in order.
    let window_start = |order: &[(u32, String, String)]| match &options.after {
        Some((depth, external)) => order
            .binary_search_by(|(d, ext, _)| (d, ext.as_str()).cmp(&(depth, external.as_str())))
            .map(|i| i + 1)
            .unwrap_or_else(|i| i),
        None => 0,
    };
    for depth in 1..=options.depth {
        let mut discovered: Vec<(String, String)> = Vec::new(); // (external, local)
        for near in &frontier {
            let (incident, node_truncated) =
                memo.edges_of(conn, near, options.edge_kinds.as_deref())?;
            truncated |= node_truncated;
            for edge in incident {
                if edges_examined == MAX_TRAVERSAL_EDGES {
                    traversal_budget_exhausted = true;
                    break;
                }
                edges_examined += 1;
                if !follows(edge, near, options.direction) {
                    continue;
                }
                let far = edge.other_end(near);
                if !rank.contains_key(far) {
                    rank.insert(far.to_string(), usize::MAX); // placed below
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
            *rank.get_mut(far).expect("just inserted") = position;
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
        if order.len() > window_start(&order) + options.limit {
            // The window is already full and overflowing: `next` below
            // sees more-than-a-page either way, and deeper levels only
            // append after the window.
            break;
        }
    }

    let start = window_start(&order);
    let page = &order[start.min(order.len())..(start + options.limit).min(order.len())];
    let next = if start + options.limit < order.len() {
        page.last()
            .map(|(depth, external, _)| (*depth, external.clone()))
    } else {
        None
    };

    // Page edges: every kind-filtered edge joining a page node to
    // anything earlier in the traversal (origin, earlier pages, or
    // earlier in this page), regardless of orientation — the direction
    // filter constrains which edges the traversal *crosses*, not which
    // edges of the reached subgraph are reported; an induced subgraph
    // with its back-edges hidden would silently lie about connectivity.
    // A self-loop's "other end" is the node itself, earlier than
    // nothing: it belongs to its own node's page (the origin's to the
    // first page, below).
    let mut edges = Vec::new();
    let mut page_edges_truncated = false;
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
    // Once discovery exhausts its aggregate budget, do not let edge assembly
    // recreate the same unbounded scan through uncached page nodes. The page's
    // discovered nodes remain deterministic; its truncation marker discloses
    // that their induced edges were conservatively omitted.
    if !traversal_budget_exhausted {
        if start == 0 {
            let (incident, node_truncated) =
                memo.edges_of(conn, local, options.edge_kinds.as_deref())?;
            truncated |= node_truncated;
            for edge in incident {
                if edge.src == edge.dst && !push_edge(edge)? {
                    page_edges_truncated = true;
                    break;
                }
            }
        }
        'page_nodes: for (_, _, local) in page {
            let my_rank = rank[local];
            let (incident, node_truncated) =
                memo.edges_of(conn, local, options.edge_kinds.as_deref())?;
            truncated |= node_truncated;
            for edge in incident {
                let qualifies = edge.src == edge.dst
                    || rank
                        .get(edge.other_end(local))
                        .is_some_and(|&far_rank| far_rank < my_rank);
                if qualifies && !push_edge(edge)? {
                    page_edges_truncated = true;
                    break 'page_nodes;
                }
            }
        }
    }
    truncated |= page_edges_truncated;

    let nodes = node_views(conn, page)?;
    Ok(Some(NeighborsPage {
        nodes,
        edges,
        truncated,
        next,
    }))
}

/// Whether the traversal may cross `edge` outward from `near`.
fn follows(edge: &RawEdge, near: &str, direction: Direction) -> bool {
    match direction {
        Direction::Out => edge.src == near,
        Direction::In => edge.dst == near,
        Direction::Both => true, // incident means one endpoint is `near`
    }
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
    use crate::{EdgeKind, MAX_NEIGHBORS_EDGES_PER_NODE, MAX_NEIGHBORS_LIMIT};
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

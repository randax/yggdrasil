//! Incident-edge loading and per-request memoization for traversal.

use std::borrow::{Borrow, Cow};
use std::collections::HashMap;

use anyhow::Context;
use yg_shard::graph_schema::{
    EDGE_CONFIDENCE, EDGE_DST, EDGE_KIND, EDGE_LOCATION, EDGE_PROVENANCE, EDGE_SRC, EDGES,
};

use super::Direction;
use crate::MAX_NEIGHBORS_EDGES_PER_NODE;

/// The endpoint a node occupies on the edges of one indexed side: its
/// out-edges hold it at `src`, its in-edges at `dst`.
#[derive(Clone, Copy)]
enum Side {
    Src,
    Dst,
}

impl Side {
    fn column(self) -> &'static str {
        match self {
            Self::Src => EDGE_SRC,
            Self::Dst => EDGE_DST,
        }
    }

    /// The sides a traversal in `direction` reads: each only when asked.
    fn of(direction: Direction) -> &'static [Side] {
        match direction {
            Direction::Out => &[Self::Src],
            Direction::In => &[Self::Dst],
            Direction::Both => &[Self::Src, Self::Dst],
        }
    }
}

/// One side of one node's edges, capped at [`MAX_NEIGHBORS_EDGES_PER_NODE`]
/// and in response order.
struct SideEdges {
    edges: Vec<RawEdge>,
    /// Whether the side held more than the cap.
    truncated: bool,
}

/// The sides of one node loaded so far.
#[derive(Default)]
struct NodeSides {
    src: Option<SideEdges>,
    dst: Option<SideEdges>,
}

impl NodeSides {
    fn side(&self, side: Side) -> Option<&SideEdges> {
        match side {
            Side::Src => self.src.as_ref(),
            Side::Dst => self.dst.as_ref(),
        }
    }

    fn side_mut(&mut self, side: Side) -> &mut Option<SideEdges> {
        match side {
            Side::Src => &mut self.src,
            Side::Dst => &mut self.dst,
        }
    }
}

/// A node's edges in the requested direction, in response order.
pub(super) struct Incident<E> {
    pub(super) edges: Vec<E>,
    /// Whether a requested side held more than the per-node cap.
    pub(super) truncated: bool,
}

/// Per-request cache of incident edges, by node and side: discovery and
/// the page phase ask about overlapping nodes, and the Shard is immutable
/// for the duration. The kind filter is fixed per request.
pub(super) struct EdgeMemo<'request> {
    conn: &'request rusqlite::Connection,
    edge_kinds: Option<&'request [String]>,
    loaded: HashMap<String, NodeSides>,
}

impl<'request> EdgeMemo<'request> {
    pub(super) fn new(
        conn: &'request rusqlite::Connection,
        edge_kinds: Option<&'request [String]>,
    ) -> Self {
        Self {
            conn,
            edge_kinds,
            loaded: HashMap::new(),
        }
    }

    /// `local`'s kind-filtered edges in `direction`, loaded and kept for
    /// the rest of the request. The per-node cap applies to each side after
    /// both filters, so a hub's thousands of out-edges never crowd out its
    /// in-edges.
    pub(super) fn edges_of(
        &mut self,
        local: &str,
        direction: Direction,
    ) -> anyhow::Result<Incident<&RawEdge>> {
        let sides = Side::of(direction);
        if !self.loaded.contains_key(local) {
            self.loaded.insert(local.to_string(), NodeSides::default());
        }
        let node = self.loaded.get_mut(local).expect("just inserted");
        for &side in sides {
            let slot = node.side_mut(side);
            if slot.is_none() {
                *slot = Some(read_side(self.conn, side, local, self.edge_kinds, |_| {
                    true
                })?);
            }
        }
        let node = &self.loaded[local];
        let loaded = sides
            .iter()
            .map(|&side| node.side(side).expect("loaded above"));
        Ok(merge(
            loaded.map(|side| (side.edges.iter(), side.truncated)),
        ))
    }

    /// `local`'s edges in either orientation that pass `keep`. A side
    /// already loaded is filtered in place and borrowed; any other is
    /// streamed through `keep` and not retained, so a page of hub nodes
    /// doesn't hold their every edge in memory to find the few that join
    /// the page.
    pub(super) fn kept_edges_of(
        &self,
        local: &str,
        keep: impl Fn(&RawEdge) -> bool,
    ) -> anyhow::Result<Incident<Cow<'_, RawEdge>>> {
        let node = self.loaded.get(local);
        let mut sides = Vec::with_capacity(2);
        for side in [Side::Src, Side::Dst] {
            let kept: (Vec<Cow<'_, RawEdge>>, bool) = match node.and_then(|node| node.side(side)) {
                Some(loaded) => (
                    loaded
                        .edges
                        .iter()
                        .filter(|e| keep(e))
                        .map(Cow::Borrowed)
                        .collect(),
                    loaded.truncated,
                ),
                None => {
                    let read = read_side(self.conn, side, local, self.edge_kinds, &keep)?;
                    (
                        read.edges.into_iter().map(Cow::Owned).collect(),
                        read.truncated,
                    )
                }
            };
            sides.push(kept);
        }
        Ok(merge(
            sides
                .into_iter()
                .map(|(edges, truncated)| (edges.into_iter(), truncated)),
        ))
    }
}

impl EdgeMemo<'_> {
    /// The stored edge with `rowid`, which an earlier read returned.
    pub(super) fn edge(&self, rowid: i64) -> anyhow::Result<RawEdge> {
        self.conn
            .query_row(
                &format!("SELECT {} FROM {EDGES} WHERE rowid = ?1", edge_columns()),
                [rowid],
                raw_edge,
            )
            .context("re-reading the edge that reached a node")
    }
}

/// Join sides already in response order. A self-loop sits on both sides
/// and is kept once.
fn merge<E: Borrow<RawEdge>>(
    sides: impl Iterator<Item = (impl Iterator<Item = E>, bool)>,
) -> Incident<E> {
    let mut edges = Vec::new();
    let mut truncated = false;
    for (side, side_truncated) in sides {
        edges.extend(side);
        truncated |= side_truncated;
    }
    // Stable sort finds the sorted runs, so joining two sides is a merge.
    sort_in_response_order(&mut edges);
    edges.dedup_by_key(|edge| Borrow::<RawEdge>::borrow(edge).rowid);
    Incident { edges, truncated }
}

/// The order one node's edges are returned in; the rowid breaks ties
/// between edges that differ only in fields not compared.
pub(super) fn sort_in_response_order<E: Borrow<RawEdge>>(edges: &mut [E]) {
    edges.sort_by(|left, right| {
        let (left, right): (&RawEdge, &RawEdge) = (left.borrow(), right.borrow());
        left.order_key().cmp(&right.order_key())
    });
}

/// Read one indexed side of a node's edges, capped at the first
/// [`MAX_NEIGHBORS_EDGES_PER_NODE`] by rowid, keeping those that pass
/// `keep`. Within a fixed indexed endpoint SQLite stores entries by rowid,
/// so the read stops after cap + 1 matching rows instead of sorting every
/// incident edge.
fn read_side(
    conn: &rusqlite::Connection,
    side: Side,
    local: &str,
    edge_kinds: Option<&[String]>,
    keep: impl Fn(&RawEdge) -> bool,
) -> anyhow::Result<SideEdges> {
    let mut params: Vec<&dyn rusqlite::ToSql> = vec![&local as &dyn rusqlite::ToSql];
    let kind_filter = match edge_kinds {
        Some([]) => " AND 0".to_string(),
        Some(kinds) => {
            params.extend(kinds.iter().map(|kind| kind as &dyn rusqlite::ToSql));
            format!(
                " AND {EDGE_KIND} IN ({})",
                vec!["?"; kinds.len()].join(", ")
            )
        }
        None => String::new(),
    };
    let limit = i64::try_from(MAX_NEIGHBORS_EDGES_PER_NODE + 1)
        .expect("the per-node edge cap fits SQLite's LIMIT");
    params.push(&limit);
    let end = side.column();
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM {EDGES}
         WHERE {end} = ?{kind_filter}
         ORDER BY rowid LIMIT ?",
        edge_columns()
    ))?;
    let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
    let mut edges = Vec::new();
    let mut read = 0;
    while let Some(row) = rows
        .next()
        .context("reading one indexed side of a node's edges")?
    {
        read += 1;
        if read > MAX_NEIGHBORS_EDGES_PER_NODE {
            break;
        }
        let edge = raw_edge(row)?;
        if keep(&edge) {
            edges.push(edge);
        }
    }
    sort_in_response_order(&mut edges);
    Ok(SideEdges {
        edges,
        truncated: read > MAX_NEIGHBORS_EDGES_PER_NODE,
    })
}

/// The columns [`raw_edge`] reads, in its order.
fn edge_columns() -> String {
    format!(
        "rowid, {EDGE_SRC}, {EDGE_DST}, {EDGE_KIND}, {EDGE_PROVENANCE}, {EDGE_CONFIDENCE}, \
         {EDGE_LOCATION}"
    )
}

fn raw_edge(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawEdge> {
    Ok(RawEdge {
        rowid: row.get(0)?,
        src: row.get(1)?,
        dst: row.get(2)?,
        kind: row.get(3)?,
        provenance: row.get(4)?,
        confidence: row.get(5)?,
        location: row.get(6)?,
    })
}

/// An edge as the Shard stores it: repo-relative endpoint ids.
#[derive(Clone)]
pub(super) struct RawEdge {
    pub(super) rowid: i64,
    pub(super) src: String,
    pub(super) dst: String,
    pub(super) kind: String,
    pub(super) provenance: String,
    pub(super) confidence: f64,
    pub(super) location: Option<String>,
}

impl RawEdge {
    /// The endpoint that isn't `near` (for a self-loop, `near` itself) —
    /// the one definition both traversal phases share.
    pub(super) fn other_end(&self, near: &str) -> &str {
        if self.src == near {
            &self.dst
        } else {
            &self.src
        }
    }

    fn order_key(&self) -> (&str, &str, &str, Option<&str>, i64) {
        (
            &self.src,
            &self.dst,
            &self.kind,
            self.location.as_deref(),
            self.rowid,
        )
    }
}

//! Incident-edge loading and per-request memoization for traversal.

use std::collections::HashMap;

use anyhow::Context;
use yg_shard::graph_schema::{
    EDGE_CONFIDENCE, EDGE_DST, EDGE_KIND, EDGE_LOCATION, EDGE_PROVENANCE, EDGE_SRC, EDGES,
};

use super::Direction;
use crate::MAX_NEIGHBORS_EDGES_PER_NODE;

/// The endpoint a node occupies on the edges of one indexed side: its
/// out-edges hold it at `src`, its in-edges at `dst`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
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

/// One side of one node's edges, capped at [`MAX_NEIGHBORS_EDGES_PER_NODE`].
struct SideEdges {
    edges: Vec<RawEdge>,
    truncated: bool,
}

/// A node's edges in the requested direction, deterministically ordered.
pub(super) struct Incident<'memo> {
    pub(super) edges: Vec<&'memo RawEdge>,
    /// Whether a requested side held more than the per-node cap.
    pub(super) truncated: bool,
}

/// Per-request cache of incident edges, by node and side: discovery and
/// the page-edge phase ask about overlapping nodes, and the Shard is
/// immutable for the duration. The kind filter is fixed per request.
pub(super) struct EdgeMemo<'request> {
    conn: &'request rusqlite::Connection,
    edge_kinds: Option<&'request [String]>,
    loaded: HashMap<(String, Side), SideEdges>,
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

    /// `local`'s kind-filtered edges in `direction`. The per-node cap
    /// applies to each side after both filters, so a hub's thousands of
    /// out-edges never crowd out its in-edges.
    pub(super) fn edges_of(
        &mut self,
        local: &str,
        direction: Direction,
    ) -> anyhow::Result<Incident<'_>> {
        let sides = Side::of(direction);
        for &side in sides {
            let key = (local.to_string(), side);
            if !self.loaded.contains_key(&key) {
                let loaded = side_edges(self.conn, side, local, self.edge_kinds)?;
                self.loaded.insert(key, loaded);
            }
        }
        let mut edges = Vec::new();
        let mut truncated = false;
        for &side in sides {
            let loaded = &self.loaded[&(local.to_string(), side)];
            truncated |= loaded.truncated;
            edges.extend(&loaded.edges);
        }
        // A self-loop sits on both sides.
        edges.sort_by(|left, right| left.order_key().cmp(&right.order_key()));
        edges.dedup_by_key(|edge| edge.rowid);
        Ok(Incident { edges, truncated })
    }
}

/// Load one indexed side of a node's edges, keeping the first
/// [`MAX_NEIGHBORS_EDGES_PER_NODE`] by rowid. Within a fixed indexed
/// endpoint SQLite stores entries by rowid, so the read stops after cap + 1
/// matching rows instead of sorting every incident edge.
fn side_edges(
    conn: &rusqlite::Connection,
    side: Side,
    local: &str,
    edge_kinds: Option<&[String]>,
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
        "SELECT rowid, {EDGE_SRC}, {EDGE_DST}, {EDGE_KIND}, {EDGE_PROVENANCE}, {EDGE_CONFIDENCE}, \
         {EDGE_LOCATION} FROM {EDGES}
         WHERE {end} = ?{kind_filter}
         ORDER BY rowid LIMIT ?"
    ))?;
    let mut edges = stmt
        .query_map(rusqlite::params_from_iter(params), |row| {
            Ok(RawEdge {
                rowid: row.get(0)?,
                src: row.get(1)?,
                dst: row.get(2)?,
                kind: row.get(3)?,
                provenance: row.get(4)?,
                confidence: row.get(5)?,
                location: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()
        .context("reading one indexed side of a node's edges")?;
    let truncated = edges.len() > MAX_NEIGHBORS_EDGES_PER_NODE;
    edges.truncate(MAX_NEIGHBORS_EDGES_PER_NODE);
    Ok(SideEdges { edges, truncated })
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

    /// The response order of one node's edges; the rowid breaks ties
    /// between edges that differ only in fields not listed.
    pub(super) fn order_key(&self) -> (&str, &str, &str, Option<&str>, i64) {
        (
            &self.src,
            &self.dst,
            &self.kind,
            self.location.as_deref(),
            self.rowid,
        )
    }
}

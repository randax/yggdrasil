//! Incident-edge loading and per-request memoization for traversal.

use anyhow::Context;
use yg_shard::graph_schema::{
    EDGE_CONFIDENCE, EDGE_DST, EDGE_KIND, EDGE_LOCATION, EDGE_PROVENANCE, EDGE_SRC, EDGES,
};

use super::Direction;
use crate::MAX_NEIGHBORS_EDGES_PER_NODE;

/// Per-request cache of [`incident_edges`] results: discovery and the
/// page-edge phase ask about overlapping nodes, and the Shard is
/// immutable for the duration.
#[derive(Default)]
pub(super) struct EdgeMemo(std::collections::HashMap<String, IncidentEdges>);

struct IncidentEdges {
    edges: Vec<RawEdge>,
    truncated: bool,
}

impl EdgeMemo {
    pub(super) fn edges_of(
        &mut self,
        conn: &rusqlite::Connection,
        local: &str,
        edge_kinds: Option<&[String]>,
    ) -> anyhow::Result<(&[RawEdge], bool)> {
        if !self.0.contains_key(local) {
            let edges = incident_edges(conn, local, edge_kinds)?;
            self.0.insert(local.to_string(), edges);
        }
        let incident = self.0.get(local).expect("just inserted");
        Ok((&incident.edges, incident.truncated))
    }
}

/// Whether the traversal may cross `edge` outward from `near`.
pub(super) fn follows(edge: &RawEdge, near: &str, direction: Direction) -> bool {
    match direction {
        Direction::Out => edge.src == near,
        Direction::In => edge.dst == near,
        Direction::Both => true, // incident means one endpoint is `near`
    }
}

/// A node's edges in either direction that pass the kind filter, in
/// stored (Shard-internal) form, deterministically ordered. Direction
/// filtering happens in [`follows`], against whichever endpoint the
/// caller is standing on.
fn incident_edges(
    conn: &rusqlite::Connection,
    local: &str,
    edge_kinds: Option<&[String]>,
) -> anyhow::Result<IncidentEdges> {
    // Read each indexed side separately. The previous `(src = ? OR dst = ?)
    // ORDER BY ... LIMIT` plan built a temporary B-tree from every incident
    // edge before applying LIMIT, leaving hub latency proportional to degree.
    // Within a fixed indexed endpoint SQLite stores entries by rowid, so each
    // side can stop after cap + 1 matching rows. Merge by rowid for deterministic
    // cap selection, then restore the legacy response ordering for retained edges.
    let mut edges = incident_edges_at(conn, EDGE_SRC, local, edge_kinds)?;
    edges.extend(incident_edges_at(conn, EDGE_DST, local, edge_kinds)?);
    edges.sort_unstable_by_key(|edge| edge.rowid);
    edges.dedup_by_key(|edge| edge.rowid);
    let truncated = edges.len() > MAX_NEIGHBORS_EDGES_PER_NODE;
    edges.truncate(MAX_NEIGHBORS_EDGES_PER_NODE);
    edges.sort_by(|left, right| {
        (&left.src, &left.dst, &left.kind, &left.location, left.rowid).cmp(&(
            &right.src,
            &right.dst,
            &right.kind,
            &right.location,
            right.rowid,
        ))
    });
    Ok(IncidentEdges { edges, truncated })
}

/// Load one indexed endpoint of a node's incident edges. `end` is one of
/// the schema constants selected by [`incident_edges`], never client input.
fn incident_edges_at(
    conn: &rusqlite::Connection,
    end: &str,
    local: &str,
    edge_kinds: Option<&[String]>,
) -> anyhow::Result<Vec<RawEdge>> {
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
    let mut stmt = conn.prepare(&format!(
        "SELECT rowid, {EDGE_SRC}, {EDGE_DST}, {EDGE_KIND}, {EDGE_PROVENANCE}, {EDGE_CONFIDENCE}, \
         {EDGE_LOCATION} FROM {EDGES}
         WHERE {end} = ?{kind_filter}
         ORDER BY rowid LIMIT ?"
    ))?;
    stmt.query_map(rusqlite::params_from_iter(params), |row| {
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
    .context("reading one indexed side of a node's edges")
}

/// An edge as the Shard stores it: repo-relative endpoint ids.
pub(super) struct RawEdge {
    rowid: i64,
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
}

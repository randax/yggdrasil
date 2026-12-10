//! The node Verb and its edge summaries.

use std::collections::BTreeMap;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use yg_shard::graph_schema::{
    EDGE_DST, EDGE_KIND, EDGE_PROVENANCE, EDGE_SRC, EDGES, NODE_ID, NODE_KIND, NODE_NAME,
    NODE_PATH, NODES,
};

use crate::{NodeView, ResponseNodeKind, VerbId};

/// One edge kind's worth of a node's edges, with how those edges were
/// derived: `{"kind": "DEFINES", "count": 2, "provenance": {"syntactic": 2}}`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeKindSummary {
    pub kind: yg_shard::EdgeKind,
    pub count: i64,
    /// Edge count per provenance value (CONTEXT.md: how an edge was
    /// derived).
    pub provenance: BTreeMap<yg_shard::Provenance, i64>,
}

/// A node's edges grouped by direction then kind.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeSummary {
    #[serde(rename = "in")]
    pub inbound: Vec<EdgeKindSummary>,
    pub out: Vec<EdgeKindSummary>,
}

/// The `node` Verb's answer: full node + edge summary (RFC 0001 §7).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeResponse {
    pub node: NodeView,
    pub edges: EdgeSummary,
}

/// The `node` Verb: the full node plus a summary of its edges, or `None`
/// when the Shard holds no such node.
pub fn node(conn: &rusqlite::Connection, id: &VerbId) -> anyhow::Result<Option<NodeResponse>> {
    let Some(local) = &id.local else {
        // The Repo node is control-plane reality, not a Shard row: it
        // exists by virtue of the Shard answering at all. M0 Shards hold
        // no repo-level edges.
        return Ok(Some(NodeResponse {
            node: NodeView {
                id: id.clone(),
                kind: ResponseNodeKind::Repo,
                name: None,
                path: None,
            },
            edges: EdgeSummary {
                inbound: vec![],
                out: vec![],
            },
        }));
    };

    let found = conn
        .query_row(
            &format!(
                "SELECT {NODE_KIND}, {NODE_NAME}, {NODE_PATH} FROM {NODES} WHERE {NODE_ID} = ?1"
            ),
            [local],
            |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })
        .context("reading the node")?;
    let Some((kind, name, path)) = found else {
        return Ok(None);
    };
    let kind = ResponseNodeKind::parse(&kind)
        .with_context(|| format!("the node has unknown kind {kind:?}"))?;
    let node = NodeView {
        id: id.clone(),
        kind,
        name,
        path,
    };

    Ok(Some(NodeResponse {
        node,
        edges: EdgeSummary {
            inbound: edge_summary(conn, EDGE_DST, local)?,
            out: edge_summary(conn, EDGE_SRC, local)?,
        },
    }))
}

/// Summarize one direction of a node's edges: per kind, the edge count
/// and its breakdown by provenance, ordered by kind for stable output.
fn edge_summary(
    conn: &rusqlite::Connection,
    end: &str,
    local: &str,
) -> anyhow::Result<Vec<EdgeKindSummary>> {
    // `end` is one of two schema constants chosen above, never client
    // input.
    let mut stmt = conn.prepare(&format!(
        "SELECT {EDGE_KIND}, {EDGE_PROVENANCE}, count(*) FROM {EDGES}
         WHERE {end} = ?1 GROUP BY {EDGE_KIND}, {EDGE_PROVENANCE} ORDER BY {EDGE_KIND}"
    ))?;
    let rows = stmt.query_map([local], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut summaries: Vec<EdgeKindSummary> = Vec::new();
    for row in rows {
        let (kind, provenance, count) = row.context("summarizing edges")?;
        let kind = yg_shard::EdgeKind::parse(&kind)
            .with_context(|| format!("the edge summary has unknown kind {kind:?}"))?;
        let provenance = yg_shard::Provenance::parse(&provenance)
            .with_context(|| format!("the edge summary has unknown provenance {provenance:?}"))?;
        match summaries.last_mut() {
            Some(last) if last.kind == kind => {
                last.count += count;
                last.provenance.insert(provenance, count);
            }
            _ => summaries.push(EdgeKindSummary {
                kind,
                count,
                provenance: BTreeMap::from([(provenance, count)]),
            }),
        }
    }
    Ok(summaries)
}

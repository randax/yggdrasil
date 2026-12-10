//! Building Shard segments and reading graph segment counts.

use std::collections::BTreeSet;

use anyhow::Context;
use object_store::ObjectStore;

use crate::digest::sha256_hex;
use crate::fts::{SearchDoc, build_fts};
use crate::graph::Graph;
use crate::graph_schema;
use crate::manifest::{Counts, SCHEMA_VERSION, Segment};
use crate::publish::{PublishedShard, publish_shard};

/// Fully built Shard segments ready for object-store publication. Its bytes
/// stay private so callers cannot publish a partially prepared artifact.
pub struct PreparedShard {
    pub(super) graph_bytes: Vec<u8>,
    pub(super) graph_segment: Segment,
    pub(super) fts_bytes: Vec<u8>,
    pub(super) fts_segment: Segment,
    pub(super) counts: Counts,
}

/// Build and digest a syntactic Shard's graph and full-text segments without
/// touching object storage. Publishers can do this expensive CPU work before
/// entering their short publication critical section.
pub async fn prepare_shard(
    mut graph: Graph,
    search_docs: Vec<SearchDoc>,
) -> anyhow::Result<PreparedShard> {
    // Build and digest both segments off the runtime threads: building a
    // tantivy index and hashing a large artifact are as blocking as the
    // graph build.
    tokio::task::spawn_blocking(move || -> anyhow::Result<PreparedShard> {
        deduplicate_identical_edges(&mut graph);
        let counts = Counts {
            nodes: graph.nodes.len() as i64,
            edges: graph.edges.len() as i64,
        };
        let graph_bytes = build_graph_sqlite(&graph)?;
        let graph_segment = Segment {
            sha256: sha256_hex(&graph_bytes),
            bytes: graph_bytes.len() as u64,
        };
        let fts_bytes = build_fts(&search_docs)?;
        let fts_segment = Segment {
            sha256: sha256_hex(&fts_bytes),
            bytes: fts_bytes.len() as u64,
        };
        Ok(PreparedShard {
            graph_bytes,
            graph_segment,
            fts_bytes,
            fts_segment,
            counts,
        })
    })
    .await
    .context("shard segment build task panicked")?
}

/// Drop facts repeated byte-for-byte by an extractor before SQLite insertion.
///
/// The artifact's unique indexes intentionally identify an edge without its
/// provenance or confidence. Keeping those fields in this deduplication key
/// means conflicting derivations still reach SQLite and fail loudly instead of
/// being mistaken for harmless extractor repetition.
fn deduplicate_identical_edges(graph: &mut Graph) {
    let mut seen = BTreeSet::new();
    graph.edges.retain(|edge| {
        seen.insert((
            edge.src.clone(),
            edge.dst.clone(),
            edge.kind.as_str(),
            edge.provenance.as_str(),
            edge.confidence.to_bits(),
            edge.location.clone(),
        ))
    });
}

/// Build and publish a syntactic-pass Shard. Callers that serialize only the
/// publication phase should use [`prepare_shard`] before taking their fence,
/// then call [`publish_shard`] while it is held.
pub async fn write_shard(
    store: &dyn ObjectStore,
    repo_id: i64,
    commit: &str,
    graph: Graph,
    search_docs: Vec<SearchDoc>,
) -> anyhow::Result<PublishedShard> {
    let prepared = prepare_shard(graph, search_docs).await?;
    publish_shard(store, repo_id, commit, prepared).await
}

/// Serialize a graph into a single-file SQLite database (SQLite as
/// *artifact format*, RFC 0001 §6) and return its bytes.
fn build_graph_sqlite(graph: &Graph) -> anyhow::Result<Vec<u8>> {
    // SQLite writes to a real file; a tempdir gives it one without ever
    // racing another build.
    let dir = tempfile::tempdir().context("creating a scratch dir for the graph segment")?;
    let path = dir.path().join("graph.sqlite");
    let conn = rusqlite::Connection::open(&path)?;
    // Write-once artifact: no journal to clean up, nothing to recover.
    conn.pragma_update(None, "journal_mode", "OFF")?;
    {
        use graph_schema::*;
        conn.execute_batch(&format!(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE {NODES} (
                 {NODE_ID}           TEXT PRIMARY KEY,
                 {NODE_KIND}         TEXT NOT NULL,
                 {NODE_NAME}         TEXT,
                 {NODE_PATH}         TEXT,
                 {NODE_COMMITTED_AT} INTEGER
             );
             CREATE TABLE {EDGES} (
                 {EDGE_SRC}        TEXT NOT NULL,
                 {EDGE_DST}        TEXT NOT NULL,
                 {EDGE_KIND}       TEXT NOT NULL,
                 {EDGE_PROVENANCE} TEXT NOT NULL,
                 {EDGE_CONFIDENCE} REAL NOT NULL
                     CHECK ({EDGE_CONFIDENCE} >= 0.0 AND {EDGE_CONFIDENCE} <= 1.0),
                 {EDGE_LOCATION}   TEXT
             );
             -- An edge's derivation and confidence describe it; its
             -- endpoints, kind, and optional witnessed site identify it.
             -- Split NULL and non-NULL sites because SQLite treats NULLs
             -- as distinct in an ordinary UNIQUE constraint.
             CREATE UNIQUE INDEX edges_unique_without_location
                 ON {EDGES} ({EDGE_SRC}, {EDGE_DST}, {EDGE_KIND})
                 WHERE {EDGE_LOCATION} IS NULL;
             CREATE UNIQUE INDEX edges_unique_with_location
                 ON {EDGES} ({EDGE_SRC}, {EDGE_DST}, {EDGE_KIND}, {EDGE_LOCATION})
                 WHERE {EDGE_LOCATION} IS NOT NULL;
             -- Two single-column indexes, not one composite: the read
             -- path's incident-edge lookup is (src = ? OR dst = ?), which
             -- SQLite turns into two index seeks only when each side has
             -- its own index.
             CREATE INDEX edges_src ON {EDGES} ({EDGE_SRC});
             CREATE INDEX edges_dst ON {EDGES} ({EDGE_DST});"
        ))?;
    }
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)",
        [SCHEMA_VERSION.to_string()],
    )?;
    {
        let tx = conn.unchecked_transaction()?;
        {
            use graph_schema::*;
            let mut insert_node = tx.prepare(&format!(
                "INSERT INTO {NODES} ({NODE_ID}, {NODE_KIND}, {NODE_NAME}, {NODE_PATH}, \
                 {NODE_COMMITTED_AT}) VALUES (?1, ?2, ?3, ?4, ?5)"
            ))?;
            for node in &graph.nodes {
                insert_node.execute(rusqlite::params![
                    node.id,
                    node.kind.as_str(),
                    node.name,
                    node.path,
                    node.committed_at
                ])?;
            }
            let mut insert_edge = tx.prepare(&format!(
                "INSERT INTO {EDGES} ({EDGE_SRC}, {EDGE_DST}, {EDGE_KIND}, {EDGE_PROVENANCE}, \
                 {EDGE_CONFIDENCE}, {EDGE_LOCATION}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
            ))?;
            for edge in &graph.edges {
                insert_edge.execute(rusqlite::params![
                    edge.src,
                    edge.dst,
                    edge.kind.as_str(),
                    edge.provenance.as_str(),
                    edge.confidence,
                    edge.location
                ])?;
            }
        }
        tx.commit()?;
    }
    conn.close().map_err(|(_, e)| e)?;
    std::fs::read(&path).context("reading the built graph segment")
}

/// Node/edge counts of a serialized graph segment, read back from its
/// bytes — used when another publisher's artifact, not ours, is the one
/// in storage.
pub(super) fn read_graph_counts(bytes: &[u8]) -> anyhow::Result<Counts> {
    let dir = tempfile::tempdir().context("creating a scratch dir to inspect a graph segment")?;
    let path = dir.path().join("graph.sqlite");
    std::fs::write(&path, bytes).context("staging the graph segment for inspection")?;
    let conn =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let counts = conn.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM {}), (SELECT count(*) FROM {})",
            graph_schema::NODES,
            graph_schema::EDGES
        ),
        [],
        |row| {
            Ok(Counts {
                nodes: row.get(0)?,
                edges: row.get(1)?,
            })
        },
    )?;
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{Edge, EdgeKind, Provenance};

    fn test_edge(kind: EdgeKind, confidence: f64, location: Option<&str>) -> Edge {
        Edge {
            src: "sym:src.rs#source".into(),
            dst: "sym:dst.rs#target".into(),
            kind,
            provenance: Provenance::Syntactic,
            confidence,
            location: location.map(str::to_string),
        }
    }

    #[test]
    fn graph_build_rejects_conflicting_duplicate_edges_without_locations() {
        let mut graph = Graph {
            nodes: Vec::new(),
            edges: vec![
                test_edge(EdgeKind::Authored, 1.0, None),
                test_edge(EdgeKind::Authored, 0.9, None),
            ],
        };
        deduplicate_identical_edges(&mut graph);

        assert_eq!(
            graph.edges.len(),
            2,
            "conflicting facts are not deduplicated"
        );
        build_graph_sqlite(&graph)
            .expect_err("conflicting duplicate AUTHORED edges must fail the build");
    }

    #[test]
    fn writer_deduplicates_only_identical_edges() {
        let edge = test_edge(EdgeKind::Imports, 0.9, Some("app.py:1:1"));
        let mut graph = Graph {
            nodes: Vec::new(),
            edges: vec![edge.clone(), edge],
        };

        deduplicate_identical_edges(&mut graph);

        assert_eq!(graph.edges.len(), 1);
    }

    #[test]
    fn graph_build_distinguishes_edges_witnessed_at_different_locations() {
        let graph = Graph {
            nodes: Vec::new(),
            edges: vec![
                test_edge(EdgeKind::Calls, 0.9, Some("src.rs:1:1")),
                test_edge(EdgeKind::Calls, 0.9, Some("src.rs:2:1")),
            ],
        };

        build_graph_sqlite(&graph)
            .expect("repeated relationships at distinct source sites are unique edges");
    }

    #[test]
    fn graph_build_enforces_the_documented_confidence_range() {
        for confidence in [-f64::EPSILON, 1.0 + f64::EPSILON, f64::NAN] {
            let graph = Graph {
                nodes: Vec::new(),
                edges: vec![test_edge(EdgeKind::Calls, confidence, None)],
            };
            assert!(
                build_graph_sqlite(&graph).is_err(),
                "confidence {confidence:?} must fail the build"
            );
        }

        for confidence in [0.0, 1.0] {
            let graph = Graph {
                nodes: Vec::new(),
                edges: vec![test_edge(EdgeKind::Calls, confidence, None)],
            };
            build_graph_sqlite(&graph)
                .unwrap_or_else(|error| panic!("confidence {confidence} must be valid: {error:#}"));
        }
    }
}

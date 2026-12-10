//! Traversal direction, filters, pagination, and option validation.

use crate::{
    DEFAULT_NEIGHBORS_DEPTH, DEFAULT_NEIGHBORS_LIMIT, MAX_NEIGHBORS_DEPTH, MAX_NEIGHBORS_LIMIT,
    MIN_NEIGHBORS_DEPTH, MIN_PAGE_LIMIT,
};

/// Which of a node's edges `neighbors` follows: those it points out
/// along, those pointing in at it, or both (the default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    In,
    Out,
    #[default]
    Both,
}

impl Direction {
    pub const WIRE_VALUES: &'static [&'static str] = &["in", "out", "both"];

    /// Parse the wire form. The error is client-facing.
    pub fn parse(direction: &str) -> Result<Self, String> {
        match direction {
            "in" => Ok(Self::In),
            "out" => Ok(Self::Out),
            "both" => Ok(Self::Both),
            other => Err(format!(
                "unknown direction {other:?}: expected \"in\", \"out\", or \"both\""
            )),
        }
    }
}

/// Every edge kind a Shard can hold, as the wire spells them — the
/// vocabulary `edge_kinds` filters validate against, so a typo
/// (`CALL`, lowercase `calls`) errors instead of silently matching
/// nothing. Read straight from the writer's [`yg_shard::EdgeKind`], so
/// the filter vocabulary cannot drift from what Shards actually hold;
/// alphabetized so error messages are stable.
fn known_edge_kinds() -> Vec<&'static str> {
    let mut kinds: Vec<&str> = yg_shard::EdgeKind::ALL.iter().map(|k| k.as_str()).collect();
    kinds.sort_unstable();
    kinds
}

/// The `neighbors` Verb's filters and pagination, validated by the
/// caller (limits, depth bounds, cursor decoding are wire concerns).
#[derive(Debug, Clone)]
pub struct NeighborsOptions {
    pub direction: Direction,
    /// Only follow edges of these kinds; `None` follows every kind.
    pub edge_kinds: Option<Vec<String>>,
    /// How many hops to traverse (RFC 0001 §7: ≤ 3).
    pub depth: u32,
    /// Most nodes in one page; a page ends earlier rather than exceed
    /// [`MAX_NEIGHBORS_EDGES_PER_PAGE`](crate::MAX_NEIGHBORS_EDGES_PER_PAGE).
    pub limit: usize,
    /// Resume after this `(depth, external id)` position, from the
    /// previous page's [`NeighborsPage::next`](super::NeighborsPage::next).
    pub after: Option<(u32, String)>,
}

impl Default for NeighborsOptions {
    fn default() -> Self {
        Self {
            direction: Direction::default(),
            edge_kinds: None,
            depth: DEFAULT_NEIGHBORS_DEPTH,
            limit: DEFAULT_NEIGHBORS_LIMIT,
            after: None,
        }
    }
}

impl NeighborsOptions {
    /// The bounds every transport must hold `neighbors` to (RFC 0001
    /// §7 mandates identical Verbs across REST, MCP, and CLI, so the
    /// check lives with the options, not in any one transport). Errors
    /// are client-facing.
    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_NEIGHBORS_DEPTH..=MAX_NEIGHBORS_DEPTH).contains(&self.depth) {
            return Err(format!(
                "depth must be between {MIN_NEIGHBORS_DEPTH} and {MAX_NEIGHBORS_DEPTH}, got {}",
                self.depth
            ));
        }
        if !(MIN_PAGE_LIMIT..=MAX_NEIGHBORS_LIMIT).contains(&self.limit) {
            return Err(format!(
                "limit must be between {MIN_PAGE_LIMIT} and {MAX_NEIGHBORS_LIMIT}, got {}",
                self.limit
            ));
        }
        // An empty list is ambiguous ("no kinds" vs "no filter") and
        // would render as invalid SQL (`IN ()`): the client must say
        // which one they mean.
        if self
            .edge_kinds
            .as_ref()
            .is_some_and(|kinds| kinds.is_empty())
        {
            return Err(
                "edge_kinds must name at least one kind; omit it to follow every kind".to_string(),
            );
        }
        // A kind no Shard holds would silently match zero edges —
        // indistinguishable from a genuinely isolated node.
        let known = known_edge_kinds();
        if let Some(unknown) = self
            .edge_kinds
            .iter()
            .flatten()
            .find(|kind| !known.contains(&kind.as_str()))
        {
            return Err(format!(
                "unknown edge kind {unknown:?}: expected any of {}",
                known.join(", ")
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbors_options_bounds_are_enforced_for_every_transport() {
        let ok = NeighborsOptions::default();
        assert!(ok.validate().is_ok());
        for (depth, limit) in [(0, 100), (4, 100), (1, 0), (1, 1001)] {
            let options = NeighborsOptions {
                depth,
                limit,
                ..NeighborsOptions::default()
            };
            assert!(options.validate().is_err(), "depth={depth} limit={limit}");
        }
        // An empty kind filter would render as invalid SQL (`IN ()`).
        let options = NeighborsOptions {
            edge_kinds: Some(vec![]),
            ..NeighborsOptions::default()
        };
        assert!(options.validate().is_err(), "empty edge_kinds");
    }

    #[test]
    fn unknown_edge_kinds_are_rejected_with_the_vocabulary() {
        // A typo'd kind would otherwise match zero edges silently.
        for bad in ["CALL", "calls", "DEFINED"] {
            let options = NeighborsOptions {
                edge_kinds: Some(vec![bad.to_string()]),
                ..NeighborsOptions::default()
            };
            let reason = options.validate().expect_err(bad);
            assert!(
                reason.contains(bad) && reason.contains("CALLS"),
                "names the typo and the vocabulary: {reason}"
            );
        }
        let options = NeighborsOptions {
            edge_kinds: Some(vec!["CALLS".to_string(), "IMPORTS".to_string()]),
            ..NeighborsOptions::default()
        };
        assert!(options.validate().is_ok(), "known kinds pass");
    }
}

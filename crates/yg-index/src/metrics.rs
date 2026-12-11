//! Prometheus collectors for incremental history indexing.

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::registry::Registry;

/// How an index job obtained its commit history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkMode {
    Full,
    Incremental,
    Reused,
}

impl WalkMode {
    const ALL: [Self; 3] = [Self::Full, Self::Incremental, Self::Reused];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Incremental => "incremental",
            Self::Reused => "reused",
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct WalkLabels {
    mode: &'static str,
}

impl From<WalkMode> for WalkLabels {
    fn from(mode: WalkMode) -> Self {
        Self {
            mode: mode.as_str(),
        }
    }
}

/// Cloneable index worker collectors.
#[derive(Clone)]
pub struct Metrics {
    history_walks: Family<WalkLabels, Counter>,
    commits_walked: Counter,
}

impl Metrics {
    /// Construct and register all index worker collectors in `registry`.
    pub fn registered(registry: &mut Registry) -> Self {
        let metrics = Self::unregistered();
        registry.register(
            "yggdrasil_index_history_walks",
            "Completed history extraction by walk mode.",
            metrics.history_walks.clone(),
        );
        registry.register(
            "yggdrasil_index_history_commits_walked",
            "Commits freshly walked by git log during history extraction.",
            metrics.commits_walked.clone(),
        );
        metrics
    }

    /// Construct collectors without registering them for exposition.
    pub fn unregistered() -> Self {
        let history_walks = Family::default();
        for mode in WalkMode::ALL {
            drop(history_walks.get_or_create(&mode.into()));
        }
        Self {
            history_walks,
            commits_walked: Counter::default(),
        }
    }

    pub(crate) fn record_history_walk(&self, mode: WalkMode, commits_walked: usize) {
        self.history_walks.get_or_create(&mode.into()).inc();
        self.commits_walked.inc_by(commits_walked as u64);
    }
}

#[cfg(test)]
mod tests {
    use prometheus_client::encoding::text::encode;

    use super::*;

    fn scrape(registry: &Registry) -> String {
        let mut body = String::new();
        encode(&mut body, registry).unwrap();
        body
    }

    #[test]
    fn all_history_modes_are_exposed_before_observation() {
        let mut registry = Registry::default();
        let _metrics = Metrics::registered(&mut registry);
        let body = scrape(&registry);
        for mode in ["full", "incremental", "reused"] {
            assert!(body.contains(&format!(
                "yggdrasil_index_history_walks_total{{mode=\"{mode}\"}} 0"
            )));
        }
        assert!(body.contains("yggdrasil_index_history_commits_walked_total 0"));
    }

    #[test]
    fn history_modes_and_freshly_walked_commits_are_counted() {
        let mut registry = Registry::default();
        let metrics = Metrics::registered(&mut registry);
        let cloned = metrics.clone();
        metrics.record_history_walk(WalkMode::Full, 5);
        cloned.record_history_walk(WalkMode::Incremental, 2);
        metrics.record_history_walk(WalkMode::Incremental, 1);
        cloned.record_history_walk(WalkMode::Reused, 0);

        let body = scrape(&registry);
        assert!(body.contains("yggdrasil_index_history_walks_total{mode=\"full\"} 1"));
        assert!(body.contains("yggdrasil_index_history_walks_total{mode=\"incremental\"} 2"));
        assert!(body.contains("yggdrasil_index_history_walks_total{mode=\"reused\"} 1"));
        assert!(body.contains("yggdrasil_index_history_commits_walked_total 8"));
    }

    #[test]
    fn unregistered_collectors_are_not_gathered() {
        let registry = Registry::default();
        Metrics::unregistered().record_history_walk(WalkMode::Full, 5);
        assert!(!scrape(&registry).contains("yggdrasil_index_history"));
    }
}

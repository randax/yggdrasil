//! Prometheus collectors for incremental history and syntactic indexing.

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::registry::Registry;

/// How an index job obtained its commit history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WalkMode {
    Full,
    Incremental,
}

impl WalkMode {
    const ALL: [Self; 2] = [Self::Full, Self::Incremental];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Incremental => "incremental",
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

/// How a file's syntactic facts were obtained during phase 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExtractionSource {
    Parsed,
    Cached,
}

impl ExtractionSource {
    const ALL: [Self; 2] = [Self::Parsed, Self::Cached];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Parsed => "parsed",
            Self::Cached => "cached",
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ExtractionLabels {
    source: &'static str,
}

impl From<ExtractionSource> for ExtractionLabels {
    fn from(source: ExtractionSource) -> Self {
        Self {
            source: source.as_str(),
        }
    }
}

/// File extraction counts accumulated in the blocking pass, then recorded
/// once by the indexing job rather than touching collectors for every file.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ExtractionCounts {
    pub(crate) parsed: u64,
    pub(crate) cached: u64,
}

impl ExtractionCounts {
    pub(crate) fn observe(&mut self, source: ExtractionSource) {
        match source {
            ExtractionSource::Parsed => self.parsed += 1,
            ExtractionSource::Cached => self.cached += 1,
        }
    }

    fn count(self, source: ExtractionSource) -> u64 {
        match source {
            ExtractionSource::Parsed => self.parsed,
            ExtractionSource::Cached => self.cached,
        }
    }
}

/// Cloneable index worker collectors.
#[derive(Clone)]
pub struct Metrics {
    history_walks: Family<WalkLabels, Counter>,
    commits_walked: Counter,
    file_extractions: Family<ExtractionLabels, Counter>,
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
        registry.register(
            "yggdrasil_index_file_extractions",
            "File syntactic extractions by source, counted when a pass completes.",
            metrics.file_extractions.clone(),
        );
        metrics
    }

    /// Construct collectors without registering them for exposition.
    pub fn unregistered() -> Self {
        let history_walks = Family::default();
        for mode in WalkMode::ALL {
            drop(history_walks.get_or_create(&mode.into()));
        }
        let file_extractions = Family::default();
        for source in ExtractionSource::ALL {
            drop(file_extractions.get_or_create(&source.into()));
        }
        Self {
            history_walks,
            commits_walked: Counter::default(),
            file_extractions,
        }
    }

    pub(crate) fn record_history_walk(&self, mode: WalkMode, commits_walked: usize) {
        self.history_walks.get_or_create(&mode.into()).inc();
        self.commits_walked.inc_by(commits_walked as u64);
    }

    /// Count one completed pass's files. `yggdrasil_index_file_extractions_total`
    /// therefore covers files of completed passes only: a pass that fails
    /// or is cancelled part-way contributes nothing, however many files it
    /// had already parsed or read from the cache.
    pub(crate) fn record_extractions(&self, counts: ExtractionCounts) {
        for source in ExtractionSource::ALL {
            self.file_extractions
                .get_or_create(&source.into())
                .inc_by(counts.count(source));
        }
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
        for mode in ["full", "incremental"] {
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

        let body = scrape(&registry);
        assert!(body.contains("yggdrasil_index_history_walks_total{mode=\"full\"} 1"));
        assert!(body.contains("yggdrasil_index_history_walks_total{mode=\"incremental\"} 2"));
        assert!(!body.contains("mode=\"reused\""));
        assert!(body.contains("yggdrasil_index_history_commits_walked_total 8"));
    }

    #[test]
    fn all_file_extraction_sources_are_exposed_before_observation() {
        let mut registry = Registry::default();
        let _metrics = Metrics::registered(&mut registry);
        let body = scrape(&registry);
        for source in ["parsed", "cached"] {
            assert!(body.contains(&format!(
                "yggdrasil_index_file_extractions_total{{source=\"{source}\"}} 0"
            )));
        }
    }

    #[test]
    fn extraction_counts_are_accumulated_by_source() {
        let mut registry = Registry::default();
        let metrics = Metrics::registered(&mut registry);
        let cloned = metrics.clone();
        let mut counts = ExtractionCounts::default();
        counts.observe(ExtractionSource::Parsed);
        counts.observe(ExtractionSource::Parsed);
        metrics.record_extractions(counts);

        let mut counts = ExtractionCounts::default();
        counts.observe(ExtractionSource::Parsed);
        counts.observe(ExtractionSource::Cached);
        cloned.record_extractions(counts);

        let body = scrape(&registry);
        assert!(body.contains("yggdrasil_index_file_extractions_total{source=\"parsed\"} 3"));
        assert!(body.contains("yggdrasil_index_file_extractions_total{source=\"cached\"} 1"));
    }

    #[test]
    fn unregistered_collectors_are_not_gathered() {
        let registry = Registry::default();
        Metrics::unregistered().record_history_walk(WalkMode::Full, 5);
        Metrics::unregistered().record_extractions(ExtractionCounts {
            parsed: 3,
            cached: 4,
        });
        assert!(!scrape(&registry).contains("yggdrasil_index_history"));
        assert!(!scrape(&registry).contains("yggdrasil_index_file_extractions"));
    }
}

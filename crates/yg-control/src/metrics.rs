//! Prometheus collectors for the control-plane job queue.

use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

use crate::jobs::JobKind;

pub const JOB_QUEUE_DEPTH: &str = "yggdrasil_job_queue_depth";
pub const JOB_CLAIM_LATENCY_SECONDS: &str = "yggdrasil_job_claim_latency_seconds";
pub const JOB_OUTCOMES_TOTAL: &str = "yggdrasil_job_outcomes_total";
pub const JOB_DURATION_SECONDS: &str = "yggdrasil_job_duration_seconds";
pub const JOB_STAGE_DURATION_SECONDS: &str = "yggdrasil_job_stage_duration_seconds";

const JOB_OUTCOMES_BASE: &str = "yggdrasil_job_outcomes";

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct KindLabels {
    kind: &'static str,
}

impl From<JobKind> for KindLabels {
    fn from(kind: JobKind) -> Self {
        Self {
            kind: kind.as_str(),
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct OutcomeLabels {
    kind: &'static str,
    outcome: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct StageLabels {
    kind: &'static str,
    stage: &'static str,
}

impl StageLabels {
    fn new(kind: JobKind, stage: JobStage) -> Self {
        Self {
            kind: kind.as_str(),
            stage: stage.as_str(),
        }
    }
}

/// The measured stages of a claimed job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStage {
    Clone,
    Fetch,
    Archive,
    History,
    Parse,
    Resolve,
    SegmentBuild,
    Upload,
    Publish,
    Other,
}

impl JobStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clone => "clone",
            Self::Fetch => "fetch",
            Self::Archive => "archive",
            Self::History => "history",
            Self::Parse => "parse",
            Self::Resolve => "resolve",
            Self::SegmentBuild => "segment_build",
            Self::Upload => "upload",
            Self::Publish => "publish",
            Self::Other => "other",
        }
    }

    /// All valid stages for a kind, including the unclassified remainder.
    const fn for_kind(kind: JobKind) -> &'static [Self] {
        match kind {
            JobKind::Fetch => &[Self::Clone, Self::Fetch, Self::Other],
            JobKind::Index => &[
                Self::Clone,
                Self::Fetch,
                Self::Archive,
                Self::History,
                Self::Parse,
                Self::Resolve,
                Self::SegmentBuild,
                Self::Upload,
                Self::Publish,
                Self::Other,
            ],
        }
    }
}

/// The terminal result of one claimed job execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobOutcome {
    Success,
    Failure,
    Discarded,
}

impl JobOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Discarded => "discarded",
        }
    }
}

/// Cloneable job-queue collectors, either registered for exposition or
/// deliberately unregistered for call sites that do not expose metrics.
#[derive(Clone)]
pub struct Metrics {
    queue_depth: Family<KindLabels, Gauge>,
    claim_latency: Family<KindLabels, Histogram>,
    outcomes: Family<OutcomeLabels, Counter>,
    durations: Family<KindLabels, Histogram>,
    stage_durations: Family<StageLabels, Histogram>,
}

impl Metrics {
    /// Construct and register all job collectors in `registry`.
    pub fn registered(registry: &mut Registry) -> Self {
        let metrics = Self::unregistered();
        registry.register(
            JOB_QUEUE_DEPTH,
            "Current non-terminal job queue depth.",
            metrics.queue_depth.clone(),
        );
        registry.register(
            JOB_CLAIM_LATENCY_SECONDS,
            "Seconds from a job becoming eligible until it is claimed.",
            metrics.claim_latency.clone(),
        );
        registry.register(
            JOB_OUTCOMES_BASE,
            "Terminal outcomes of claimed jobs.",
            metrics.outcomes.clone(),
        );
        registry.register(
            JOB_DURATION_SECONDS,
            "Seconds spent executing and settling claimed jobs.",
            metrics.durations.clone(),
        );
        registry.register(
            JOB_STAGE_DURATION_SECONDS,
            "Seconds spent in each stage of a claimed job.",
            metrics.stage_durations.clone(),
        );
        metrics
    }

    /// Construct collectors without registering them for exposition.
    pub fn unregistered() -> Self {
        let stage_durations: Family<StageLabels, Histogram> =
            Family::new_with_constructor(new_job_stage_duration_histogram);
        for kind in JobKind::ALL {
            for &stage in JobStage::for_kind(kind) {
                drop(stage_durations.get_or_create(&StageLabels::new(kind, stage)));
            }
        }
        Self {
            queue_depth: Family::default(),
            claim_latency: Family::new_with_constructor(new_claim_latency_histogram),
            outcomes: Family::default(),
            durations: Family::new_with_constructor(new_job_duration_histogram),
            stage_durations,
        }
    }

    pub(crate) fn set_queue_depth(&self, kind: JobKind, depth: u64) {
        let depth = i64::try_from(depth).unwrap_or(i64::MAX);
        self.queue_depth.get_or_create(&kind.into()).set(depth);
    }

    pub(crate) fn observe_claim_latency(&self, kind: JobKind, seconds: f64) {
        self.claim_latency
            .get_or_create(&kind.into())
            .observe(seconds);
    }

    /// Start timing a claimed job. Callers finish it with a typed
    /// outcome or disarm it; a timer dropped by an early error return
    /// records a failure.
    pub fn start_job(&self, kind: JobKind) -> JobTimer {
        JobTimer {
            metrics: self.clone(),
            kind,
            started: Instant::now(),
            recorded: false,
            stages: Mutex::default(),
        }
    }

    fn observe_job(&self, kind: JobKind, outcome: JobOutcome, seconds: f64) {
        self.outcomes
            .get_or_create(&OutcomeLabels {
                kind: kind.as_str(),
                outcome: outcome.as_str(),
            })
            .inc();
        self.durations.get_or_create(&kind.into()).observe(seconds);
    }

    fn observe_stage(&self, kind: JobKind, stage: JobStage, elapsed: Duration) {
        self.stage_durations
            .get_or_create(&StageLabels::new(kind, stage))
            .observe(elapsed.as_secs_f64());
    }
}

// Claim latency is expected to range from milliseconds under a quiet queue to
// minutes under contention. Job execution can legitimately take much longer,
// so its ladder extends to one hour. Explicit ladders keep both collectors
// readable and bounded while preserving useful resolution in their ranges.
const CLAIM_LATENCY_BUCKETS: [f64; 15] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
];
const JOB_DURATION_BUCKETS: [f64; 15] = [
    0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1_200.0, 1_800.0, 3_600.0,
];

fn new_claim_latency_histogram() -> Histogram {
    Histogram::new(CLAIM_LATENCY_BUCKETS)
}

fn new_job_duration_histogram() -> Histogram {
    Histogram::new(JOB_DURATION_BUCKETS)
}

fn new_job_stage_duration_histogram() -> Histogram {
    Histogram::new(
        [0.001, 0.005, 0.01, 0.025, 0.05]
            .into_iter()
            .chain(JOB_DURATION_BUCKETS),
    )
}

/// The stage observations of a single job attempt.
pub trait StageRecorder: Sync {
    fn observe_stage(&self, stage: JobStage, elapsed: Duration);
}

/// Recorder for callers not measuring a claimed job.
pub struct NoopStageRecorder;

impl StageRecorder for NoopStageRecorder {
    fn observe_stage(&self, _: JobStage, _: Duration) {}
}

/// Records a stage's elapsed time on scope exit, including an error return
/// or cancellation. Stages of a job should not overlap.
#[must_use = "keep the guard alive while the stage runs"]
pub struct StageTimer<'a> {
    recorder: &'a dyn StageRecorder,
    stage: JobStage,
    started: Instant,
}

impl<'a> StageTimer<'a> {
    pub fn new(recorder: &'a dyn StageRecorder, stage: JobStage) -> Self {
        Self {
            recorder,
            stage,
            started: Instant::now(),
        }
    }
}

impl Drop for StageTimer<'_> {
    fn drop(&mut self) {
        self.recorder
            .observe_stage(self.stage, self.started.elapsed());
    }
}

/// Time a future as a stage, recording its duration even if cancelled.
pub async fn time_stage<T>(
    recorder: &dyn StageRecorder,
    stage: JobStage,
    future: impl Future<Output = T>,
) -> T {
    let _timer = StageTimer::new(recorder, stage);
    future.await
}

/// The time one job attempt spent in each stage it entered. A stage a
/// job enters more than once (a mirror fetch, then a blob fetch) is one
/// entry holding their sum, so each stage's histogram counts jobs.
#[derive(Default)]
struct StageObservations {
    entries: Vec<(JobStage, Duration)>,
}

impl StageObservations {
    fn add(&mut self, stage: JobStage, elapsed: Duration) {
        match self.entries.iter_mut().find(|(seen, _)| *seen == stage) {
            Some((_, total)) => *total += elapsed,
            None => self.entries.push((stage, elapsed)),
        }
    }

    fn total(&self) -> Duration {
        self.entries.iter().map(|&(_, elapsed)| elapsed).sum()
    }
}

/// An in-flight job duration observation.
pub struct JobTimer {
    metrics: Metrics,
    kind: JobKind,
    started: Instant,
    recorded: bool,
    stages: Mutex<StageObservations>,
}

impl JobTimer {
    /// Record the duration and terminal outcome exactly once.
    pub fn finish(mut self, outcome: JobOutcome) {
        self.record(outcome);
    }

    /// Consume the timer without recording anything: the claim was
    /// released untouched, so there is no job attempt to report.
    pub fn disarm(mut self) {
        self.recorded = true;
    }

    fn record(&mut self, outcome: JobOutcome) {
        let elapsed = self.started.elapsed();
        self.recorded = true;
        let stages = self.stages.get_mut().expect("stage observations poisoned");
        for &(stage, duration) in &stages.entries {
            self.metrics.observe_stage(self.kind, stage, duration);
        }
        self.metrics.observe_stage(
            self.kind,
            JobStage::Other,
            elapsed.saturating_sub(stages.total()),
        );
        self.metrics
            .observe_job(self.kind, outcome, elapsed.as_secs_f64());
    }
}

impl StageRecorder for JobTimer {
    fn observe_stage(&self, stage: JobStage, elapsed: Duration) {
        debug_assert!(
            JobStage::for_kind(self.kind).contains(&stage),
            "{stage:?} is not a stage of {:?} jobs",
            self.kind
        );
        // Buffer until the attempt is reported so disarming also discards
        // any stage observations.
        self.stages
            .lock()
            .expect("stage observations poisoned")
            .add(stage, elapsed);
    }
}

/// A timer dropped by an early error return still reports the attempt:
/// an unsettled escape from the run path is a failure, not a gap in the
/// series.
impl Drop for JobTimer {
    fn drop(&mut self) {
        if !self.recorded {
            self.record(JobOutcome::Failure);
        }
    }
}

#[cfg(test)]
mod tests {
    use prometheus_client::encoding::text::encode;

    use super::*;

    #[test]
    fn registered_collectors_use_typed_job_labels() {
        let mut registry = Registry::default();
        let metrics = Metrics::registered(&mut registry);
        metrics.set_queue_depth(JobKind::Fetch, 3);
        metrics.observe_claim_latency(JobKind::Fetch, 0.25);
        metrics.observe_job(JobKind::Index, JobOutcome::Success, 0.5);

        let mut body = String::new();
        encode(&mut body, &registry).unwrap();
        assert!(body.contains("yggdrasil_job_queue_depth{kind=\"fetch\"} 3"));
        assert!(
            body.contains("yggdrasil_job_outcomes_total{kind=\"index\",outcome=\"success\"} 1")
        );
        assert!(body.contains("yggdrasil_job_claim_latency_seconds_count{kind=\"fetch\"} 1"));
    }

    #[test]
    fn registered_collectors_do_not_publish_unobserved_series() {
        let mut registry = Registry::default();
        let _metrics = Metrics::registered(&mut registry);

        let mut body = String::new();
        encode(&mut body, &registry).unwrap();

        assert!(!body.contains("yggdrasil_job_queue_depth{"));
        assert!(!body.contains("yggdrasil_job_claim_latency_seconds_bucket{"));
        assert!(!body.contains("yggdrasil_job_outcomes_total{"));
        assert!(!body.contains("yggdrasil_job_duration_seconds_bucket{"));
    }

    fn scrape(registry: &Registry) -> String {
        let mut body = String::new();
        encode(&mut body, registry).unwrap();
        body
    }

    fn sample(
        body: &str,
        metric: &str,
        suffix: &str,
        kind: JobKind,
        stage: Option<JobStage>,
    ) -> f64 {
        let kind = kind.as_str();
        let labels = match stage {
            Some(stage) => format!("kind=\"{kind}\",stage=\"{}\"", stage.as_str()),
            None => format!("kind=\"{kind}\""),
        };
        let prefix = format!("{metric}_{suffix}{{{labels}}} ");
        body.lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("missing sample: {prefix}"))
            .parse()
            .unwrap()
    }

    fn stage_sample(body: &str, suffix: &str, kind: JobKind, stage: JobStage) -> f64 {
        sample(body, JOB_STAGE_DURATION_SECONDS, suffix, kind, Some(stage))
    }

    #[test]
    fn all_valid_stage_series_are_exposed_before_observation() {
        let mut registry = Registry::default();
        let _metrics = Metrics::registered(&mut registry);
        let body = scrape(&registry);

        assert_eq!(
            JobStage::for_kind(JobKind::Fetch),
            &[JobStage::Clone, JobStage::Fetch, JobStage::Other]
        );
        assert_eq!(JobStage::for_kind(JobKind::Index).len(), 10);
        for kind in JobKind::ALL {
            for &stage in JobStage::for_kind(kind) {
                assert_eq!(stage_sample(&body, "count", kind, stage), 0.0);
                assert_eq!(stage_sample(&body, "sum", kind, stage), 0.0);
            }
        }
        assert_eq!(
            body.lines()
                .filter(|line| line.starts_with("yggdrasil_job_stage_duration_seconds_count{"))
                .count(),
            13
        );
    }

    fn assert_stage_sum_matches_total(body: &str, kind: JobKind) {
        let stage_sum: f64 = JobStage::for_kind(kind)
            .iter()
            .map(|&stage| stage_sample(body, "sum", kind, stage))
            .sum();
        let total = sample(body, JOB_DURATION_SECONDS, "sum", kind, None);
        assert!((stage_sum - total).abs() < 1e-9, "{stage_sum} != {total}");
        assert_eq!(stage_sample(body, "count", kind, JobStage::Other), 1.0);
        assert!(stage_sample(body, "sum", kind, JobStage::Other) > 0.0);
    }

    #[test]
    fn stage_timings_and_remainder_sum_to_finished_job_duration() {
        let mut registry = Registry::default();
        let metrics = Metrics::registered(&mut registry);
        let mut timer = metrics.start_job(JobKind::Index);
        // Establish a known positive remainder without depending on sleeps.
        timer.started -= Duration::from_secs(1);
        timer.observe_stage(JobStage::Parse, Duration::from_millis(100));
        timer.observe_stage(JobStage::Resolve, Duration::from_millis(200));
        timer.finish(JobOutcome::Success);

        let body = scrape(&registry);
        assert_eq!(
            stage_sample(&body, "sum", JobKind::Index, JobStage::Parse),
            0.1
        );
        assert_eq!(
            stage_sample(&body, "sum", JobKind::Index, JobStage::Resolve),
            0.2
        );
        assert_stage_sum_matches_total(&body, JobKind::Index);
    }

    #[test]
    fn a_stage_entered_twice_is_observed_once_with_the_summed_time() {
        let mut registry = Registry::default();
        let metrics = Metrics::registered(&mut registry);
        let mut timer = metrics.start_job(JobKind::Index);
        timer.started -= Duration::from_secs(1);
        timer.observe_stage(JobStage::Fetch, Duration::from_millis(100));
        timer.observe_stage(JobStage::Archive, Duration::from_millis(50));
        timer.observe_stage(JobStage::Fetch, Duration::from_millis(200));
        timer.finish(JobOutcome::Success);

        let body = scrape(&registry);
        let fetch = |suffix| stage_sample(&body, suffix, JobKind::Index, JobStage::Fetch);
        assert_eq!(fetch("count"), 1.0);
        assert!((fetch("sum") - 0.3).abs() < 1e-9, "{}", fetch("sum"));
        assert_eq!(
            stage_sample(&body, "count", JobKind::Index, JobStage::Archive),
            1.0
        );
        // A stage the job never entered is not observed at all.
        assert_eq!(
            stage_sample(&body, "count", JobKind::Index, JobStage::Clone),
            0.0
        );
        assert_stage_sum_matches_total(&body, JobKind::Index);
    }

    #[test]
    fn dropped_job_timer_reports_observed_stages_and_remainder() {
        let mut registry = Registry::default();
        let metrics = Metrics::registered(&mut registry);
        let mut timer = metrics.start_job(JobKind::Fetch);
        timer.started -= Duration::from_secs(1);
        timer.observe_stage(JobStage::Clone, Duration::from_millis(300));
        drop(timer);

        let body = scrape(&registry);
        assert!(
            body.contains("yggdrasil_job_outcomes_total{kind=\"fetch\",outcome=\"failure\"} 1")
        );
        assert_eq!(
            stage_sample(&body, "sum", JobKind::Fetch, JobStage::Clone),
            0.3
        );
        assert_stage_sum_matches_total(&body, JobKind::Fetch);
    }

    #[test]
    fn disarmed_job_timer_discards_even_observed_stages() {
        let mut registry = Registry::default();
        let metrics = Metrics::registered(&mut registry);
        let before = scrape(&registry);
        let timer = metrics.start_job(JobKind::Fetch);
        timer.observe_stage(JobStage::Clone, Duration::from_millis(100));
        timer.disarm();

        assert_eq!(scrape(&registry), before);
    }

    #[tokio::test]
    async fn timed_future_records_error_and_cancellation() {
        let mut registry = Registry::default();
        let metrics = Metrics::registered(&mut registry);
        let timer = metrics.start_job(JobKind::Index);
        let error = time_stage(&timer, JobStage::Archive, async { Err::<(), _>("failed") }).await;
        assert!(error.is_err());
        {
            let mut future = std::pin::pin!(time_stage(
                &timer,
                JobStage::History,
                std::future::pending::<()>(),
            ));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(future.as_mut().poll(&mut cx).is_pending());
        }
        drop(timer);

        let body = scrape(&registry);
        assert_eq!(
            stage_sample(&body, "count", JobKind::Index, JobStage::Archive),
            1.0
        );
        assert_eq!(
            stage_sample(&body, "count", JobKind::Index, JobStage::History),
            1.0
        );
        assert_stage_sum_matches_total(&body, JobKind::Index);
    }

    #[test]
    fn histogram_ladders_match_each_signal_range() {
        assert_eq!(CLAIM_LATENCY_BUCKETS.last(), Some(&300.0));
        assert_eq!(JOB_DURATION_BUCKETS.last(), Some(&3_600.0));
        assert_eq!(CLAIM_LATENCY_BUCKETS.len(), 15);
        assert_eq!(JOB_DURATION_BUCKETS.len(), 15);
    }

    #[test]
    fn unregistered_collectors_do_not_leak_into_a_registry() {
        let registry = Registry::default();
        let metrics = Metrics::unregistered();
        metrics.set_queue_depth(JobKind::Fetch, 1);
        let mut body = String::new();
        encode(&mut body, &registry).unwrap();
        assert!(!body.contains(JOB_QUEUE_DEPTH));
    }
}

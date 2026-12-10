//! Timing the two blocking phases without letting detached work report time
//! after its job has been cancelled.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use yg_control::{JobStage, StageRecorder};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PassTimings {
    pub(crate) parse: Option<Duration>,
    pub(crate) resolve: Option<Duration>,
}

impl PassTimings {
    fn record(self, recorder: &dyn StageRecorder) {
        if let Some(parse) = self.parse {
            recorder.observe_stage(JobStage::Parse, parse);
        }
        if let Some(resolve) = self.resolve {
            recorder.observe_stage(JobStage::Resolve, resolve);
        }
    }
}

#[derive(Default)]
struct StageInstants {
    parse: Option<Instant>,
    resolve: Option<Instant>,
    end: Option<Instant>,
}

impl StageInstants {
    fn timings(&self) -> PassTimings {
        let end = self.end.unwrap_or_else(Instant::now);
        PassTimings {
            parse: self.parse.map(|start| self.resolve.unwrap_or(end) - start),
            resolve: self.resolve.map(|start| end - start),
        }
    }
}

/// Shared with the blocking task. Snapshots include elapsed time in the
/// active phase if the async caller stops waiting before the task finishes.
#[derive(Default)]
pub(crate) struct PassProgress(Mutex<StageInstants>);

impl PassProgress {
    pub(super) fn start(&self) -> PassClock<'_> {
        self.0.lock().unwrap().parse = Some(Instant::now());
        PassClock(self)
    }

    fn timings(&self) -> PassTimings {
        self.0.lock().unwrap().timings()
    }
}

pub(super) struct PassClock<'a>(&'a PassProgress);

impl PassClock<'_> {
    pub(super) fn start_resolve(&self) {
        self.0.0.lock().unwrap().resolve = Some(Instant::now());
    }

    pub(super) fn finish(&self) -> PassTimings {
        let mut instants = self.0.0.lock().unwrap();
        instants.end.get_or_insert_with(Instant::now);
        instants.timings()
    }
}

impl Drop for PassClock<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Owned by the async caller, not the blocking task: cancellation records
/// only the phases that ran before this job ended. The blocking task can
/// continue, but it never holds the job's recorder.
pub(crate) struct PassRecording<'a> {
    progress: &'a PassProgress,
    recorder: Option<&'a dyn StageRecorder>,
}

impl<'a> PassRecording<'a> {
    pub(crate) fn new(progress: &'a PassProgress, recorder: &'a dyn StageRecorder) -> Self {
        Self {
            progress,
            recorder: Some(recorder),
        }
    }

    pub(crate) fn complete(mut self, timings: PassTimings) {
        timings.record(self.recorder.take().expect("recording not yet completed"));
    }
}

impl Drop for PassRecording<'_> {
    fn drop(&mut self) {
        if let Some(recorder) = self.recorder {
            self.progress.timings().record(recorder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorded(Mutex<Vec<(JobStage, Duration)>>);

    impl StageRecorder for Recorded {
        fn observe_stage(&self, stage: JobStage, elapsed: Duration) {
            self.0.lock().unwrap().push((stage, elapsed));
        }
    }

    #[test]
    fn cancellation_during_resolution_records_both_phases_once() {
        let progress = PassProgress::default();
        let recorder = Recorded::default();
        let recording = PassRecording::new(&progress, &recorder);
        let clock = progress.start();
        clock.start_resolve();

        // The waiter can disappear while the blocking pass keeps running.
        drop(recording);
        let timings = clock.finish();
        let recorded = recorder.0.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0], (JobStage::Parse, timings.parse.unwrap()));
        assert_eq!(recorded[1].0, JobStage::Resolve);
        assert!(recorded[1].1 <= timings.resolve.unwrap());
    }

    #[test]
    fn failed_parse_records_parse_but_not_resolve() {
        let progress = PassProgress::default();
        let recorder = Recorded::default();
        let recording = PassRecording::new(&progress, &recorder);
        assert!(
            crate::pass::timed_syntactic_pass(
                &tempfile::tempdir().unwrap().path().join("absent"),
                &progress
            )
            .is_err()
        );
        drop(recording);

        let recorded = recorder.0.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, JobStage::Parse);
    }

    #[test]
    fn completed_recording_does_not_report_again_on_drop() {
        let progress = PassProgress::default();
        let recorder = Recorded::default();
        let recording = PassRecording::new(&progress, &recorder);
        let clock = progress.start();
        clock.start_resolve();
        let timings = clock.finish();
        recording.complete(timings);

        assert_eq!(
            *recorder.0.lock().unwrap(),
            [
                (JobStage::Parse, timings.parse.unwrap()),
                (JobStage::Resolve, timings.resolve.unwrap()),
            ]
        );
    }
}

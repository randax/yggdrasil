//! Typed errors for the Shard cache read path.

use crate::cache::CacheCapacity;
use crate::manifest::SCHEMA_VERSION;

/// A single cache artifact cannot fit under the configured byte ceiling.
#[derive(Debug)]
pub struct CacheArtifactTooLarge {
    pub artifact_bytes: u64,
    pub capacity: CacheCapacity,
}

impl std::fmt::Display for CacheArtifactTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Shard cache artifact is {} bytes, exceeding the configured {}-byte capacity",
            self.artifact_bytes,
            self.capacity.bytes()
        )
    }
}

impl std::error::Error for CacheArtifactTooLarge {}

/// Pinned query artifacts leave insufficient unpinned space for a new one.
#[derive(Debug)]
pub struct CacheCapacityUnavailable {
    pub artifact_bytes: u64,
    pub capacity: CacheCapacity,
    pub(super) release_generation: u64,
}

impl std::fmt::Display for CacheCapacityUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Shard cache cannot retain a {}-byte artifact within its {}-byte capacity while query artifacts are in use",
            self.artifact_bytes,
            self.capacity.bytes()
        )
    }
}

impl std::error::Error for CacheCapacityUnavailable {}

/// A revision whose manifest is not in object storage — distinct from
/// transport or corruption errors because callers holding the revision
/// from a client (a pagination cursor) must answer "your cursor
/// expired", not "the server broke". Detect with
/// `err.downcast_ref::<RevisionMissing>()`.
#[derive(Debug)]
pub struct RevisionMissing {
    pub revision: String,
}

impl std::fmt::Display for RevisionMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no Shard published for revision {}", self.revision)
    }
}

impl std::error::Error for RevisionMissing {}

/// A revision published under a different [`SCHEMA_VERSION`] than this
/// binary reads — a pre-deploy Shard met post-deploy code. Distinct
/// from corruption errors because callers can say something useful: a
/// pinned pagination cursor has expired, and a current pointer is
/// re-indexed at worker boot (the queue is populated from the same
/// revision-suffix check), so "try again shortly" is true. Detect with
/// `err.downcast_ref::<SchemaOutdated>()`.
#[derive(Debug)]
pub struct SchemaOutdated {
    pub revision: String,
    pub schema_version: u32,
}

impl std::fmt::Display for SchemaOutdated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "revision {} was published under schema v{}; this server reads v{SCHEMA_VERSION}",
            self.revision, self.schema_version
        )
    }
}

impl std::error::Error for SchemaOutdated {}

#[derive(Debug)]
pub(super) struct SegmentNeedsManifestRefresh {
    pub(super) revision: String,
    pub(super) message: String,
    pub(super) missing: bool,
}

impl std::fmt::Display for SegmentNeedsManifestRefresh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SegmentNeedsManifestRefresh {}

pub(super) fn public_segment_error(error: anyhow::Error) -> anyhow::Error {
    match error.downcast_ref::<SegmentNeedsManifestRefresh>() {
        Some(refresh) if refresh.missing => anyhow::Error::new(RevisionMissing {
            revision: refresh.revision.clone(),
        }),
        _ => error,
    }
}

//! Tree-sitter syntactic indexing, history ingestion, and worker orchestration.

mod checkout;
mod extraction_cache;
mod gc;
mod history;
mod history_build;
mod metrics;
mod mirror_read;
mod pass;
mod reconcile;
mod resolve;
mod shard_lifecycle;
mod worker;

pub use history::extract_history;
pub use metrics::Metrics;
pub use pass::syntactic_pass;
#[cfg(feature = "contract")]
pub use shard_lifecycle::contract;
pub use worker::IndexWorker;

use anyhow::ensure;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use sha2::{Digest, Sha256};

use crate::pass::FileExtraction;

use super::ExtractionKey;

const FORMAT_VERSION: u32 = 1;

/// Verify the exact encoded payload before decoding it. RawValue retains
/// that JSON unchanged, rather than reserializing parsed (possibly damaged)
/// facts to compute a checksum.
#[derive(Serialize, Deserialize)]
struct Entry<'a> {
    format: u32,
    key: ExtractionKey,
    digest: [u8; 32],
    #[serde(borrow)]
    payload: &'a RawValue,
}

pub(super) fn encode(key: &ExtractionKey, extraction: &FileExtraction) -> anyhow::Result<Vec<u8>> {
    let payload = to_raw_value(extraction)?;
    let entry = Entry {
        format: FORMAT_VERSION,
        key: *key,
        digest: Sha256::digest(payload.get().as_bytes()).into(),
        payload: &payload,
    };
    Ok(serde_json::to_vec(&entry)?)
}

pub(super) fn decode(bytes: &[u8], key: &ExtractionKey) -> anyhow::Result<FileExtraction> {
    let entry: Entry<'_> = serde_json::from_slice(bytes)?;
    ensure!(
        entry.format == FORMAT_VERSION,
        "unknown extraction cache format"
    );
    ensure!(entry.key == *key, "extraction cache key mismatch");
    let actual: [u8; 32] = Sha256::digest(entry.payload.get().as_bytes()).into();
    ensure!(
        entry.digest == actual,
        "extraction cache payload digest mismatch"
    );
    Ok(serde_json::from_str(entry.payload.get())?)
}

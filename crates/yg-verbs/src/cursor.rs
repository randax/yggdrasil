//! Short handles for server-held Verb continuations.

use std::{fmt, future::Future, pin::Pin, str::FromStr};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use yg_control::ControlPlane;

pub use yg_control::cursors::{CursorBinding, CursorVerb, Requester, ViewFingerprint};

mod state;
pub use state::{CursorState, HistoryCursor, NeighborsCursor, SearchCursor};
pub(crate) use state::{SearchKind, SearchMode};

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::MemoryCursorStore;

const HANDLE_BYTES: usize = 16;
const HANDLE_LENGTH: usize = 22;

/// A canonical base64url handle with 128 bits of randomness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorHandle([u8; HANDLE_BYTES]);

impl CursorHandle {
    fn generate() -> anyhow::Result<Self> {
        let mut bytes = [0; HANDLE_BYTES];
        getrandom::fill(&mut bytes)
            .map_err(|error| anyhow::anyhow!("generating cursor handle: {error}"))?;
        Ok(Self(bytes))
    }

    fn digest(self) -> [u8; 32] {
        Sha256::digest(self.to_string().as_bytes()).into()
    }
}

impl FromStr for CursorHandle {
    type Err = InvalidCursor;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.len() != HANDLE_LENGTH {
            return Err(InvalidCursor);
        }
        let mut bytes = [0; HANDLE_BYTES];
        let len = URL_SAFE_NO_PAD
            .decode_slice(value, &mut bytes)
            .map_err(|_| InvalidCursor)?;
        if len != HANDLE_BYTES {
            return Err(InvalidCursor);
        }
        Ok(Self(bytes))
    }
}

impl fmt::Display for CursorHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(
            &base64::display::Base64Display::new(&self.0, &URL_SAFE_NO_PAD),
            formatter,
        )
    }
}

impl Serialize for CursorHandle {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for CursorHandle {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("invalid cursor")]
pub struct InvalidCursor;

/// A cursor read from a request. Preserve the typed parse error so every
/// transport can report it through its Verb error path.
#[derive(Clone, Copy, Debug, JsonSchema)]
#[schemars(transparent)]
pub struct CursorInput(#[schemars(with = "String")] Result<CursorHandle, InvalidCursor>);

impl From<CursorHandle> for CursorInput {
    fn from(handle: CursorHandle) -> Self {
        Self(Ok(handle))
    }
}

impl Serialize for CursorInput {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CursorInput {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(String::deserialize(deserializer)?.parse()))
    }
}

pub type CursorStoreFuture<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'a>>;

/// Store a typed continuation and read it back under its original binding.
/// A missing, expired, or differently bound handle returns `None`.
pub trait CursorStore: Send + Sync {
    fn mint<'a>(
        &'a self,
        binding: &'a CursorBinding,
        state: CursorState,
    ) -> CursorStoreFuture<'a, CursorHandle>;

    fn resume<'a>(
        &'a self,
        binding: &'a CursorBinding,
        handle: CursorHandle,
    ) -> CursorStoreFuture<'a, Option<CursorState>>;
}

/// Shared control-plane storage, independent of any API process.
pub struct PostgresCursorStore {
    control: ControlPlane,
}

impl PostgresCursorStore {
    pub fn new(control: ControlPlane) -> Self {
        Self { control }
    }
}

impl CursorStore for PostgresCursorStore {
    fn mint<'a>(
        &'a self,
        binding: &'a CursorBinding,
        state: CursorState,
    ) -> CursorStoreFuture<'a, CursorHandle> {
        Box::pin(async move {
            anyhow::ensure!(
                binding.verb == state.verb(),
                "cursor state does not match its Verb"
            );
            for _ in 0..3 {
                let handle = CursorHandle::generate()?;
                if self
                    .control
                    .insert_cursor(&handle.digest(), binding, &state)
                    .await?
                {
                    return Ok(handle);
                }
            }
            anyhow::bail!("could not allocate a unique cursor handle")
        })
    }

    fn resume<'a>(
        &'a self,
        binding: &'a CursorBinding,
        handle: CursorHandle,
    ) -> CursorStoreFuture<'a, Option<CursorState>> {
        Box::pin(async move {
            Ok(self
                .control
                .resume_cursor(&handle.digest(), binding)
                .await?)
        })
    }
}

pub(crate) fn binding(requester: Requester, verb: CursorVerb) -> CursorBinding {
    CursorBinding {
        requester,
        view: ViewFingerprint::all_indexed_repositories(),
        verb,
    }
}

pub(crate) async fn resume(
    store: &dyn CursorStore,
    binding: &CursorBinding,
    input: Option<CursorInput>,
) -> Result<Option<CursorState>, crate::VerbError> {
    let Some(CursorInput(handle)) = input else {
        return Ok(None);
    };
    let handle = handle.map_err(crate::VerbError::InvalidCursor)?;
    let state = store
        .resume(binding, handle)
        .await
        .map_err(crate::VerbError::Internal)?
        .ok_or(crate::VerbError::ExpiredCursor)?;
    if state.verb() != binding.verb {
        return Err(crate::VerbError::ExpiredCursor);
    }
    Ok(Some(state))
}

//! Short handles for server-held Verb continuations.

use std::{fmt, future::Future, pin::Pin, str::FromStr};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use thiserror::Error;
use yg_control::cursors::{CursorBinding, CursorReadError, CursorVerb, ViewFingerprint};
use yg_control::{ControlPlane, Requester};

use crate::VerbError;

mod state;
pub(crate) use state::SearchMode;
pub use state::{CursorState, HistoryCursor, NeighborsCursor, SearchCursor};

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
pub type CursorResumeFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<Option<T>, VerbError>> + Send + 'a>>;

/// Store a typed continuation and read it back under its original binding.
/// An absent input returns `None`. A missing, expired, or differently bound
/// handle returns `VerbError::ExpiredCursor`.
pub trait CursorStore: Send + Sync {
    fn mint<'a>(
        &'a self,
        requester: &'a Requester,
        state: CursorState,
    ) -> CursorStoreFuture<'a, CursorHandle>;

    fn resume_neighbors<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, NeighborsCursor>;

    fn resume_history<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, HistoryCursor>;

    fn resume_search<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, SearchCursor>;
}

/// Shared control-plane storage, independent of any API process.
pub struct PostgresCursorStore {
    control: ControlPlane,
}

impl PostgresCursorStore {
    pub fn new(control: ControlPlane) -> Self {
        Self { control }
    }

    async fn resume_state<T: DeserializeOwned + Send + Unpin + 'static>(
        &self,
        requester: &Requester,
        verb: CursorVerb,
        input: Option<CursorInput>,
    ) -> Result<Option<T>, VerbError> {
        resume(input, async move |handle| {
            let binding = binding(requester, verb);
            match self.control.resume_cursor(&handle.digest(), &binding).await {
                Ok(state) => Ok(state),
                Err(CursorReadError::InvalidState) => {
                    tracing::warn!(?verb, "stored cursor state could not be decoded");
                    Ok(None)
                }
                Err(CursorReadError::Database(error)) => Err(error.into()),
            }
        })
        .await
    }
}

impl CursorStore for PostgresCursorStore {
    fn mint<'a>(
        &'a self,
        requester: &'a Requester,
        state: CursorState,
    ) -> CursorStoreFuture<'a, CursorHandle> {
        Box::pin(async move {
            let binding = binding(requester, state.verb());
            for _ in 0..3 {
                let handle = CursorHandle::generate()?;
                if self
                    .control
                    .insert_cursor(&handle.digest(), &binding, &state)
                    .await?
                {
                    return Ok(handle);
                }
            }
            anyhow::bail!("could not allocate a unique cursor handle")
        })
    }

    fn resume_neighbors<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, NeighborsCursor> {
        Box::pin(self.resume_state(requester, CursorVerb::Neighbors, input))
    }

    fn resume_history<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, HistoryCursor> {
        Box::pin(self.resume_state(requester, CursorVerb::History, input))
    }

    fn resume_search<'a>(
        &'a self,
        requester: &'a Requester,
        input: Option<CursorInput>,
    ) -> CursorResumeFuture<'a, SearchCursor> {
        Box::pin(self.resume_state(requester, CursorVerb::Search, input))
    }
}

fn binding(requester: &Requester, verb: CursorVerb) -> CursorBinding {
    CursorBinding {
        requester: requester.clone(),
        view: ViewFingerprint::all_indexed_repositories(),
        verb,
    }
}

async fn resume<T>(
    input: Option<CursorInput>,
    find: impl AsyncFnOnce(CursorHandle) -> anyhow::Result<Option<T>>,
) -> Result<Option<T>, VerbError> {
    let Some(CursorInput(handle)) = input else {
        return Ok(None);
    };
    let handle = handle.map_err(VerbError::InvalidCursor)?;
    find(handle)
        .await
        .map_err(VerbError::Internal)?
        .map(Some)
        .ok_or(VerbError::ExpiredCursor)
}

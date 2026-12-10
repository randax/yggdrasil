//! SHA-256 digests for Shard artifacts.

use anyhow::Context;
use sha2::{Digest, Sha256};

/// The one digest the Shard layout uses, writer and reader alike:
/// lowercase hex SHA-256.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Hash a whole segment off the runtime threads — as blocking as
/// building one — handing the bytes back beside their digest: the one
/// verification every cache path runs.
pub(super) async fn digest_off_thread<B: AsRef<[u8]> + Send + 'static>(
    bytes: B,
) -> anyhow::Result<(B, String)> {
    tokio::task::spawn_blocking(move || {
        let digest = sha256_hex(bytes.as_ref());
        (bytes, digest)
    })
    .await
    .context("segment verification task panicked")
}

pub(super) async fn digest_file(path: &std::path::Path) -> std::io::Result<String> {
    use tokio::io::AsyncReadExt;

    let mut file = tokio::fs::File::open(path).await?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}

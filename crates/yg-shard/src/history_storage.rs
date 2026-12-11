//! Revision-local storage for unserved history facts.

use anyhow::Context;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{CommitSha, HistoryFacts, history_facts_key};

/// The facts format evolves independently of the served Shard schema.
const FORMAT_VERSION: u32 = 1;
const DIGEST_BYTES: usize = 32;

/// Including the revision identity inside the digest prevents a foreign but
/// otherwise intact object's facts from being used as the range's base.
#[derive(Serialize, Deserialize)]
struct Envelope<F> {
    version: u32,
    repo_id: i64,
    revision: String,
    head: CommitSha,
    facts: F,
}

/// Wire format: the raw SHA-256 digest followed by zstd-compressed JSON.
fn pack(envelope: &Envelope<impl Serialize>) -> anyhow::Result<Vec<u8>> {
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3)?;
    serde_json::to_writer(&mut encoder, envelope)?;
    let compressed = encoder.finish()?;
    let mut bytes = Vec::with_capacity(DIGEST_BYTES + compressed.len());
    bytes.extend_from_slice(&Sha256::digest(&compressed));
    bytes.extend_from_slice(&compressed);
    Ok(bytes)
}

fn encode(
    repo_id: i64,
    revision: &str,
    head: &CommitSha,
    facts: &HistoryFacts,
) -> anyhow::Result<Vec<u8>> {
    pack(&Envelope {
        version: FORMAT_VERSION,
        repo_id,
        revision: revision.into(),
        head: head.clone(),
        facts,
    })
}

fn decode(
    bytes: &[u8],
    repo_id: i64,
    revision: &str,
    head: &CommitSha,
) -> anyhow::Result<HistoryFacts> {
    let (digest, compressed) = bytes
        .split_at_checked(DIGEST_BYTES)
        .context("truncated history facts object")?;
    anyhow::ensure!(
        digest == Sha256::digest(compressed).as_slice(),
        "history facts digest mismatch"
    );
    let decoder = zstd::stream::read::Decoder::new(compressed)?;
    let envelope: Envelope<HistoryFacts> = serde_json::from_reader(decoder)?;
    anyhow::ensure!(
        envelope.version == FORMAT_VERSION,
        "unsupported history facts format version {}",
        envelope.version
    );
    anyhow::ensure!(
        envelope.repo_id == repo_id && envelope.revision == revision && &envelope.head == head,
        "history facts object does not describe the expected revision"
    );
    Ok(envelope.facts)
}

/// Read the prior revision's private facts, checking its identity and digest.
/// Absence is normal (older builds, shallow mirrors); callers fall back to a
/// full history walk on absence or any error.
pub async fn read_history_facts(
    store: &dyn ObjectStore,
    repo_id: i64,
    revision: &str,
    head: &CommitSha,
) -> anyhow::Result<Option<HistoryFacts>> {
    let key = history_facts_key(repo_id, revision);
    let bytes = match store.get(&key.into()).await {
        Ok(result) => result.bytes().await.context("downloading history facts")?,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(error).context("reading history facts"),
    };
    let revision = revision.to_owned();
    let head = head.clone();
    let facts = tokio::task::spawn_blocking(move || decode(&bytes, repo_id, &revision, &head))
        .await
        .context("history facts decoding task panicked")??;
    Ok(Some(facts))
}

/// Write private facts before the manifest, with the same create-only
/// contract as the served segments. A previous attempt's facts are immutable.
pub(super) async fn write_history_facts(
    store: &dyn ObjectStore,
    repo_id: i64,
    revision: &str,
    head: &CommitSha,
    facts: HistoryFacts,
) -> anyhow::Result<()> {
    let key = history_facts_key(repo_id, revision);
    let revision = revision.to_owned();
    let head = head.clone();
    let bytes = tokio::task::spawn_blocking(move || encode(repo_id, &revision, &head, &facts))
        .await
        .context("history facts encoding task panicked")??;
    let create_only = PutOptions {
        mode: PutMode::Create,
        ..Default::default()
    };
    match store.put_opts(&key.into(), bytes.into(), create_only).await {
        Ok(_) | Err(object_store::Error::AlreadyExists { .. }) => Ok(()),
        Err(error) => Err(error).context("uploading history facts"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CommitFact, Graph, Manifest, delete_shard, manifest_key, prepare_shard, publish_shard,
    };

    const REPO_ID: i64 = 37;
    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn example_facts() -> HistoryFacts {
        HistoryFacts {
            commits: vec![CommitFact {
                sha: CommitSha::try_from(HEAD).unwrap(),
                committed_at: 42,
                author_name: "Author".into(),
                author_email: "author@example.com".into(),
                subject: "Rename a file".into(),
                paths: vec!["old.rs".into(), "new.rs".into()],
            }],
        }
    }

    #[test]
    fn history_object_round_trips_and_binds_identity() {
        let facts = example_facts();
        let head = CommitSha::try_from(HEAD).unwrap();
        let bytes = encode(REPO_ID, "revision", &head, &facts).unwrap();
        assert_eq!(decode(&bytes, REPO_ID, "revision", &head).unwrap(), facts);
        assert!(decode(&bytes, REPO_ID + 1, "revision", &head).is_err());
        assert!(decode(&bytes, REPO_ID, "different-revision", &head).is_err());
        let different_head =
            CommitSha::try_from("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        assert!(decode(&bytes, REPO_ID, "revision", &different_head).is_err());
    }

    #[test]
    fn rejects_corrupted_or_truncated_objects() {
        let head = CommitSha::try_from(HEAD).unwrap();
        let mut bytes = encode(REPO_ID, "rev", &head, &example_facts()).unwrap();
        assert!(decode(&bytes[..bytes.len() - 1], REPO_ID, "rev", &head).is_err());
        let last = bytes.last_mut().unwrap();
        *last ^= 1;
        assert!(decode(&bytes, REPO_ID, "rev", &head).is_err());
        assert!(decode(&bytes[..20], REPO_ID, "rev", &head).is_err());
    }

    #[test]
    fn rejects_a_valid_object_with_an_unknown_format_version() {
        let head = CommitSha::try_from(HEAD).unwrap();
        let envelope = Envelope {
            version: FORMAT_VERSION + 1,
            repo_id: REPO_ID,
            revision: "rev".into(),
            head: head.clone(),
            facts: example_facts(),
        };
        let bytes = pack(&envelope).unwrap();
        assert!(decode(&bytes, REPO_ID, "rev", &head).is_err());
    }

    #[tokio::test]
    async fn facts_are_create_only() {
        let store = object_store::memory::InMemory::new();
        let head = CommitSha::try_from(HEAD).unwrap();
        let facts = example_facts();
        write_history_facts(&store, REPO_ID, "rev", &head, facts.clone())
            .await
            .unwrap();

        let mut replacement = facts.clone();
        replacement.commits[0].subject = "Different subject".into();
        write_history_facts(&store, REPO_ID, "rev", &head, replacement)
            .await
            .unwrap();

        assert_eq!(
            read_history_facts(&store, REPO_ID, "rev", &head)
                .await
                .unwrap(),
            Some(facts)
        );
    }

    #[tokio::test]
    async fn publication_keeps_facts_private_and_deletes_them_with_the_revision() {
        let store = object_store::memory::InMemory::new();
        let head = CommitSha::try_from(HEAD).unwrap();
        let facts = example_facts();
        let prepared = prepare_shard(Graph::default(), Vec::new())
            .await
            .unwrap()
            .with_history_facts(Some(facts.clone()));
        let published = publish_shard(&store, REPO_ID, HEAD, prepared)
            .await
            .unwrap();
        let revision = &published.revision;

        assert_eq!(
            read_history_facts(&store, REPO_ID, revision, &head)
                .await
                .unwrap(),
            Some(facts)
        );
        let bytes = store
            .get(&manifest_key(REPO_ID, revision).into())
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(manifest.segments.len(), 2);

        delete_shard(&store, REPO_ID, revision).await.unwrap();
        assert_eq!(
            read_history_facts(&store, REPO_ID, revision, &head)
                .await
                .unwrap(),
            None
        );
    }
}

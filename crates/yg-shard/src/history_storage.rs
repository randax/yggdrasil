//! Revision-local storage for unserved history facts.

use anyhow::Context;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yg_oid::ObjectId;
use yg_revision::Revision;

use crate::{HistoryFacts, history_facts_key};

/// The facts format evolves independently of the served Shard schema.
const FORMAT_VERSION: u32 = 1;
const DIGEST_BYTES: usize = 32;

/// The revision a facts object was built for. It names the object's key
/// and is stored inside it, so facts are only ever read back as the
/// history of exactly this repo, revision and head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFactsId {
    pub repo_id: i64,
    pub revision: Revision,
    pub head: ObjectId,
}

impl HistoryFactsId {
    fn key(&self) -> String {
        history_facts_key(self.repo_id, &self.revision)
    }
}

/// Including the revision identity inside the digest prevents a foreign but
/// otherwise intact object's facts from being used as the range's base.
#[derive(Serialize, Deserialize)]
struct Envelope<F> {
    version: u32,
    #[serde(flatten)]
    id: HistoryFactsId,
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

fn encode(id: &HistoryFactsId, facts: &HistoryFacts) -> anyhow::Result<Vec<u8>> {
    pack(&Envelope {
        version: FORMAT_VERSION,
        id: id.clone(),
        facts,
    })
}

fn decode(bytes: &[u8], id: &HistoryFactsId) -> anyhow::Result<HistoryFacts> {
    let (digest, compressed) = bytes
        .split_at_checked(DIGEST_BYTES)
        .context("truncated history facts object")?;
    anyhow::ensure!(
        digest == Sha256::digest(compressed).as_slice(),
        "history facts digest mismatch"
    );
    // serde_json pulls single bytes from its reader; without the buffer
    // every one of them would be a call into the decompressor.
    let decoder = std::io::BufReader::new(zstd::stream::read::Decoder::new(compressed)?);
    let envelope: Envelope<HistoryFacts> = serde_json::from_reader(decoder)?;
    anyhow::ensure!(
        envelope.version == FORMAT_VERSION,
        "unsupported history facts format version {}",
        envelope.version
    );
    anyhow::ensure!(
        &envelope.id == id,
        "history facts object does not describe the expected revision"
    );
    Ok(envelope.facts)
}

/// Read the prior revision's private facts, checking its identity and digest.
/// Absence is normal (older builds, shallow mirrors); callers fall back to a
/// full history walk on absence or any error.
pub async fn read_history_facts(
    store: &dyn ObjectStore,
    id: &HistoryFactsId,
) -> anyhow::Result<Option<HistoryFacts>> {
    let bytes = match store.get(&id.key().into()).await {
        Ok(result) => result.bytes().await.context("downloading history facts")?,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(error).context("reading history facts"),
    };
    let id = id.clone();
    let facts = tokio::task::spawn_blocking(move || decode(&bytes, &id))
        .await
        .context("history facts decoding task panicked")??;
    Ok(Some(facts))
}

/// Write private facts before the manifest, with the same create-only
/// contract as the served segments. A previous attempt's facts are immutable.
pub(super) async fn write_history_facts(
    store: &dyn ObjectStore,
    id: HistoryFactsId,
    facts: HistoryFacts,
) -> anyhow::Result<()> {
    let key = id.key();
    let bytes = tokio::task::spawn_blocking(move || encode(&id, &facts))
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

    fn id(repo_id: i64, revision: &str, head: &str) -> HistoryFactsId {
        HistoryFactsId {
            repo_id,
            revision: Revision::try_from(revision).unwrap(),
            head: ObjectId::try_from(head).unwrap(),
        }
    }

    fn example_commit(subject: &str) -> CommitFact {
        CommitFact {
            sha: ObjectId::try_from(HEAD).unwrap(),
            committed_at: 42,
            author_name: "Author".into(),
            author_email: "author@example.com".into(),
            subject: subject.into(),
            paths: ["old.rs", "new.rs"]
                .map(|path| crate::RepoPath::try_from(path).unwrap())
                .into(),
        }
    }

    fn example_facts() -> HistoryFacts {
        HistoryFacts::new(vec![example_commit("Rename a file")])
    }

    #[test]
    fn history_facts_id_serializes_revision_as_a_validated_string() {
        let id = id(REPO_ID, "revision", HEAD);
        let expected = serde_json::json!({
            "repo_id": REPO_ID,
            "revision": "revision",
            "head": HEAD,
        });
        assert_eq!(serde_json::to_value(&id).unwrap(), expected);
        assert_eq!(
            serde_json::from_value::<HistoryFactsId>(expected).unwrap(),
            id
        );

        let invalid = serde_json::json!({
            "repo_id": REPO_ID,
            "revision": "../revision",
            "head": HEAD,
        });
        assert!(serde_json::from_value::<HistoryFactsId>(invalid).is_err());
    }

    #[test]
    fn history_object_round_trips_and_binds_identity() {
        let facts = example_facts();
        let bytes = encode(&id(REPO_ID, "revision", HEAD), &facts).unwrap();
        assert_eq!(
            decode(&bytes, &id(REPO_ID, "revision", HEAD)).unwrap(),
            facts
        );
        assert!(decode(&bytes, &id(REPO_ID + 1, "revision", HEAD)).is_err());
        assert!(decode(&bytes, &id(REPO_ID, "different-revision", HEAD)).is_err());
        let different_head = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert!(decode(&bytes, &id(REPO_ID, "revision", different_head)).is_err());
    }

    #[test]
    fn rejects_corrupted_or_truncated_objects() {
        let id = id(REPO_ID, "rev", HEAD);
        let mut bytes = encode(&id, &example_facts()).unwrap();
        assert!(decode(&bytes[..bytes.len() - 1], &id).is_err());
        let last = bytes.last_mut().unwrap();
        *last ^= 1;
        assert!(decode(&bytes, &id).is_err());
        assert!(decode(&bytes[..20], &id).is_err());
    }

    #[test]
    fn rejects_a_valid_object_with_an_unknown_format_version() {
        let id = id(REPO_ID, "rev", HEAD);
        let envelope = Envelope {
            version: FORMAT_VERSION + 1,
            id: id.clone(),
            facts: example_facts(),
        };
        let bytes = pack(&envelope).unwrap();
        assert!(decode(&bytes, &id).is_err());
    }

    #[tokio::test]
    async fn facts_are_create_only() {
        let store = object_store::memory::InMemory::new();
        let id = id(REPO_ID, "rev", HEAD);
        let facts = example_facts();
        write_history_facts(&store, id.clone(), facts.clone())
            .await
            .unwrap();

        let replacement = HistoryFacts::new(vec![example_commit("Different subject")]);
        write_history_facts(&store, id.clone(), replacement)
            .await
            .unwrap();

        assert_eq!(read_history_facts(&store, &id).await.unwrap(), Some(facts));
    }

    #[tokio::test]
    async fn publication_keeps_facts_private_and_deletes_them_with_the_revision() {
        let store = object_store::memory::InMemory::new();
        let facts = example_facts();
        let prepared = prepare_shard(Graph::default(), Vec::new())
            .await
            .unwrap()
            .with_history_facts(Some(facts.clone()));
        let head = ObjectId::try_from(HEAD).unwrap();
        let published = publish_shard(&store, REPO_ID, &head, prepared)
            .await
            .unwrap();
        let revision = &published.revision;
        let id = HistoryFactsId {
            repo_id: REPO_ID,
            revision: revision.clone(),
            head,
        };

        assert_eq!(read_history_facts(&store, &id).await.unwrap(), Some(facts));
        let bytes = store
            .get(&manifest_key(REPO_ID, revision.as_str()).into())
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(manifest.segments.len(), 2);

        delete_shard(&store, REPO_ID, revision.as_str())
            .await
            .unwrap();
        assert_eq!(read_history_facts(&store, &id).await.unwrap(), None);
    }
}

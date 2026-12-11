use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// SHA-256 of the actual parsed bytes, not the Git object id: archive
/// attributes such as export-subst can change the bytes in the checkout.
/// Identical content, including at another path, shares an extraction.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct ContentId([u8; 32]);

impl ContentId {
    fn from_bytes(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

/// A grammar's identity covers both the runtime and the grammar crate,
/// each as the lock file pins it (version plus checksum, or source for a
/// git override). Tree-sitter's optional metadata relies on the grammar
/// author, and its ABI version only measures parser/runtime compatibility.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct GrammarIdentity([u8; 32]);

impl GrammarIdentity {
    pub(crate) fn new(runtime: &str, grammar: &str) -> Self {
        let mut digest = Sha256::new();
        digest.update(runtime);
        digest.update([0]);
        digest.update(grammar);
        Self(digest.finalize().into())
    }
}

/// Distinct parsers, not the language families used for name resolution.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum LanguagePackId {
    Go,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Rust,
    Java,
}

impl LanguagePackId {
    fn grammar(self) -> GrammarIdentity {
        let grammar = match self {
            Self::Go => env!("YG_GO_GRAMMAR_IDENTITY"),
            Self::TypeScript | Self::Tsx => env!("YG_TYPESCRIPT_GRAMMAR_IDENTITY"),
            Self::JavaScript => env!("YG_JAVASCRIPT_GRAMMAR_IDENTITY"),
            Self::Python => env!("YG_PYTHON_GRAMMAR_IDENTITY"),
            Self::Rust => env!("YG_RUST_GRAMMAR_IDENTITY"),
            Self::Java => env!("YG_JAVA_GRAMMAR_IDENTITY"),
        };
        GrammarIdentity::new(env!("YG_TREE_SITTER_IDENTITY"), grammar)
    }
}

/// Everything besides the source bytes that decides what an extraction
/// contains. Constant for a language pack in one build, so it is computed
/// once when the pack loads rather than per file.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ExtractorIdentity {
    pub(super) pack: LanguagePackId,
    pub(super) extractor_version: u32,
    pub(super) grammar: GrammarIdentity,
    pub(super) schema_version: u32,
}

impl ExtractorIdentity {
    /// The identity of `pack`'s extractor as compiled into this build.
    pub(crate) fn of(pack: LanguagePackId, extractor_version: u32) -> Self {
        Self {
            pack,
            extractor_version,
            grammar: pack.grammar(),
            schema_version: yg_shard::SCHEMA_VERSION,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ExtractionKey {
    content: ContentId,
    extractor: ExtractorIdentity,
}

impl ExtractionKey {
    /// The key of what `extractor` yields for exactly these bytes.
    pub(crate) fn for_source(extractor: &ExtractorIdentity, source: &[u8]) -> Self {
        Self {
            content: ContentId::from_bytes(source),
            extractor: *extractor,
        }
    }

    pub(super) fn filename(&self) -> serde_json::Result<String> {
        let digest = Sha256::digest(serde_json::to_vec(self)?);
        Ok(format!("{}.json", hex::encode(digest)))
    }
}

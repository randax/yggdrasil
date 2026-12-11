use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// SHA-256 of the actual parsed bytes, not the Git object id: archive
/// attributes such as export-subst can change the bytes in the checkout.
/// Identical content, including at another path, shares an extraction.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ContentId([u8; 32]);

impl ContentId {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

/// A grammar identity includes both the runtime and grammar crate's resolved
/// versions. Tree-sitter's optional metadata relies on the grammar author,
/// and its ABI version only measures parser/runtime compatibility.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct GrammarVersion([u8; 32]);

impl GrammarVersion {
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
    pub(crate) fn grammar_version(self) -> GrammarVersion {
        let grammar = match self {
            Self::Go => env!("YG_GO_GRAMMAR_VERSION"),
            Self::TypeScript | Self::Tsx => env!("YG_TYPESCRIPT_GRAMMAR_VERSION"),
            Self::JavaScript => env!("YG_JAVASCRIPT_GRAMMAR_VERSION"),
            Self::Python => env!("YG_PYTHON_GRAMMAR_VERSION"),
            Self::Rust => env!("YG_RUST_GRAMMAR_VERSION"),
            Self::Java => env!("YG_JAVA_GRAMMAR_VERSION"),
        };
        GrammarVersion::new(env!("YG_TREE_SITTER_VERSION"), grammar)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ExtractionKey {
    content: ContentId,
    pack: LanguagePackId,
    extractor_version: u32,
    grammar_version: GrammarVersion,
    schema_version: u32,
}

impl ExtractionKey {
    pub(crate) fn new(
        content: ContentId,
        pack: LanguagePackId,
        extractor_version: u32,
        grammar_version: GrammarVersion,
        schema_version: u32,
    ) -> Self {
        Self {
            content,
            pack,
            extractor_version,
            grammar_version,
            schema_version,
        }
    }

    pub(super) fn filename(&self) -> serde_json::Result<String> {
        let digest = Sha256::digest(serde_json::to_vec(self)?);
        Ok(format!("{}.json", hex::encode(digest)))
    }
}

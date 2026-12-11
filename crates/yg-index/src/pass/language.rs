//! Language selection, grammar loading, and versioned extraction.

use anyhow::Context;

use crate::extraction_cache::{ContentId, ExtractionCache, ExtractionKey, LanguagePackId};
use crate::metrics::{ExtractionCounts, ExtractionSource};

use super::{FileExtraction, ecmascript, go, java, python, rust};

type Grammar = fn() -> tree_sitter::Language;
type Extractor = for<'tree> fn(tree_sitter::Node<'tree>, &[u8]) -> FileExtraction;

/// A language's complete syntactic-pass registration. Adding support for a
/// grammar means adding one entry here and its extractor function.
pub(super) struct LanguagePack {
    id: LanguagePackId,
    pub(super) extractor_version: u32,
    #[cfg(test)]
    pub(super) version_corpus: &'static [u8],
    #[cfg(test)]
    pub(super) expected_extraction_digest: &'static str,
    extensions: &'static [&'static str],
    grammar: Grammar,
    extractor: Extractor,
    pub(super) grammar_name: &'static str,
}

pub(super) struct LoadedLanguagePack {
    pack: &'static LanguagePack,
    parser: tree_sitter::Parser,
}

impl LanguagePack {
    pub(super) fn load(&'static self) -> anyhow::Result<LoadedLanguagePack> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&(self.grammar)())
            .with_context(|| format!("loading the {} grammar", self.grammar_name))?;
        Ok(LoadedLanguagePack { parser, pack: self })
    }
}

impl LoadedLanguagePack {
    pub(super) fn extract_cached(
        &mut self,
        path: &str,
        source: &[u8],
        cache: &mut dyn ExtractionCache,
        counts: &mut ExtractionCounts,
    ) -> Option<FileExtraction> {
        let key = ExtractionKey::new(
            ContentId::from_bytes(source),
            self.pack.id,
            self.pack.extractor_version,
            self.pack.id.grammar_version(),
            yg_shard::SCHEMA_VERSION,
        );
        if let Some(extraction) = cache.get(&key) {
            counts.observe(ExtractionSource::Cached);
            return Some(extraction);
        }
        counts.observe(ExtractionSource::Parsed);
        let extraction = self.extract(path, source)?;
        cache.put(&key, &extraction);
        Some(extraction)
    }

    pub(super) fn handles(&self, path: &str) -> bool {
        self.pack
            .extensions
            .iter()
            .any(|extension| path.ends_with(extension))
    }

    pub(super) fn extract(&mut self, path: &str, source: &[u8]) -> Option<FileExtraction> {
        let Some(tree) = self.parser.parse(source, None) else {
            tracing::warn!(path, "tree-sitter produced no tree; skipping symbols");
            return None;
        };
        Some((self.pack.extractor)(tree.root_node(), source))
    }
}

pub(super) const LANGUAGE_PACKS: &[LanguagePack] = &[
    LanguagePack {
        extensions: &[".go"],
        grammar: || tree_sitter_go::LANGUAGE.into(),
        extractor: go::extract_go,
        grammar_name: "Go",
        id: LanguagePackId::Go,
        extractor_version: 1,
        #[cfg(test)]
        version_corpus: include_bytes!("corpus/go.txt"),
        #[cfg(test)]
        expected_extraction_digest: "9b912a5ea55e9fd0ff72bdf7b2bb3629aeaa24ac38e519264f25c743a8003d4b",
    },
    LanguagePack {
        extensions: &[".ts", ".mts", ".cts"],
        grammar: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        extractor: ecmascript::extract_typescript,
        grammar_name: "TypeScript",
        id: LanguagePackId::TypeScript,
        extractor_version: 1,
        #[cfg(test)]
        version_corpus: include_bytes!("corpus/typescript.txt"),
        #[cfg(test)]
        expected_extraction_digest: "3ec7948434462d2b3b13be249696e21be254a99e1bca0bf057f3f06e38a97aab",
    },
    LanguagePack {
        extensions: &[".tsx", ".jsx"],
        grammar: || tree_sitter_typescript::LANGUAGE_TSX.into(),
        extractor: ecmascript::extract_tsx,
        grammar_name: "TSX",
        id: LanguagePackId::Tsx,
        extractor_version: 1,
        #[cfg(test)]
        version_corpus: include_bytes!("corpus/tsx.txt"),
        #[cfg(test)]
        expected_extraction_digest: "9245e5016b897cfa80240f88d6cd1c10a360b24f78b0de720bc05c50ee13b347",
    },
    LanguagePack {
        extensions: &[".js", ".mjs", ".cjs"],
        grammar: || tree_sitter_javascript::LANGUAGE.into(),
        extractor: ecmascript::extract_javascript,
        grammar_name: "JavaScript",
        id: LanguagePackId::JavaScript,
        extractor_version: 1,
        #[cfg(test)]
        version_corpus: include_bytes!("corpus/javascript.txt"),
        #[cfg(test)]
        expected_extraction_digest: "5f44edea4acae356419a4a01dd48a6cd211ba04b8946e15a35bc1b1a53750452",
    },
    LanguagePack {
        extensions: &[".py"],
        grammar: || tree_sitter_python::LANGUAGE.into(),
        extractor: python::extract_python,
        grammar_name: "Python",
        id: LanguagePackId::Python,
        extractor_version: 1,
        #[cfg(test)]
        version_corpus: include_bytes!("corpus/python.txt"),
        #[cfg(test)]
        expected_extraction_digest: "cedeff0b751242ac7bf99b9378773bd3896a771bf351bba9305fc1493a400bf0",
    },
    LanguagePack {
        extensions: &[".rs"],
        grammar: || tree_sitter_rust::LANGUAGE.into(),
        extractor: rust::extract_rust,
        grammar_name: "Rust",
        id: LanguagePackId::Rust,
        extractor_version: 1,
        #[cfg(test)]
        version_corpus: include_bytes!("corpus/rust.txt"),
        #[cfg(test)]
        expected_extraction_digest: "ddedbdb908e44fdbd3f462e2830a7b6ca4fbaa5d8629234eb887b5620933b850",
    },
    LanguagePack {
        extensions: &[".java"],
        grammar: || tree_sitter_java::LANGUAGE.into(),
        extractor: java::extract_java,
        grammar_name: "Java",
        id: LanguagePackId::Java,
        extractor_version: 1,
        #[cfg(test)]
        version_corpus: include_bytes!("corpus/java.txt"),
        #[cfg(test)]
        expected_extraction_digest: "17a63824b208326c7e06f9a0c9d417ec5ef2ee55a5e46ada9e3a3af1d48a51cb",
    },
];

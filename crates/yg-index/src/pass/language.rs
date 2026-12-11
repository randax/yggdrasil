//! Language selection, grammar loading, and versioned extraction.

use anyhow::Context;

use crate::extraction_cache::{ExtractionCache, ExtractionKey, ExtractorIdentity, LanguagePackId};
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
    identity: ExtractorIdentity,
}

impl LanguagePack {
    pub(super) fn load(&'static self) -> anyhow::Result<LoadedLanguagePack> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&(self.grammar)())
            .with_context(|| format!("loading the {} grammar", self.grammar_name))?;
        Ok(LoadedLanguagePack {
            parser,
            pack: self,
            identity: ExtractorIdentity::of(self.id, self.extractor_version),
        })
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
        let key = ExtractionKey::for_source(&self.identity, source);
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
        expected_extraction_digest: "422cb484c6c7a988a4f72fbd880391628262279653aaaab44269392ee0d0faf6",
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
        expected_extraction_digest: "c303b6c418b664881b8ce74b35d22a8c71c371afeac92275df2dc94051577aa1",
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
        expected_extraction_digest: "2e0a217923bf71edbaef981f0d07207bf7ff05a6c737934ebb3be8a46f77c78b",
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
        expected_extraction_digest: "1c57d28a9d674a62e323d21fc682618b07db5162cd3e2e0025654c7e6d18d241",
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
        expected_extraction_digest: "82143779bd9876f27aaacbd4cae6ba26dbdd91fa1b59208ff8d2173bcd3f8bb2",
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
        expected_extraction_digest: "5997a0946da900af74c10b1d2038583e031015c3ca42c7feb7a476252a128a16",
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
        expected_extraction_digest: "6aea34a8e420b088ea2b09b0a0672df2a05de95deecf535bf6b863cb5189f6b4",
    },
];

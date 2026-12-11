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
    pub(super) id: LanguagePackId,
    pub(super) extractor_version: u32,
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
    },
    LanguagePack {
        extensions: &[".ts", ".mts", ".cts"],
        grammar: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        extractor: ecmascript::extract_typescript,
        grammar_name: "TypeScript",
        id: LanguagePackId::TypeScript,
        extractor_version: 1,
    },
    LanguagePack {
        extensions: &[".tsx", ".jsx"],
        grammar: || tree_sitter_typescript::LANGUAGE_TSX.into(),
        extractor: ecmascript::extract_tsx,
        grammar_name: "TSX",
        id: LanguagePackId::Tsx,
        extractor_version: 1,
    },
    LanguagePack {
        extensions: &[".js", ".mjs", ".cjs"],
        grammar: || tree_sitter_javascript::LANGUAGE.into(),
        extractor: ecmascript::extract_javascript,
        grammar_name: "JavaScript",
        id: LanguagePackId::JavaScript,
        extractor_version: 1,
    },
    LanguagePack {
        extensions: &[".py"],
        grammar: || tree_sitter_python::LANGUAGE.into(),
        extractor: python::extract_python,
        grammar_name: "Python",
        id: LanguagePackId::Python,
        extractor_version: 1,
    },
    LanguagePack {
        extensions: &[".rs"],
        grammar: || tree_sitter_rust::LANGUAGE.into(),
        extractor: rust::extract_rust,
        grammar_name: "Rust",
        id: LanguagePackId::Rust,
        extractor_version: 1,
    },
    LanguagePack {
        extensions: &[".java"],
        grammar: || tree_sitter_java::LANGUAGE.into(),
        extractor: java::extract_java,
        grammar_name: "Java",
        id: LanguagePackId::Java,
        extractor_version: 1,
    },
];

use std::collections::HashMap;
use std::path::Path;

use anyhow::Context;
use yg_shard::{Graph, Node, NodeKind, SearchDoc};

use crate::extraction_cache::{ExtractionCache, NoopCache};
use crate::metrics::ExtractionCounts;

use language::{LANGUAGE_PACKS, LanguagePack};

pub(crate) use extraction::FileExtraction;
use extraction::{
    ExtractedFacts, GoFileFacts, LocalFacts, SimpleExtractionCtx, SimpleFacts, SimpleFileFacts,
    SimpleImport, SimpleLanguageTag, Symbols,
};

mod ecmascript;
pub(crate) mod extraction;
mod go;
mod java;
mod language;
mod python;
mod rust;

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

/// Cap on the text indexed per file. Oversized content remains searchable by
/// file name and is truncated on a character boundary.
const MAX_BODY_BYTES: usize = 512 * 1024;

/// Maximum file size read by the syntactic pass. Larger files retain their
/// File node but skip parsing and body indexing so one blob cannot dominate
/// an index job's memory.
const MAX_SOURCE_FILE_BYTES: u64 = 1024 * 1024;

enum FileDegradation {
    Stat(std::io::Error),
    Oversized { bytes: u64 },
    Read(std::io::Error),
}

/// Everything phase 1 learned from the checkout, owned so phase 2 can run
/// after the checkout is gone: the File and Symbol nodes with their
/// DEFINES edges, each file's facts awaiting repo-wide resolution, and
/// the text of every file for the full-text segment.
pub(crate) struct ParsedCheckout {
    graph: Graph,
    go_files: Vec<GoFileFacts>,
    simple_files: Vec<SimpleFileFacts>,
    /// `(directory, module path)` of every go.mod.
    modules: Vec<(String, String)>,
    /// Valid UTF-8 only (a binary blob is searchable by name alone),
    /// keyed by repo-relative path.
    file_text: HashMap<String, String>,
    extractions: ExtractionCounts,
}

/// The finished pass: the graph segment's contents, its full-text
/// documents, and how phase 1 obtained each file's facts.
pub(crate) struct PassOutput {
    pub(crate) graph: Graph,
    pub(crate) search_docs: Vec<SearchDoc>,
    pub(crate) extractions: ExtractionCounts,
}

/// The syntactic pass: walk a materialized checkout and build its graph
/// segment. Every file becomes a File node; Go files additionally yield
/// Symbols and DEFINES edges via tree-sitter (ADR 0002) plus heuristic
/// CALLS / IMPORTS / EXTENDS / IMPLEMENTS edges (ADR 0006).
///
/// Phase 1 (`parse`) parses one file at a time, mints its Symbols, and
/// distills the parse tree into compact facts — tree and source are
/// released before the next file parses, so memory scales with facts
/// (names and positions), never with a monorepo's worth of parse trees.
/// Phase 2 (`resolve`) resolves the facts repo-wide; it cannot run
/// until every file is parsed.
pub fn syntactic_pass(root: &Path) -> anyhow::Result<(Graph, Vec<SearchDoc>)> {
    let output = resolve(parse(root, &mut NoopCache)?);
    Ok((output.graph, output.search_docs))
}

/// Phase 1: walk the checkout, read every file once, and extract each
/// source file's facts — from `cache` when its exact bytes were parsed
/// before. Entries this pass did not use are swept once the walk is done.
pub(crate) fn parse(
    root: &Path,
    cache: &mut dyn ExtractionCache,
) -> anyhow::Result<ParsedCheckout> {
    parse_with_io(
        root,
        cache,
        log_degradation,
        |path: &Path| std::fs::metadata(path),
        |path: &Path| std::fs::read(path),
    )
}

/// Phase 2: resolve every file's facts against the whole repo and
/// assemble the full-text documents.
pub(crate) fn resolve(parsed: ParsedCheckout) -> PassOutput {
    let ParsedCheckout {
        mut graph,
        go_files,
        simple_files,
        modules,
        file_text,
        extractions,
    } = parsed;
    crate::resolve::emit_edges(&go_files, &simple_files, &modules, &mut graph);
    let search_docs = build_search_docs(&graph, &file_text);
    PassOutput {
        graph,
        search_docs,
        extractions,
    }
}

fn log_degradation(path: &Path, degradation: &FileDegradation) {
    match degradation {
        FileDegradation::Stat(error) => {
            tracing::warn!(path = %path.display(), error = %error, "unable to stat file; skipping contents");
        }
        FileDegradation::Oversized { bytes } => {
            tracing::warn!(
                path = %path.display(),
                bytes,
                cap = MAX_SOURCE_FILE_BYTES,
                "file exceeds the syntactic-pass size cap; skipping contents"
            );
        }
        FileDegradation::Read(error) => {
            tracing::warn!(path = %path.display(), error = %error, "unable to read file; skipping contents");
        }
    }
}

/// [`parse`] with its filesystem access and degradation reporting
/// injected, so tests can fail individual reads.
fn parse_with_io<F, M, R>(
    root: &Path,
    cache: &mut dyn ExtractionCache,
    mut report_degradation: F,
    mut metadata: M,
    mut read: R,
) -> anyhow::Result<ParsedCheckout>
where
    F: FnMut(&Path, &FileDegradation),
    M: FnMut(&Path) -> std::io::Result<std::fs::Metadata>,
    R: FnMut(&Path) -> std::io::Result<Vec<u8>>,
{
    let mut parsed = ParsedCheckout {
        graph: Graph::default(),
        go_files: Vec::new(),
        simple_files: Vec::new(),
        modules: Vec::new(),
        file_text: HashMap::new(),
        extractions: ExtractionCounts::default(),
    };
    let mut paths = Vec::new();
    collect_files(root, root, &mut paths)?;
    // Walk order must not depend on the filesystem: the graph segment is
    // checksummed, so identical trees should yield identical artifacts.
    paths.sort_by(|a, b| a.path.cmp(&b.path));
    let mut packs = LANGUAGE_PACKS
        .iter()
        .map(LanguagePack::load)
        .collect::<anyhow::Result<Vec<_>>>()?;
    for FileEntry { path, is_symlink } in paths {
        let file = Node::file(&path);
        let file_id = file.id.clone();
        parsed.graph.nodes.push(file);
        // Symlinks stay content-unread: their target can point anywhere,
        // including outside the checkout.
        if is_symlink {
            continue;
        }
        // Read once: the bytes feed both the parse and the full-text
        // body. Only source files and go.mod are parsed, but the segment
        // indexes every file's text (code and markdown alike).
        let full_path = root.join(&path);
        let metadata = match metadata(&full_path) {
            Ok(metadata) => metadata,
            Err(error) => {
                report_degradation(Path::new(&path), &FileDegradation::Stat(error));
                continue;
            }
        };
        if metadata.len() > MAX_SOURCE_FILE_BYTES {
            report_degradation(
                Path::new(&path),
                &FileDegradation::Oversized {
                    bytes: metadata.len(),
                },
            );
            continue;
        }
        let bytes = match read(&full_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                report_degradation(Path::new(&path), &FileDegradation::Read(error));
                continue;
            }
        };
        if let Some(pack) = packs.iter_mut().find(|pack| pack.handles(&path)) {
            if let Some(extraction) =
                pack.extract_cached(&path, &bytes, cache, &mut parsed.extractions)
            {
                match extraction.materialise(&path, &file_id, &mut parsed.graph) {
                    ExtractedFacts::Go(facts) => parsed.go_files.push(facts),
                    ExtractedFacts::Simple(facts) => parsed.simple_files.push(facts),
                }
            }
        } else if path == "go.mod" || path.ends_with("/go.mod") {
            // Lossy, never fail: synced repos are arbitrary, and a junk
            // file named go.mod must cost module resolution at worst —
            // a failed pass would retry forever, identically.
            if let Some(module) = go_mod_module(&String::from_utf8_lossy(&bytes)) {
                parsed.modules.push((file_dir(&path).to_string(), module));
            }
        }
        if let Ok(text) = String::from_utf8(bytes) {
            if text.len() > MAX_BODY_BYTES {
                tracing::debug!(
                    path,
                    bytes = text.len(),
                    cap = MAX_BODY_BYTES,
                    "truncating an oversized file body for the full-text segment"
                );
            }
            parsed.file_text.insert(path, cap_body(text));
        }
    }
    cache.sweep();
    Ok(parsed)
}

/// The full-text documents for a built graph: one per Symbol (searchable
/// by name) and one per File (searchable by its text), assembled from the
/// graph's nodes and the file text gathered during the walk. Package nodes
/// carry no searchable text and are skipped.
fn build_search_docs(graph: &Graph, file_text: &HashMap<String, String>) -> Vec<SearchDoc> {
    graph
        .nodes
        .iter()
        .filter_map(|node| match node.kind {
            NodeKind::Symbol => Some(SearchDoc {
                node_id: node.id.clone(),
                kind: NodeKind::Symbol,
                name: node.name.clone(),
                path: node.path.clone(),
                content: String::new(),
            }),
            NodeKind::File => {
                let path = node.path.as_deref();
                Some(SearchDoc {
                    node_id: node.id.clone(),
                    kind: NodeKind::File,
                    // A File node carries no name; its file name (the last
                    // path segment) is what a query would spell.
                    name: path.map(|p| file_name(p).to_string()),
                    path: node.path.clone(),
                    content: path
                        .and_then(|p| file_text.get(p))
                        .cloned()
                        .unwrap_or_default(),
                })
            }
            // Package, Commit, and Contributor nodes carry no searchable
            // body; they stay out of the full-text segment.
            NodeKind::Package | NodeKind::Commit | NodeKind::Contributor => None,
        })
        .collect()
}

/// Truncate text to [`MAX_BODY_BYTES`] on a char boundary — search reaches
/// the head of an oversized file, never a torn UTF-8 sequence.
fn cap_body(mut text: String) -> String {
    if text.len() > MAX_BODY_BYTES {
        let mut end = MAX_BODY_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// The last path segment of a repo-relative path — a File's searchable
/// name (`README.md`, `main.go`).
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The module path a go.mod declares, if any.
fn go_mod_module(contents: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        // Trailing line comments are legal on the directive:
        // `module example.com/m // renamed in v2`.
        let line = line.split("//").next().unwrap_or(line);
        line.trim()
            .strip_prefix("module")
            // "module" must be the whole directive word, not a prefix of
            // an identifier ("modules_test" says nothing about a module).
            .filter(|rest| rest.starts_with([' ', '\t']))
            .map(|rest| rest.trim().trim_matches('"').to_string())
            .filter(|module| !module.is_empty())
    })
}

struct SimpleLanguage<I, C> {
    imports: I,
    collect: C,
}

fn extract_simple_language<'tree, I, C>(
    root: tree_sitter::Node<'tree>,
    source: &[u8],
    language_tag: SimpleLanguageTag,
    language: SimpleLanguage<I, C>,
) -> FileExtraction
where
    I: FnOnce(tree_sitter::Node<'tree>, &[u8]) -> Vec<SimpleImport>,
    C: FnMut(tree_sitter::Node<'tree>, &mut SimpleExtractionCtx<'_, '_>),
{
    let SimpleLanguage {
        imports: extract_imports,
        mut collect,
    } = language;
    let mut facts = SimpleFacts {
        language: language_tag,
        imports: extract_imports(root, source),
        calls: Vec::new(),
        declarations: Vec::new(),
    };
    let mut symbols = Symbols::default();
    let mut context = SimpleExtractionCtx {
        source,
        symbols: &mut symbols,
        facts: &mut facts,
    };
    let mut cursor = root.walk();
    if cursor.goto_first_child() {
        loop {
            collect(cursor.node(), &mut context);
            if cursor.goto_first_child() {
                continue;
            }
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() || cursor.node() == root {
                    return FileExtraction::new(symbols, LocalFacts::Simple(facts));
                }
            }
        }
    }
    FileExtraction::new(symbols, LocalFacts::Simple(facts))
}

fn simple_expression_name<'a>(
    expression: tree_sitter::Node<'_>,
    source: &'a [u8],
) -> Option<&'a str> {
    match expression.kind() {
        "identifier" | "type_identifier" => expression.utf8_text(source).ok(),
        "scoped_identifier" => field_text(expression, "name", source),
        _ => None,
    }
}

/// The directory holding a repo-relative file path.
fn file_dir(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

/// Every descendant of `node` (excluding itself) with the given kind,
/// in document order — one cursor walk, no per-node allocation.
fn descendants_of_kind<'t>(node: tree_sitter::Node<'t>, kind: &str) -> Vec<tree_sitter::Node<'t>> {
    descendants_of_kind_before(node, kind, |_| false)
}

/// Descendants of `node` with the requested kind, without entering a nested
/// declaration boundary. The root is excluded, so a declaration can collect
/// its own body while leaving nested declarations to their own symbols.
fn descendants_of_kind_before<'t, B>(
    node: tree_sitter::Node<'t>,
    kind: &str,
    boundary: B,
) -> Vec<tree_sitter::Node<'t>>
where
    B: Fn(tree_sitter::Node<'t>) -> bool,
{
    let mut found = Vec::new();
    let mut cursor = node.walk();
    if !cursor.goto_first_child() {
        return found;
    }
    loop {
        if cursor.node().kind() == kind {
            found.push(cursor.node());
        }
        if !boundary(cursor.node()) && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() || cursor.node() == node {
                return found;
            }
        }
    }
}

/// `node` itself, or its first descendant of the given kind.
fn first_of_kind<'t>(node: tree_sitter::Node<'t>, kind: &str) -> Option<tree_sitter::Node<'t>> {
    if node.kind() == kind {
        return Some(node);
    }
    descendants_of_kind(node, kind).into_iter().next()
}

/// Text of a named field on a node, when present and valid UTF-8.
fn field_text<'a>(node: tree_sitter::Node<'_>, field: &str, source: &'a [u8]) -> Option<&'a str> {
    node.child_by_field_name(field)
        .and_then(|n| n.utf8_text(source).ok())
}

/// One tree entry as the walk found it.
struct FileEntry {
    /// Repo-relative, slash-separated path.
    path: String,
    is_symlink: bool,
}

/// Recursively collect every non-directory tree entry. Symlinks count —
/// they are blobs in the git tree — but are flagged so nothing reads
/// through them.
fn collect_files(root: &Path, dir: &Path, out: &mut Vec<FileEntry>) -> anyhow::Result<()> {
    // Materialize the listing before descending: recursing with the
    // ReadDir handle open holds one directory fd per nesting level, and
    // a deep-enough committed path chain would run the whole process —
    // API listener included — out of file descriptors.
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("walking {}", dir.display()))? {
        let entry = entry?;
        entries.push((entry.path(), entry.file_type()?));
    }
    for (full, file_type) in entries {
        if file_type.is_dir() {
            collect_files(root, &full, out)?;
        } else {
            let relative = full.strip_prefix(root).expect("walk stays under root");
            // A non-UTF-8 name can't round-trip through the graph's
            // string ids — converting it lossily would point the id at a
            // path that doesn't exist (and could collide with a sibling
            // differing only in the invalid bytes). Skip such entries;
            // skipping is deterministic, so identical trees still yield
            // identical artifacts.
            let Some(components) = relative
                .components()
                .map(|c| c.as_os_str().to_str())
                .collect::<Option<Vec<_>>>()
            else {
                tracing::warn!(
                    path = %relative.display(),
                    "skipping a checkout path that is not valid UTF-8"
                );
                continue;
            };
            out.push(FileEntry {
                path: components.join("/"),
                is_symlink: file_type.is_symlink(),
            });
        }
    }
    Ok(())
}

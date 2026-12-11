//! Path-independent per-file facts, and their binding to a file for resolution.

use std::collections::{BTreeSet, HashMap};
use std::ops::Deref;

use serde::{Deserialize, Serialize};
use yg_shard::{Edge, EdgeKind, Graph, Node, Provenance};

use super::file_dir;

/// What phase 1 distills one Go file into: every name phase 2 must
/// resolve, every site it cites — and nothing else. The parse tree and
/// source are gone by the time this exists.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoFacts {
    /// Imports in declaration order.
    pub(crate) imports: Vec<GoImport>,
    /// Call sites in document order.
    pub(crate) calls: Vec<GoCall>,
    /// Embedded-type references in document order.
    pub(crate) embeds: Vec<GoEmbed>,
    /// Declared functions, `(bare name, symbol id)`, declaration order.
    pub(crate) functions: Vec<(String, LocalSymbol)>,
    /// Declared methods, declaration order.
    pub(crate) methods: Vec<GoMethod>,
    /// Declared types, declaration order.
    pub(crate) types: Vec<GoType>,
    /// Whether the file has a dot import (`import . "…"`), which brings
    /// another package's names into this file's scope unqualified. When
    /// set, an unqualified name with no same-package declaration may be
    /// the dot-imported package's, so repo-wide fallback resolution is
    /// suppressed rather than guessing a far-off same-named repo symbol.
    pub(crate) has_dot_import: bool,
}

impl GoFacts {
    fn symbol_references(&self) -> impl Iterator<Item = LocalSymbol> + '_ {
        let calls = self.calls.iter().map(|call| call.caller_id);
        let embeds = self.embeds.iter().map(|embed| embed.subject_id);
        let functions = self.functions.iter().map(|(_, id)| *id);
        let methods = self.methods.iter().map(|method| method.id);
        let types = self.types.iter().map(|declared| declared.id);
        calls
            .chain(embeds)
            .chain(functions)
            .chain(methods)
            .chain(types)
    }
}

/// One import spec: the path it names, where it sits, and the name call
/// sites qualify with — None for blank (`_`) and dot (`.`) imports,
/// which are witnessed imports like any other but introduce no
/// qualifying name.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoImport {
    pub(crate) local_name: Option<String>,
    pub(crate) path: String,
    pub(crate) location: Position,
    /// A dot import (`import . "…"`): no qualifying name, but it does
    /// pull the package's exported names into unqualified scope.
    pub(crate) dot: bool,
}

/// One call site, attributed to its enclosing declared symbol.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoCall {
    pub(crate) caller_id: LocalSymbol,
    pub(crate) callee: GoReference,
    pub(crate) location: Position,
}

/// One embedded type inside a struct or interface declaration.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoEmbed {
    pub(crate) subject_id: LocalSymbol,
    /// Whether the embedding type is an interface. An interface embeds
    /// only interfaces, so when this is set a target that resolves to a
    /// concrete repo type is a generic constraint (`interface { MyInt }`),
    /// not an embedding, and yields no EXTENDS edge.
    pub(crate) subject_is_interface: bool,
    pub(crate) reference: GoReference,
    pub(crate) location: Position,
}

/// A name reference, classified at parse time against its spelling and
/// the file's own imports — everything per-file is settled in phase 1;
/// only the repo-wide resolution is left for phase 2.
#[derive(Serialize, Deserialize)]
pub(crate) enum GoReference {
    /// A bare name: resolved with package scoping.
    Unqualified(String),
    /// `pkg.Name` where pkg names one of the file's imports: resolved
    /// inside that import's package alone.
    Imported { import_path: String, name: String },
    /// `x.Name(…)` whose base names no import: a method reference,
    /// resolved repo-wide by bare name — the receiver's type is
    /// invisible syntactically.
    Method(String),
}

/// One declared method. `receiver` is None when the receiver is
/// unreadable (mid-edit code): such a method still answers method-call
/// resolution by name, but cannot join a type's method set.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoMethod {
    pub(crate) receiver: Option<String>,
    pub(crate) name: String,
    pub(crate) id: LocalSymbol,
}

/// One declared type. `interface` describes an interface's method set;
/// None marks a concrete type.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoType {
    pub(crate) name: String,
    pub(crate) id: LocalSymbol,
    pub(crate) interface: Option<InterfaceShape>,
}

/// Minimal facts for syntactic language packs whose M0 contract is
/// Symbols, DEFINES, package IMPORTS, and name-based CALLS.
#[derive(Serialize, Deserialize)]
pub(crate) struct SimpleFacts {
    pub(crate) language: SimpleLanguageTag,
    pub(crate) imports: Vec<SimpleImport>,
    pub(crate) calls: Vec<SimpleCall>,
    pub(crate) declarations: Vec<(String, LocalSymbol)>,
}

impl SimpleFacts {
    fn symbol_references(&self) -> impl Iterator<Item = LocalSymbol> + '_ {
        let calls = self.calls.iter().map(|call| call.caller_id);
        calls.chain(self.declarations.iter().map(|(_, id)| *id))
    }
}

/// A logical resolution family for the non-Go syntactic language packs.
/// Resolution never crosses these boundaries, even when two languages use the
/// same spelling. ECMAScript grammars share one family so mixed TS/TSX/JS
/// repositories resolve calls across file extensions.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub(crate) enum SimpleLanguageTag {
    EcmaScript,
    Python,
    Rust,
    Java,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SimpleImport {
    pub(crate) path: String,
    pub(crate) location: Position,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SimpleCall {
    pub(crate) caller_id: LocalSymbol,
    pub(crate) callee: String,
    pub(crate) location: Position,
}

pub(crate) struct SimpleExtractionCtx<'a, 'b> {
    pub(crate) source: &'a [u8],
    pub(crate) symbols: &'b mut Symbols,
    pub(crate) facts: &'b mut SimpleFacts,
}

/// An interface declaration's shape, for IMPLEMENTS matching.
#[derive(Serialize, Deserialize)]
pub(crate) struct InterfaceShape {
    /// Method names declared directly in the interface body.
    pub(crate) direct_methods: BTreeSet<String>,
    /// Number of lone named type elements that phase 2 must resolve as
    /// embedded interfaces. Keeping the syntactic count lets resolution
    /// reject a malformed embed that phase 1 could not turn into a
    /// typed reference instead of silently treating it as absent.
    pub(crate) embedded_count: usize,
    /// Whether the body contains a union, approximation, or other type
    /// element that is a generic constraint rather than an interface
    /// embed. Constraint interfaces do not drive IMPLEMENTS edges.
    pub(crate) has_type_constraints: bool,
}

/// One declaration of a source file. The ordinal counts declarations
/// with the same symbol name, starting at one.
#[derive(Serialize, Deserialize)]
struct Declaration {
    name: String,
    ordinal: u32,
}

impl Declaration {
    fn node(&self, path: &str) -> Node {
        Node::symbol(path, &self.name, self.ordinal)
    }
}

/// A reference to one of a file's own declarations: its index in the
/// extraction's ordered declaration list. Facts never repeat a symbol's
/// name, so an extraction stays linear in its source however often a
/// long-named declaration is referenced.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct LocalSymbol(u32);

/// Position in the parse tree (1-based). The column counts bytes, not
/// display characters, so different sites on one line stay distinct.
#[derive(Serialize, Deserialize)]
pub(crate) struct Position {
    line: usize,
    column: usize,
}

pub(crate) fn site(node: tree_sitter::Node<'_>) -> Position {
    let position = node.start_position();
    Position {
        line: position.row + 1,
        column: position.column + 1,
    }
}

/// Collect symbol declarations in the exact order extraction visits them.
#[derive(Default)]
pub(crate) struct Symbols {
    declarations: Vec<Declaration>,
    id_uses: HashMap<String, u32>,
}

impl Symbols {
    pub(crate) fn declare(&mut self, name: &str) -> LocalSymbol {
        let uses = self.id_uses.entry(name.to_string()).or_insert(0);
        *uses += 1;
        let index = u32::try_from(self.declarations.len())
            .expect("a source file under the size cap cannot declare 2^32 symbols");
        self.declarations.push(Declaration {
            name: name.to_string(),
            ordinal: *uses,
        });
        LocalSymbol(index)
    }
}

/// The entire output of one successful parse, independent of checkout path.
/// Deserializing checks every fact's symbol reference, so an extraction
/// read back from the cache is as well-formed as a freshly parsed one.
#[derive(Serialize, Deserialize)]
#[serde(try_from = "StoredExtraction")]
pub(crate) struct FileExtraction {
    symbols: Vec<Declaration>,
    facts: LocalFacts,
}

/// A [`FileExtraction`] as stored, before its references are checked.
#[derive(Deserialize)]
struct StoredExtraction {
    symbols: Vec<Declaration>,
    facts: LocalFacts,
}

#[derive(Debug, thiserror::Error)]
#[error("extraction references symbol {index} but declares only {declared}")]
pub(crate) struct DanglingSymbol {
    index: u32,
    declared: usize,
}

impl TryFrom<StoredExtraction> for FileExtraction {
    type Error = DanglingSymbol;

    fn try_from(stored: StoredExtraction) -> Result<Self, Self::Error> {
        let declared = stored.symbols.len();
        let dangling = stored
            .facts
            .symbol_references()
            .find(|symbol| symbol.0 as usize >= declared);
        match dangling {
            Some(LocalSymbol(index)) => Err(DanglingSymbol { index, declared }),
            None => Ok(Self {
                symbols: stored.symbols,
                facts: stored.facts,
            }),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) enum LocalFacts {
    Go(GoFacts),
    Simple(SimpleFacts),
}

impl LocalFacts {
    /// Every reference the facts make to one of the file's declarations.
    fn symbol_references(&self) -> Box<dyn Iterator<Item = LocalSymbol> + '_> {
        match self {
            Self::Go(facts) => Box::new(facts.symbol_references()),
            Self::Simple(facts) => Box::new(facts.symbol_references()),
        }
    }
}

/// One file's facts bound to where the file sits in the checkout: the
/// context that turns a [`LocalSymbol`] into a symbol id and a
/// [`Position`] into the site string an edge cites. The facts themselves
/// stay exactly as extracted.
pub(crate) struct FileFacts<F> {
    pub(crate) file_id: String,
    pub(crate) dir: String,
    path: String,
    /// The minted symbol ids, indexed by [`LocalSymbol`].
    symbol_ids: Vec<String>,
    facts: F,
}

impl<F> FileFacts<F> {
    fn bind(path: &str, file_id: &str, symbol_ids: Vec<String>, facts: F) -> Self {
        Self {
            file_id: file_id.to_string(),
            dir: file_dir(path).to_string(),
            path: path.to_string(),
            symbol_ids,
            facts,
        }
    }

    /// The id of one of this file's own declarations. In range by
    /// construction: `Symbols::declare` mints only indices of its own
    /// list, and deserialization rejects any other.
    pub(crate) fn id(&self, symbol: LocalSymbol) -> &str {
        &self.symbol_ids[symbol.0 as usize]
    }

    /// Where in this file an edge was witnessed, as edges cite it.
    pub(crate) fn site(&self, position: &Position) -> String {
        format!("{}:{}:{}", self.path, position.line, position.column)
    }
}

impl<F> Deref for FileFacts<F> {
    type Target = F;

    fn deref(&self) -> &F {
        &self.facts
    }
}

pub(crate) type GoFileFacts = FileFacts<GoFacts>;
pub(crate) type SimpleFileFacts = FileFacts<SimpleFacts>;

pub(super) enum ExtractedFacts {
    Go(GoFileFacts),
    Simple(SimpleFileFacts),
}

impl FileExtraction {
    pub(super) fn new(symbols: Symbols, facts: LocalFacts) -> Self {
        Self {
            symbols: symbols.declarations,
            facts,
        }
    }

    /// Bind the extraction to its file: mint a Symbol node and DEFINES
    /// edge per declaration, and keep the ids for resolution to look up.
    pub(super) fn materialise(
        self,
        path: &str,
        file_id: &str,
        graph: &mut Graph,
    ) -> ExtractedFacts {
        let mut symbol_ids = Vec::with_capacity(self.symbols.len());
        for symbol in &self.symbols {
            let node = symbol.node(path);
            graph.edges.push(Edge {
                src: file_id.to_string(),
                dst: node.id.clone(),
                kind: EdgeKind::Defines,
                provenance: Provenance::Syntactic,
                confidence: 1.0,
                location: None,
            });
            symbol_ids.push(node.id.clone());
            graph.nodes.push(node);
        }
        match self.facts {
            LocalFacts::Go(facts) => {
                ExtractedFacts::Go(FileFacts::bind(path, file_id, symbol_ids, facts))
            }
            LocalFacts::Simple(facts) => {
                ExtractedFacts::Simple(FileFacts::bind(path, file_id, symbol_ids, facts))
            }
        }
    }
}

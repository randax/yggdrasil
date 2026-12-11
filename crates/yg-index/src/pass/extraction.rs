//! Path-independent per-file facts and their single materialisation boundary.

use std::collections::{BTreeSet, HashMap};
use std::ops::Deref;

use serde::{Deserialize, Serialize};
use yg_shard::{Edge, EdgeKind, Graph, Node, Provenance};

use super::file_dir;

/// What phase 1 distills one Go file into: every name phase 2 must
/// resolve, every site it cites — and nothing else. The parse tree and
/// source are gone by the time this exists.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoFacts<I = LocalSymbolRef, P = Position> {
    /// Imports in declaration order.
    pub(crate) imports: Vec<GoImport<P>>,
    /// Call sites in document order.
    pub(crate) calls: Vec<GoCall<I, P>>,
    /// Embedded-type references in document order.
    pub(crate) embeds: Vec<GoEmbed<I, P>>,
    /// Declared functions, `(bare name, symbol id)`, declaration order.
    pub(crate) functions: Vec<(String, I)>,
    /// Declared methods, declaration order.
    pub(crate) methods: Vec<GoMethod<I>>,
    /// Declared types, declaration order.
    pub(crate) types: Vec<GoType<I>>,
    /// Whether the file has a dot import (`import . "…"`), which brings
    /// another package's names into this file's scope unqualified. When
    /// set, an unqualified name with no same-package declaration may be
    /// the dot-imported package's, so repo-wide fallback resolution is
    /// suppressed rather than guessing a far-off same-named repo symbol.
    pub(crate) has_dot_import: bool,
}

/// One import spec: the path it names, where it sits, and the name call
/// sites qualify with — None for blank (`_`) and dot (`.`) imports,
/// which are witnessed imports like any other but introduce no
/// qualifying name.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoImport<P = Position> {
    pub(crate) local_name: Option<String>,
    pub(crate) path: String,
    pub(crate) location: P,
    /// A dot import (`import . "…"`): no qualifying name, but it does
    /// pull the package's exported names into unqualified scope.
    pub(crate) dot: bool,
}

/// One call site, attributed to its enclosing declared symbol.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoCall<I = LocalSymbolRef, P = Position> {
    pub(crate) caller_id: I,
    pub(crate) callee: GoReference,
    pub(crate) location: P,
}

/// One embedded type inside a struct or interface declaration.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoEmbed<I = LocalSymbolRef, P = Position> {
    pub(crate) subject_id: I,
    /// Whether the embedding type is an interface. An interface embeds
    /// only interfaces, so when this is set a target that resolves to a
    /// concrete repo type is a generic constraint (`interface { MyInt }`),
    /// not an embedding, and yields no EXTENDS edge.
    pub(crate) subject_is_interface: bool,
    pub(crate) reference: GoReference,
    pub(crate) location: P,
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
pub(crate) struct GoMethod<I = LocalSymbolRef> {
    pub(crate) receiver: Option<String>,
    pub(crate) name: String,
    pub(crate) id: I,
}

/// One declared type. `interface` describes an interface's method set;
/// None marks a concrete type.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoType<I = LocalSymbolRef> {
    pub(crate) name: String,
    pub(crate) id: I,
    pub(crate) interface: Option<InterfaceShape>,
}

/// Minimal facts for syntactic language packs whose M0 contract is
/// Symbols, DEFINES, package IMPORTS, and name-based CALLS.
#[derive(Serialize, Deserialize)]
pub(crate) struct SimpleFacts<I = LocalSymbolRef, P = Position> {
    pub(crate) language: SimpleLanguageTag,
    pub(crate) imports: Vec<SimpleImport<P>>,
    pub(crate) calls: Vec<SimpleCall<I, P>>,
    pub(crate) declarations: Vec<(String, I)>,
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
pub(crate) struct SimpleImport<P = Position> {
    pub(crate) path: String,
    pub(crate) location: P,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SimpleCall<I = LocalSymbolRef, P = Position> {
    pub(crate) caller_id: I,
    pub(crate) callee: String,
    pub(crate) location: P,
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

/// A declaration reference local to one source file. The ordinal counts
/// declarations with the same symbol name, starting at one.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct LocalSymbolRef {
    name: String,
    ordinal: u32,
}

impl LocalSymbolRef {
    fn node(&self, path: &str) -> Node {
        Node::symbol(path, &self.name, self.ordinal)
    }
}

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
    declarations: Vec<LocalSymbolRef>,
    id_uses: HashMap<String, u32>,
}

impl Symbols {
    pub(crate) fn declare(&mut self, name: &str) -> LocalSymbolRef {
        let uses = self.id_uses.entry(name.to_string()).or_insert(0);
        *uses += 1;
        let reference = LocalSymbolRef {
            name: name.to_string(),
            ordinal: *uses,
        };
        self.declarations.push(reference.clone());
        reference
    }
}

/// The entire output of one successful parse, independent of checkout path.
#[derive(Serialize, Deserialize)]
pub(crate) struct FileExtraction {
    symbols: Vec<LocalSymbolRef>,
    facts: LocalFacts,
}

#[derive(Serialize, Deserialize)]
pub(super) enum LocalFacts {
    Go(GoFacts),
    Simple(SimpleFacts),
}

/// Bind the same fact structures to their concrete file for resolution.
/// Only materialisation introduces global ids and string locations.
pub(crate) struct FileFacts<F> {
    pub(crate) file_id: String,
    pub(crate) dir: String,
    facts: F,
}

impl<F> Deref for FileFacts<F> {
    type Target = F;

    fn deref(&self) -> &F {
        &self.facts
    }
}

pub(crate) type GoFileFacts = FileFacts<GoFacts<String, String>>;
pub(crate) type SimpleFileFacts = FileFacts<SimpleFacts<String, String>>;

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

    pub(super) fn materialise(
        self,
        path: &str,
        file_id: &str,
        graph: &mut Graph,
    ) -> ExtractedFacts {
        let materialisation = Materialisation { path, file_id };
        for symbol in self.symbols {
            let node = symbol.node(path);
            graph.edges.push(Edge {
                src: file_id.to_string(),
                dst: node.id.clone(),
                kind: EdgeKind::Defines,
                provenance: Provenance::Syntactic,
                confidence: 1.0,
                location: None,
            });
            graph.nodes.push(node);
        }
        match self.facts {
            LocalFacts::Go(facts) => ExtractedFacts::Go(materialisation.go(facts)),
            LocalFacts::Simple(facts) => ExtractedFacts::Simple(materialisation.simple(facts)),
        }
    }
}

struct Materialisation<'a> {
    path: &'a str,
    file_id: &'a str,
}

impl Materialisation<'_> {
    fn id(&self, reference: LocalSymbolRef) -> String {
        reference.node(self.path).id
    }

    fn site(&self, position: Position) -> String {
        format!("{}:{}:{}", self.path, position.line, position.column)
    }

    fn bind<F>(&self, facts: F) -> FileFacts<F> {
        FileFacts {
            file_id: self.file_id.to_string(),
            dir: file_dir(self.path).to_string(),
            facts,
        }
    }

    fn declarations(&self, declarations: Vec<(String, LocalSymbolRef)>) -> Vec<(String, String)> {
        declarations
            .into_iter()
            .map(|(name, id)| (name, self.id(id)))
            .collect()
    }

    fn go(&self, facts: GoFacts) -> GoFileFacts {
        let GoFacts {
            imports,
            calls,
            embeds,
            functions,
            methods,
            types,
            has_dot_import,
        } = facts;
        self.bind(GoFacts {
            imports: imports
                .into_iter()
                .map(
                    |GoImport {
                         local_name,
                         path,
                         location,
                         dot,
                     }| GoImport {
                        local_name,
                        path,
                        location: self.site(location),
                        dot,
                    },
                )
                .collect(),
            calls: calls
                .into_iter()
                .map(
                    |GoCall {
                         caller_id,
                         callee,
                         location,
                     }| GoCall {
                        caller_id: self.id(caller_id),
                        callee,
                        location: self.site(location),
                    },
                )
                .collect(),
            embeds: embeds
                .into_iter()
                .map(
                    |GoEmbed {
                         subject_id,
                         subject_is_interface,
                         reference,
                         location,
                     }| GoEmbed {
                        subject_id: self.id(subject_id),
                        subject_is_interface,
                        reference,
                        location: self.site(location),
                    },
                )
                .collect(),
            functions: self.declarations(functions),
            methods: methods
                .into_iter()
                .map(|GoMethod { receiver, name, id }| GoMethod {
                    receiver,
                    name,
                    id: self.id(id),
                })
                .collect(),
            types: types
                .into_iter()
                .map(
                    |GoType {
                         name,
                         id,
                         interface,
                     }| GoType {
                        name,
                        id: self.id(id),
                        interface,
                    },
                )
                .collect(),
            has_dot_import,
        })
    }

    fn simple(&self, facts: SimpleFacts) -> SimpleFileFacts {
        let SimpleFacts {
            language,
            imports,
            calls,
            declarations,
        } = facts;
        self.bind(SimpleFacts {
            language,
            imports: imports
                .into_iter()
                .map(|SimpleImport { path, location }| SimpleImport {
                    path,
                    location: self.site(location),
                })
                .collect(),
            calls: calls
                .into_iter()
                .map(
                    |SimpleCall {
                         caller_id,
                         callee,
                         location,
                     }| SimpleCall {
                        caller_id: self.id(caller_id),
                        callee,
                        location: self.site(location),
                    },
                )
                .collect(),
            declarations: self.declarations(declarations),
        })
    }
}

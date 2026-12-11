use std::{env, fs, path::PathBuf};

use toml::Value;

const GRAMMARS: &[(&str, &str)] = &[
    ("YG_TREE_SITTER_IDENTITY", "tree-sitter"),
    ("YG_GO_GRAMMAR_IDENTITY", "tree-sitter-go"),
    ("YG_JAVA_GRAMMAR_IDENTITY", "tree-sitter-java"),
    ("YG_JAVASCRIPT_GRAMMAR_IDENTITY", "tree-sitter-javascript"),
    ("YG_PYTHON_GRAMMAR_IDENTITY", "tree-sitter-python"),
    ("YG_RUST_GRAMMAR_IDENTITY", "tree-sitter-rust"),
    ("YG_TYPESCRIPT_GRAMMAR_IDENTITY", "tree-sitter-typescript"),
];

/// The lock entry yg-index's dependency on `name` resolves to.
fn locked_package<'a>(packages: &'a [Value], name: &str) -> &'a Value {
    let index = packages
        .iter()
        .find(|package| package["name"].as_str() == Some("yg-index"))
        .expect("yg-index is in Cargo.lock");
    // Cargo disambiguates a dependency by version (and then source) only
    // when several packages of that name exist in the lockfile.
    let dependency = index["dependencies"]
        .as_array()
        .expect("yg-index dependencies")
        .iter()
        .filter_map(Value::as_str)
        .find(|dep| dep.split_whitespace().next() == Some(name))
        .unwrap_or_else(|| panic!("yg-index depends on {name}"));
    let mut qualifiers = dependency.split_whitespace().skip(1);
    let version = qualifiers.next();
    let source = qualifiers
        .next()
        .map(|source| source.trim_matches(['(', ')']));
    let mut candidates = packages.iter().filter(|package| {
        package["name"].as_str() == Some(name)
            && version.is_none_or(|version| package["version"].as_str() == Some(version))
            && source.is_none_or(|source| locked_str(package, "source") == Some(source))
    });
    let package = candidates
        .next()
        .unwrap_or_else(|| panic!("missing {name}"));
    assert!(
        candidates.next().is_none(),
        "ambiguous lockfile entry: {name}"
    );
    package
}

fn locked_str<'a>(package: &'a Value, field: &str) -> Option<&'a str> {
    package.get(field).and_then(Value::as_str)
}

/// What exactly was compiled in: the version alone does not say, because a
/// `[patch]` or git override can substitute different code under the same
/// version. A registry package is pinned by its checksum; a git one by its
/// source, which carries the resolved commit. A path override has neither
/// and can only be told apart from the registry package, not from itself
/// after an edit.
fn identity(package: &Value) -> String {
    let version = package["version"].as_str().expect("locked version");
    let pinned_by = locked_str(package, "checksum")
        .or_else(|| locked_str(package, "source"))
        .unwrap_or("unpinned");
    format!("{version} {pinned_by}")
}

fn main() {
    let lock_path = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"))
        .join("../../Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock_path.display());
    let lock: toml::Table = fs::read_to_string(&lock_path)
        .expect("read Cargo.lock")
        .parse()
        .expect("parse Cargo.lock");
    let packages = lock["package"].as_array().expect("locked packages");
    for (variable, name) in GRAMMARS {
        println!(
            "cargo:rustc-env={variable}={}",
            identity(locked_package(packages, name))
        );
    }
}

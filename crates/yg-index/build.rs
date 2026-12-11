use std::{env, fs, path::PathBuf};

use toml::Value;

const GRAMMARS: &[(&str, &str)] = &[
    ("YG_TREE_SITTER_VERSION", "tree-sitter"),
    ("YG_GO_GRAMMAR_VERSION", "tree-sitter-go"),
    ("YG_JAVA_GRAMMAR_VERSION", "tree-sitter-java"),
    ("YG_JAVASCRIPT_GRAMMAR_VERSION", "tree-sitter-javascript"),
    ("YG_PYTHON_GRAMMAR_VERSION", "tree-sitter-python"),
    ("YG_RUST_GRAMMAR_VERSION", "tree-sitter-rust"),
    ("YG_TYPESCRIPT_GRAMMAR_VERSION", "tree-sitter-typescript"),
];

fn resolved_version<'a>(packages: &'a [Value], name: &str) -> &'a str {
    let index = packages
        .iter()
        .find(|package| package["name"].as_str() == Some("yg-index"))
        .expect("yg-index is in Cargo.lock");
    // Cargo disambiguates dependencies by version (and possibly source)
    // when multiple versions of one package exist in the lockfile.
    let dependency = index["dependencies"]
        .as_array()
        .expect("yg-index dependencies")
        .iter()
        .filter_map(Value::as_str)
        .find(|dep| dep.split_whitespace().next() == Some(name))
        .unwrap_or_else(|| panic!("yg-index depends on {name}"));
    if let Some(version) = dependency.split_whitespace().nth(1) {
        return version;
    }
    let mut versions = packages
        .iter()
        .filter(|package| package["name"].as_str() == Some(name))
        .map(|package| package["version"].as_str().expect("locked version"));
    let version = versions.next().unwrap_or_else(|| panic!("missing {name}"));
    assert!(
        versions.next().is_none(),
        "ambiguous lockfile entry: {name}"
    );
    version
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
            resolved_version(packages, name)
        );
    }
}

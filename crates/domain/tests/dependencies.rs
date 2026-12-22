//! The domain crate never depends on `mintswarm-proto`: the wire crate depends on the domain, never
//! the other way round.

use std::collections::BTreeSet;

use toml::{Table, Value};

/// The dependency tables a manifest may hold, in both spellings Cargo accepts.
const TABLES: [&str; 5] = [
    "dependencies",
    "dev-dependencies",
    "dev_dependencies",
    "build-dependencies",
    "build_dependencies",
];

/// The package names of every dependency in a manifest, at the top level and under every
/// `target.<cfg>`, with a `package = "…"` rename read as the package it names.
fn dependency_packages(manifest: &str) -> BTreeSet<String> {
    let manifest: Table = manifest.parse().expect("the manifest is TOML");
    let mut scopes = vec![&manifest];
    if let Some(Value::Table(targets)) = manifest.get("target") {
        scopes.extend(targets.values().filter_map(Value::as_table));
    }
    let mut packages = BTreeSet::new();
    for scope in scopes {
        for table in TABLES {
            let Some(Value::Table(deps)) = scope.get(table) else {
                continue;
            };
            for (key, value) in deps {
                let package = value
                    .as_table()
                    .and_then(|spec| spec.get("package"))
                    .and_then(Value::as_str)
                    .unwrap_or(key);
                packages.insert(package.to_owned());
            }
        }
    }
    packages
}

const PROTO: &str = "mintswarm-proto";

#[test]
fn domain_does_not_depend_on_proto() {
    let packages = dependency_packages(include_str!("../Cargo.toml"));
    assert!(
        packages.contains("serde"),
        "the check reads the real manifest's dependencies: {packages:?}"
    );
    assert!(
        !packages.contains(PROTO),
        "mintswarm-domain depends on {PROTO}"
    );
}

#[test]
fn the_check_finds_proto_in_every_table_shape() {
    let plain = r#"
[package]
name = "x"

[dev-dependencies]
mintswarm-proto = { path = "../proto" }
"#;
    let renamed = r#"
[dependencies]
proto = { package = "mintswarm-proto", path = "../proto" }
"#;
    let target = r#"
[target.'cfg(unix)'.dependencies]
mintswarm-proto = "0.1"
"#;
    for manifest in [plain, renamed, target] {
        assert!(
            dependency_packages(manifest).contains(PROTO),
            "not found in:\n{manifest}"
        );
    }

    let without = r#"
[dependencies]
proto = { package = "other-proto", path = "../proto" }
"#;
    let packages = dependency_packages(without);
    assert!(!packages.contains(PROTO));
    assert!(packages.contains("other-proto"));
}

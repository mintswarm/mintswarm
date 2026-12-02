//! The live guideline packs under `defaults/packs`, embedded in the test build with
//! `include_bytes!` so that the rules judge their raw bytes: a file that is not UTF-8 is an
//! `encoding` violation, not a build failure. `pipeline.gates.crate_inputs.mintswarm-runner`
//! lists `defaults/packs/**`, so a pack change selects these tests.
//!
//! A file added to a pack must be added to [`FILES`]; until it is, the `packs-check` gate still
//! checks the live tree on disk.

use std::collections::BTreeSet;

use mintswarm_domain::records::Json;
use mintswarm_rules::exit::{self, Verdict};
use mintswarm_rules::guideline_pack::{self, EntryKind, Tree, compile_pattern, parameters};

/// Every file of the live packs, by its path under `defaults/packs`.
const FILES: [(&str, &[u8]); 17] = [
    (
        "react/conventions.md",
        include_bytes!("../../../../../defaults/packs/react/conventions.md"),
    ),
    (
        "react/pack.yaml",
        include_bytes!("../../../../../defaults/packs/react/pack.yaml"),
    ),
    (
        "react/settings/eslint.extra.config.mjs",
        include_bytes!("../../../../../defaults/packs/react/settings/eslint.extra.config.mjs"),
    ),
    (
        "rust/conventions.md",
        include_bytes!("../../../../../defaults/packs/rust/conventions.md"),
    ),
    (
        "rust/pack.yaml",
        include_bytes!("../../../../../defaults/packs/rust/pack.yaml"),
    ),
    (
        "rust/settings/cargo-config.toml",
        include_bytes!("../../../../../defaults/packs/rust/settings/cargo-config.toml"),
    ),
    (
        "rust/settings/clippy.toml",
        include_bytes!("../../../../../defaults/packs/rust/settings/clippy.toml"),
    ),
    (
        "rust/settings/rust-toolchain.toml",
        include_bytes!("../../../../../defaults/packs/rust/settings/rust-toolchain.toml"),
    ),
    (
        "rust/settings/rustfmt.toml",
        include_bytes!("../../../../../defaults/packs/rust/settings/rustfmt.toml"),
    ),
    (
        "rust/settings/workspace-lints.toml",
        include_bytes!("../../../../../defaults/packs/rust/settings/workspace-lints.toml"),
    ),
    (
        "typescript/conventions.md",
        include_bytes!("../../../../../defaults/packs/typescript/conventions.md"),
    ),
    (
        "typescript/pack.yaml",
        include_bytes!("../../../../../defaults/packs/typescript/pack.yaml"),
    ),
    (
        "typescript/settings/eslint.config.mjs",
        include_bytes!("../../../../../defaults/packs/typescript/settings/eslint.config.mjs"),
    ),
    (
        "typescript/settings/node-version",
        include_bytes!("../../../../../defaults/packs/typescript/settings/node-version"),
    ),
    (
        "typescript/settings/prettierignore",
        include_bytes!("../../../../../defaults/packs/typescript/settings/prettierignore"),
    ),
    (
        "typescript/settings/prettierrc.json",
        include_bytes!("../../../../../defaults/packs/typescript/settings/prettierrc.json"),
    ),
    (
        "typescript/settings/tsconfig.json",
        include_bytes!("../../../../../defaults/packs/typescript/settings/tsconfig.json"),
    ),
];

/// For each live parameter with a `pattern`, by pack and name, a value that has a prefix the
/// pattern matches, so that only a full match rejects it.
const OUTSIDERS: [(&str, &str, &str); 6] = [
    ("react", "package_root", "./x"),
    ("rust", "rust_toolchain", "stable2"),
    ("rust", "target_dir", "target dir"),
    ("rust", "unsafe_code", "forbidden"),
    ("typescript", "jsx", "preserve-x"),
    ("typescript", "package_root", "./x"),
];

fn live_tree() -> Tree {
    let mut tree = Tree::new();
    for (path, bytes) in FILES {
        let mut parent = path;
        while let Some((dir, _)) = parent.rsplit_once('/') {
            tree.insert(dir, EntryKind::Dir);
            parent = dir;
        }
        tree.insert(path, EntryKind::File(bytes.to_vec()));
    }
    tree
}

#[test]
fn check_on_the_live_packs_is_clean() {
    let tree = live_tree();
    assert_eq!(tree.pack_ids(), ["react", "rust", "typescript"]);
    let report = guideline_pack::check(&tree, None).unwrap();
    assert_eq!(report.verdict(), Verdict::Clean, "{:#?}", report.lines());
    assert_eq!(exit::code(&Ok(report.verdict())), 0);
}

#[test]
fn every_live_pattern_fully_matches_its_default_and_rejects_its_outsider() {
    let mut found = BTreeSet::new();
    for (path, bytes) in FILES {
        let Some(pack) = path.strip_suffix("/pack.yaml") else {
            continue;
        };
        let text = std::str::from_utf8(bytes).unwrap();
        for parameter in parameters(text) {
            let Some(pattern) = parameter.pattern else {
                continue;
            };
            let name = parameter.name.unwrap();
            let regex = compile_pattern(&pattern).unwrap_or_else(|error| {
                panic!("{pack}.{name}: {pattern:?} does not compile: {error}")
            });
            let values = parameter.default.iter().chain(&parameter.choices);
            for value in values {
                let Json::String(value) = value else {
                    panic!("{pack}.{name}: {value:?} is not a string");
                };
                assert!(
                    regex.is_match(value),
                    "{pack}.{name}: {pattern:?} rejects {value:?}"
                );
            }
            let (_, _, outsider) = OUTSIDERS
                .iter()
                .find(|(p, n, _)| *p == pack && *n == name)
                .unwrap_or_else(|| panic!("{pack}.{name} has no outsider"));
            assert!(
                !regex.is_match(outsider),
                "{pack}.{name}: {pattern:?} accepts {outsider:?}"
            );
            found.insert((pack.to_owned(), name));
        }
    }
    let table: BTreeSet<(String, String)> = OUTSIDERS
        .iter()
        .map(|(pack, name, _)| ((*pack).to_owned(), (*name).to_owned()))
        .collect();
    assert_eq!(found, table);
}

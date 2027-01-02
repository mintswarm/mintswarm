//! Release tag names and the workspace version: `vX.Y.Z[-pre]` accepted and other forms
//! refused, and the `[workspace.package] version` read from a root manifest, a missing table told
//! from a text that is not TOML.

#![cfg(test)]

use mintswarm_domain::release::{ReleaseTag, WorkspaceVersionError, workspace_version};

#[test]
fn release_tags_of_the_semver_form_are_accepted() {
    for (name, version) in [
        ("v0.1.0", "0.1.0"),
        ("v0.1.0-rc.3", "0.1.0-rc.3"),
        ("v10.2.33-alpha.1", "10.2.33-alpha.1"),
        ("v1.0.0-x-y.0", "1.0.0-x-y.0"),
    ] {
        let tag = ReleaseTag::parse(name).unwrap_or_else(|| panic!("{name} is refused"));
        assert_eq!(tag.name(), name);
        assert_eq!(tag.version(), version);
        assert_eq!(tag.to_string(), name);
    }
}

#[test]
fn other_forms_are_refused() {
    for name in [
        "0.1.0",
        "v0.1",
        "v0.1.0.1",
        "v01.0.0",
        "v0.01.0",
        "v0.1.0-",
        "v0.1.0-rc..1",
        "v0.1.0-rc.01",
        "v0.1.0+b1",
        "v0.1.0-rc 3",
        "v0.1.0-rc_3",
        "V0.1.0",
        "v",
        "",
    ] {
        assert_eq!(ReleaseTag::parse(name), None, "{name} is accepted");
    }
}

/// The root manifest's `[workspace.package]` table, as the repository's holds it.
const MANIFEST: &str = r#"
[workspace]
resolver = "3"
members = ["crates/*"]

[workspace.package]
version = "0.1.0-rc.3"
edition = "2024"
rust-version = "1.99"
license = "FSL-1.1-ALv2"
"#;

#[test]
fn the_workspace_version_is_read_from_the_root_manifest() {
    assert_eq!(workspace_version(MANIFEST).as_deref(), Ok("0.1.0-rc.3"));
    let tag = ReleaseTag::parse("v0.1.0-rc.3").unwrap();
    assert_eq!(workspace_version(MANIFEST).unwrap(), tag.version());
}

#[test]
fn a_missing_or_non_string_version_is_told_from_a_text_that_is_not_toml() {
    for manifest in [
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
        "[workspace]\nmembers = []\n",
        "[workspace.package]\nedition = \"2024\"\n",
        "[workspace.package]\nversion = 1\n",
        "[workspace.package]\nversion = { workspace = true }\n",
    ] {
        assert_eq!(
            workspace_version(manifest),
            Err(WorkspaceVersionError::NoVersion),
            "{manifest}"
        );
    }
    assert_eq!(
        workspace_version("[workspace.package\nversion = "),
        Err(WorkspaceVersionError::NotToml)
    );
}

//! The changes file `mintswarm-runner tool glossary propose --changes` reads: the glossary
//! changes, [`Changes`], in the format of the `glossary` key of an analysis, a design or a plan
//! frontmatter, which `--changes-from` reads through the frontmatter reader instead.

use mintswarm_config::parse_yaml;
use mintswarm_domain::glossary::Changes;
use serde_json::Value;

/// `text`, in the changes file's format, as [`Changes`]; `what` names it in errors.
pub fn parse_changes(text: &str, what: &str) -> Result<Changes, String> {
    let value = parse_yaml(text).map_err(|e| format!("{what} is not YAML: {e}"))?;
    if !matches!(value, Value::Object(_)) {
        return Err(format!("{what} must be a mapping with terms and remove"));
    }
    serde_json::from_value(value).map_err(|e| format!("{what}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changes_file_reads_its_terms_and_removals() {
        let text = "terms:\n  - { term: \"x\", definition: \"An x.\", kind: \"project\" }\nremove: [\"y\"]\n";
        let parsed = parse_changes(text, "the file").expect("changes");
        assert_eq!(parsed.terms.len(), 1);
        assert_eq!(parsed.remove.len(), 1);
    }

    #[test]
    fn a_changes_file_that_is_not_a_mapping_is_refused() {
        for text in ["- x\n", "x\n"] {
            let err = parse_changes(text, "the file").expect_err(text);
            assert!(err.contains("must be a mapping"), "{err}");
        }
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(parse_changes("add: []\n", "the file").is_err());
    }
}

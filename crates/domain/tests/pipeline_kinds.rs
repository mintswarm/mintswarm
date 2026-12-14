//! Custom kinds in the pipeline loader: the pinned schema's compile and validation, phase 2's
//! kind schema checks, phase 4's outcome-field and evidence rules, and the compiled program's
//! kind check for every output.

#![cfg(test)]

use mintswarm_domain::pipeline::PinnedSchema;
use serde_json::json;

/// The merge triage schema: a verdict of `clean` or `investigate`, and a list of points.
const MERGE_TRIAGE_SCHEMA: &str = r##"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "type": "object",
  "required": ["verdict", "points"],
  "properties": {
    "verdict": { "enum": ["clean", "investigate"] },
    "points": { "type": "array", "items": { "$ref": "#/$defs/point" } }
  },
  "$defs": {
    "point": {
      "type": "object",
      "required": ["id", "summary"],
      "properties": { "id": { "type": "string" }, "summary": { "type": "string" } }
    }
  }
}"##;

#[test]
fn a_pinned_schema_accepts_a_match_and_refuses_a_mismatch() {
    let schema =
        PinnedSchema::compile(MERGE_TRIAGE_SCHEMA.as_bytes()).expect("the schema compiles");
    assert_eq!(
        schema.validate(&json!({ "verdict": "clean", "points": [] })),
        Ok(())
    );
    for refused in [
        json!({ "verdict": "maybe", "points": [] }),
        json!({ "points": [] }),
        json!({ "verdict": "clean", "points": [{ "id": 1 }] }),
    ] {
        let violations = schema.validate(&refused).expect_err("the value is refused");
        assert!(!violations.is_empty(), "{refused}");
    }
}

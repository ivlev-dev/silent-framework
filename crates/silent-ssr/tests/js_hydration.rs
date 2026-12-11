#![cfg(feature = "js-engine")]

use silent_ssr::{escape_json_for_script, hydration_script};

const PREFIX: &str = "<script>globalThis.__SILENT_STATE__=";
const SUFFIX: &str = ";</script>";

fn payload(script: &str) -> &str {
    script
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.strip_suffix(SUFFIX))
        .expect("hydration script wrapper")
}

#[test]
fn escapes_script_closing_sequences() {
    let state = serde_json::json!({
        "html": "</script><script>alert(1)</script>",
        "ampersand": "a&b",
        "angle": "1 > 0 < 2",
    });
    let json = serde_json::to_string(&state).expect("state json");

    let script = hydration_script(&json);

    assert_eq!(script.matches("</script>").count(), 1);
    assert!(!script.contains("<script>alert"));
    assert!(!script.contains("&"));
    assert!(script.contains("\\u003c"));
    assert!(script.contains("\\u003e"));
    assert!(script.contains("\\u0026"));

    let parsed: serde_json::Value = serde_json::from_str(payload(&script)).expect("valid json");
    assert_eq!(parsed, state);
}

#[test]
fn escapes_line_and_paragraph_separators() {
    let state = serde_json::json!({
        "line": "left\u{2028}right",
        "paragraph": "top\u{2029}bottom",
    });
    let json = serde_json::to_string(&state).expect("state json");

    let script = hydration_script(&json);

    assert!(!script.contains('\u{2028}'));
    assert!(!script.contains('\u{2029}'));
    assert!(script.contains("\\u2028"));
    assert!(script.contains("\\u2029"));

    let parsed: serde_json::Value = serde_json::from_str(payload(&script)).expect("valid json");
    assert_eq!(parsed, state);
}

#[test]
fn escape_function_leaves_plain_json_untouched() {
    let json = r#"{"title":"Hello","count":2,"ok":true}"#;

    assert_eq!(escape_json_for_script(json), json);
}

#[test]
fn escape_function_handles_empty_input() {
    assert_eq!(escape_json_for_script(""), "");
    assert_eq!(hydration_script("{}"), format!("{PREFIX}{{}}{SUFFIX}"));
}

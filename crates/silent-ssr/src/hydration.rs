const STATE_PREFIX: &str = "<script>globalThis.__SILENT_STATE__=";
const STATE_SUFFIX: &str = ";</script>";

pub fn hydration_script(state_json: &str) -> String {
    let mut output =
        String::with_capacity(state_json.len() + STATE_PREFIX.len() + STATE_SUFFIX.len());
    output.push_str(STATE_PREFIX);
    escape_json_for_script_into(state_json, &mut output);
    output.push_str(STATE_SUFFIX);
    output
}

pub fn hydration_script_with_nonce(state_json: &str, nonce: Option<&str>) -> String {
    let mut output = String::with_capacity(state_json.len() + STATE_PREFIX.len() + 32);
    output.push_str("<script");
    if let Some(nonce) = nonce.filter(|nonce| !nonce.is_empty()) {
        output.push_str(" nonce=\"");
        crate::escape::escape_html_into(&mut output, nonce);
        output.push('"');
    }
    output.push_str(">globalThis.__SILENT_STATE__=");
    escape_json_for_script_into(state_json, &mut output);
    output.push_str(STATE_SUFFIX);
    output
}

pub fn escape_json_for_script(json: &str) -> String {
    let mut output = String::with_capacity(json.len());
    escape_json_for_script_into(json, &mut output);
    output
}

pub(crate) fn escape_json_for_script_into(json: &str, output: &mut String) {
    for character in json.chars() {
        match character {
            '<' => output.push_str("\\u003c"),
            '>' => output.push_str("\\u003e"),
            '&' => output.push_str("\\u0026"),
            '\u{2028}' => output.push_str("\\u2028"),
            '\u{2029}' => output.push_str("\\u2029"),
            other => output.push(other),
        }
    }
}

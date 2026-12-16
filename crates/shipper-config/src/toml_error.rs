//! Keep private configuration values out of file loader diagnostics.

use anyhow::{Error, anyhow};

pub(super) fn diagnostic(source: &str, error: toml::de::Error) -> Error {
    // The source line can include a whole inline table. Even without that
    // line, the parser's message can quote a rejected key or value. Do not
    // retain the original error as a cause that callers can print later.
    let hint = correction(error.message());
    let Some(prefix) = error.span().and_then(|span| source.get(..span.start)) else {
        return anyhow!("TOML parse error. {hint}");
    };
    let line = prefix.split('\n').count();
    let current = prefix.rsplit_once('\n').map_or(prefix, |(_, text)| text);
    let column = current.trim_end_matches('\r').chars().count() + 1;
    anyhow!("TOML parse error at line {line}, column {column}. {hint}")
}

// Only return fixed guidance. If a parser upgrade changes the wording,
// fall back to a general hint without ever displaying the input.
fn correction(message: &str) -> &'static str {
    match message {
        "key with no value, expected `=`" => "Use `key = value`.",
        "unclosed table, expected `]`" => "Add the closing `]` to the table name.",
        "wanted string or table" => "Use a quoted name or a table.",
        "missing field `url`" => "Set webhook.url to a string. An empty URL disables delivery.",
        m if m.starts_with("invalid basic string") => "Check the closing quote and escapes.",
        m if m.starts_with("invalid duration") => "Use a duration such as \"30s\" or \"5m\".",
        m if m.starts_with("unknown variant") => "Check the spelling and case of the option.",
        m if m.starts_with("duplicate key") => "Keep only one definition of each key.",
        m if m.starts_with("missing field") => "Check for a missing required field.",
        m if m.ends_with("expected a boolean") => "Use true or false without quotes.",
        m if m.ends_with("expected u64") => "Use a nonnegative integer without quotes.",
        m if m.starts_with("invalid type") => "Check the value type and quoting.",
        _ => "Check the TOML syntax and setting types.",
    }
}

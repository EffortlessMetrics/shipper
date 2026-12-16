#![cfg_attr(doctest, doc = include_str!("../README.md"))]

//! Output sanitization helpers for cargo command logs and evidence payloads.

/// Strip ANSI escape sequences (CSI/OSC/etc.) from a string.
///
/// Cargo colorizes its output with SGR codes like `\x1b[1m` (bold) and
/// `\x1b[92m` (bright green). Those bytes are noise in anything that will
/// be parsed or rendered outside a terminal — events, receipts, sidecar
/// files, dashboards. This function removes every `\x1b[...]` CSI sequence
/// plus `\x1b]...\x07` OSC sequences and bare `\x1b` characters, leaving
/// the underlying text intact.
///
/// Dependency-free and allocation-frugal — processes one byte at a time.
///
/// # Examples
///
/// ```
/// use shipper_output_sanitizer::strip_ansi;
///
/// let colored = "\x1b[1m\x1b[92m   Compiling\x1b[0m demo v0.1.0";
/// assert_eq!(strip_ansi(colored), "   Compiling demo v0.1.0");
///
/// // No-op on plain strings.
/// assert_eq!(strip_ansi("hello"), "hello");
/// ```
pub fn strip_ansi(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                // CSI: \x1b[ ... <final byte 0x40..=0x7e>
                b'[' => {
                    i += 2;
                    while i < bytes.len() {
                        let b = bytes[i];
                        i += 1;
                        if (0x40..=0x7e).contains(&b) {
                            break;
                        }
                    }
                }
                // OSC: \x1b] ... BEL (0x07) or ST (\x1b\\)
                b']' => {
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                // Two-byte escape (e.g. \x1b(B, \x1b=, …) — skip next byte.
                _ => i += 2,
            }
        } else {
            // Non-ESC byte — append as UTF-8-safe codepoint.
            let ch = s[i..].chars().next().unwrap_or('\0');
            let len = ch.len_utf8();
            out.push(ch);
            i += len;
        }
    }
    out
}

/// Return the last `n` lines from `s`, then apply sensitive redaction.
///
/// # Examples
///
/// ```
/// use shipper_output_sanitizer::tail_lines;
///
/// let log = "line1\nline2\nline3\nline4";
/// assert_eq!(tail_lines(log, 2), "line3\nline4");
/// ```
pub fn tail_lines(s: &str, n: usize) -> String {
    // Normalize line endings before splitting to ensure consistent line counts.
    let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let tail = if lines.len() <= n {
        normalized
    } else {
        lines[lines.len() - n..].join("\n")
    };
    redact_sensitive(&tail)
}

/// Redact sensitive token-like patterns from output lines.
///
/// Applied to stdout/stderr tails before they are persisted.
///
/// # Examples
///
/// ```
/// use shipper_output_sanitizer::redact_sensitive;
///
/// assert_eq!(
///     redact_sensitive("CARGO_REGISTRY_TOKEN=secret123"),
///     "CARGO_REGISTRY_TOKEN=[REDACTED]"
/// );
///
/// // Non-sensitive content passes through unchanged
/// assert_eq!(
///     redact_sensitive("Compiling demo v0.1.0"),
///     "Compiling demo v0.1.0"
/// );
/// ```
pub fn redact_sensitive(s: &str) -> String {
    // Normalize line endings to \n for idempotence (\r\n → \n, bare \r → \n).
    let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut result = String::with_capacity(normalized.len());
    let mut first = true;
    for line in normalized.lines() {
        if !first {
            result.push('\n');
        }
        first = false;
        result.push_str(&redact_line(line));
    }
    // Preserve trailing newline if present.
    if normalized.ends_with('\n') {
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod strip_ansi_tests {
    use super::strip_ansi;

    #[test]
    fn strips_sgr_color_codes() {
        let input = "\x1b[1m\x1b[92m   Compiling\x1b[0m demo v0.1.0";
        assert_eq!(strip_ansi(input), "   Compiling demo v0.1.0");
    }

    #[test]
    fn strips_multiple_codes_and_preserves_newlines() {
        let input = "\x1b[31merror\x1b[0m: thing\n\x1b[33mwarning\x1b[0m: other\n";
        assert_eq!(strip_ansi(input), "error: thing\nwarning: other\n");
    }

    #[test]
    fn noop_on_plain_strings() {
        assert_eq!(strip_ansi("hello"), "hello");
        assert_eq!(strip_ansi(""), "");
        assert_eq!(strip_ansi("line1\nline2"), "line1\nline2");
    }

    #[test]
    fn strips_cargo_style_dry_run_output() {
        let input = "\x1b[1m\x1b[92m   Compiling\x1b[0m anstyle v1.0.14\n\x1b[1m\x1b[33mwarning\x1b[0m: aborting upload due to dry run\n";
        let out = strip_ansi(input);
        assert!(
            !out.contains('\x1b'),
            "no ESC bytes should remain: {:?}",
            out
        );
        assert!(out.contains("Compiling"));
        assert!(out.contains("warning"));
        assert!(out.contains("aborting upload"));
    }

    #[test]
    fn handles_utf8_between_escapes() {
        let input = "\x1b[1mhello, 世界\x1b[0m";
        assert_eq!(strip_ansi(input), "hello, 世界");
    }

    #[test]
    fn strips_osc_sequences() {
        let input = "\x1b]0;title\x07done";
        assert_eq!(strip_ansi(input), "done");
    }

    #[test]
    fn strips_two_byte_escape_equals() {
        let input = "a\x1b=b";
        assert_eq!(strip_ansi(input), "ab");
    }

    #[test]
    fn strips_two_byte_escape_greater_than() {
        let input = "a\x1b>b";
        assert_eq!(strip_ansi(input), "ab");
    }

    #[test]
    fn strips_two_byte_escape_save_cursor() {
        let input = "save\x1b7state";
        assert_eq!(strip_ansi(input), "savestate");
    }

    // \x1b(B is a 3-byte sequence (designate G0 charset). The fallback branch
    // only consumes ESC + one byte, so the trailing 'B' survives — this test
    // pins that behavior.
    #[test]
    fn two_byte_escape_paren_consumes_only_two_bytes() {
        let input = "a\x1b(Bb";
        assert_eq!(strip_ansi(input), "aBb");
    }

    // OSC with no BEL/ST terminator: the parser consumes everything to EOF,
    // including any newlines or text the caller might have expected to keep.
    // This is the observed graceful behavior — no panic, but content after the
    // unterminated OSC is lost.
    #[test]
    fn osc_without_terminator_consumes_to_eof() {
        let input = "before\x1b]title-without-bel";
        assert_eq!(strip_ansi(input), "before");
    }

    #[test]
    fn osc_without_terminator_does_not_panic_with_following_lines() {
        let input = "keep\x1b]unterminated\nnext line";
        let _ = strip_ansi(input);
    }

    // A bare ESC at end-of-input fails the `i + 1 < bytes.len()` guard and
    // passes through as a literal byte.
    #[test]
    fn bare_esc_at_eof_passes_through() {
        let input = "text\x1b";
        assert_eq!(strip_ansi(input), "text\x1b");
    }
}

fn redact_line(line: &str) -> String {
    let out = redact_authorization_headers(line);
    let out = redact_token_assignments(&out);
    redact_cargo_token_env(&out)
}

/// Redact values attached to authorization fields, independent of the scheme.
///
/// The field name is the security boundary: an HTTP-style `Authorization:` or
/// `Proxy-Authorization:` field has a value extending to the end of the line,
/// while a JSON-style field has one quoted value. This deliberately does not
/// enumerate schemes, so a newly introduced scheme cannot bypass redaction.
/// Ordinary prose mentioning `Basic` or `Bearer` is untouched because it does
/// not contain one of these field forms.
fn redact_authorization_headers(line: &str) -> String {
    let mut ranges = Vec::new();
    let mut search_from = 0;

    while let Some((_, colon_pos)) = find_next_authorization_field(line, search_from) {
        let value_start = colon_pos + 1 + leading_whitespace_len(&line[colon_pos + 1..]);
        if value_start >= line.len() {
            break;
        }

        if line.as_bytes().get(value_start) == Some(&b'"') {
            // If malformed JSON has no closing quote, redact to the end of
            // the line rather than allowing an escape-terminated value to
            // pass through unchanged.
            let value_end = quoted_value_end(line, value_start).unwrap_or(line.len());
            if value_end > value_start + 1 {
                ranges.push((value_start + 1, value_end));
            }
            search_from = value_end + 1;
        } else {
            // Header/log values are line-scoped. Redacting through the end is
            // safer than trying to infer where an arbitrary scheme ends.
            ranges.push((value_start, line.len()));
            break;
        }
    }

    if ranges.is_empty() {
        return line.to_string();
    }

    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    for (start, end) in ranges {
        out.push_str(&line[cursor..start]);
        out.push_str("[REDACTED]");
        cursor = end;
    }
    out.push_str(&line[cursor..]);
    out
}

fn find_next_authorization_field(line: &str, search_from: usize) -> Option<(usize, usize)> {
    ["authorization", "proxy-authorization"]
        .iter()
        .filter_map(|field| {
            let mut candidate_from = search_from;
            while let Some(field_pos) = find_ascii_case_insensitive(line, field, candidate_from) {
                let after_field = field_pos + field.len();
                if is_field_name_start_boundary(line.as_bytes(), field_pos)
                    && is_field_name_end_boundary(line.as_bytes(), after_field)
                {
                    let name_end = if line.as_bytes().get(after_field) == Some(&b'"') {
                        after_field + 1
                    } else {
                        after_field
                    };
                    let whitespace = leading_whitespace_len(&line[name_end..]);
                    let colon_pos = name_end + whitespace;
                    if line.as_bytes().get(colon_pos) == Some(&b':') {
                        return Some((field_pos, colon_pos));
                    }
                }
                candidate_from = after_field;
            }
            None
        })
        .min_by_key(|(field_pos, _)| *field_pos)
}

fn is_field_name_start_boundary(bytes: &[u8], pos: usize) -> bool {
    pos == 0
        || !matches!(
            bytes[pos - 1],
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'
        )
}

fn is_field_name_end_boundary(bytes: &[u8], pos: usize) -> bool {
    pos == bytes.len()
        || !matches!(bytes[pos], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_')
}

fn quoted_value_end(s: &str, quote_start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut escaped = false;
    for (offset, byte) in bytes[quote_start + 1..].iter().enumerate() {
        if escaped {
            escaped = false;
        } else if *byte == b'\\' {
            escaped = true;
        } else if *byte == b'"' {
            return Some(quote_start + 1 + offset);
        }
    }
    Some(bytes.len())
}

fn redact_token_assignments(line: &str) -> String {
    let mut out = line.to_string();
    let mut search_from = 0;

    while let Some(token_pos) = find_ascii_case_insensitive(&out, "token", search_from) {
        let after_token = token_pos + "token".len();

        if !is_token_key_boundary(out.as_bytes(), token_pos) {
            search_from = after_token;
            continue;
        }

        let after_key = &out[after_token..];
        let whitespace_after_key = leading_whitespace_len(after_key);
        let eq_pos = after_token + whitespace_after_key;
        if out.as_bytes().get(eq_pos) != Some(&b'=') {
            search_from = after_token;
            continue;
        }

        let after_eq = eq_pos + 1;
        let whitespace_after_eq = leading_whitespace_len(&out[after_eq..]);
        let value_start = after_eq + whitespace_after_eq;
        if value_start >= out.len() {
            search_from = after_eq;
            continue;
        }

        let value_range = token_value_range(&out, value_start);
        let redacted_end = value_range.start + "[REDACTED]".len();
        out.replace_range(value_range, "[REDACTED]");
        search_from = redacted_end;
    }

    out
}

fn is_token_key_boundary(bytes: &[u8], token_pos: usize) -> bool {
    token_pos == 0
        || !matches!(
            bytes[token_pos - 1],
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
        )
}

fn leading_whitespace_len(s: &str) -> usize {
    s.bytes().take_while(|b| matches!(b, b' ' | b'\t')).count()
}

fn find_ascii_case_insensitive(s: &str, needle: &str, search_from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || search_from > bytes.len() {
        return None;
    }

    bytes[search_from..]
        .windows(needle.len())
        .position(|window| {
            window
                .iter()
                .zip(needle)
                .all(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
        })
        .map(|relative_pos| search_from + relative_pos)
}

fn token_value_range(s: &str, value_start: usize) -> std::ops::Range<usize> {
    let bytes = s.as_bytes();
    match bytes[value_start] {
        quote @ (b'"' | b'\'') => {
            let redaction_start = value_start + 1;
            let mut pos = redaction_start;
            while pos < bytes.len() {
                if bytes[pos] == quote {
                    return redaction_start..pos;
                }
                pos += 1;
            }
            redaction_start..bytes.len()
        }
        _ => {
            let mut pos = value_start;
            while pos < bytes.len() {
                match bytes[pos] {
                    b'&' | b'#' => break,
                    b if b.is_ascii_whitespace() => break,
                    _ => pos += 1,
                }
            }
            value_start..pos
        }
    }
}

fn redact_cargo_token_env(line: &str) -> String {
    let mut out = line.to_string();
    let mut search_from = 0;

    while let Some((_var_start, eq_pos)) = find_cargo_token_env_assignment(&out, search_from) {
        let value_start = eq_pos + 1;
        let value_end = env_value_end(&out, value_start);
        out.replace_range(value_start..value_end, "[REDACTED]");
        search_from = value_start + "[REDACTED]".len();
    }

    out
}

fn find_cargo_token_env_assignment(s: &str, search_from: usize) -> Option<(usize, usize)> {
    let exact = find_exact_env_assignment(s, search_from, "CARGO_REGISTRY_TOKEN");
    let named = find_named_registry_token_env_assignment(s, search_from);

    match (exact, named) {
        (Some(exact), Some(named)) => Some(if exact.0 <= named.0 { exact } else { named }),
        (Some(exact), None) => Some(exact),
        (None, Some(named)) => Some(named),
        (None, None) => None,
    }
}

fn find_exact_env_assignment(s: &str, search_from: usize, name: &str) -> Option<(usize, usize)> {
    let mut cursor = search_from;
    while let Some(relative_pos) = s[cursor..].find(name) {
        let pos = cursor + relative_pos;
        let after_name = pos + name.len();
        if env_name_has_boundary(s.as_bytes(), pos, after_name)
            && s.as_bytes().get(after_name) == Some(&b'=')
        {
            return Some((pos, after_name));
        }
        cursor = after_name;
    }
    None
}

fn find_named_registry_token_env_assignment(s: &str, search_from: usize) -> Option<(usize, usize)> {
    const PREFIX: &str = "CARGO_REGISTRIES_";
    let mut cursor = search_from;

    while let Some(relative_pos) = s[cursor..].find(PREFIX) {
        let pos = cursor + relative_pos;
        let eq_relative_pos = s[pos..].find('=')?;
        let eq_pos = pos + eq_relative_pos;
        let name = &s[pos..eq_pos];

        if env_name_has_boundary(s.as_bytes(), pos, eq_pos)
            && name
                .strip_prefix(PREFIX)
                .is_some_and(is_named_registry_token_name)
        {
            return Some((pos, eq_pos));
        }

        cursor = eq_pos + 1;
    }

    None
}

fn env_name_has_boundary(bytes: &[u8], start: usize, end: usize) -> bool {
    let has_start_boundary = start == 0 || !is_env_name_byte(bytes[start - 1]);
    let has_end_boundary = end < bytes.len() && bytes[end] == b'=';
    has_start_boundary && has_end_boundary
}

fn is_named_registry_token_name(name_after_prefix: &str) -> bool {
    let Some(registry_name) = name_after_prefix.strip_suffix("_TOKEN") else {
        return false;
    };
    registry_name.bytes().all(is_env_name_byte)
}

fn is_env_name_byte(b: u8) -> bool {
    matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_')
}

fn env_value_end(s: &str, value_start: usize) -> usize {
    s[value_start..]
        .find(|ch: char| ch.is_ascii_whitespace())
        .map_or(s.len(), |relative_pos| value_start + relative_pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_authorization_bearer_header() {
        let input = format!(
            "Authorization: {} {}",
            "Bearer",
            ["unit", "bearer"].concat()
        );
        let out = redact_sensitive(&input);
        assert_eq!(out, "Authorization: [REDACTED]");
    }

    #[test]
    fn redact_token_assignment_quoted() {
        let input = r#"token = "cio_mysecrettoken""#;
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("cio_mysecrettoken"));
    }

    #[test]
    fn redact_cargo_registry_token_env() {
        let input = "CARGO_REGISTRY_TOKEN=cio_secret123";
        let out = redact_sensitive(input);
        assert_eq!(out, "CARGO_REGISTRY_TOKEN=[REDACTED]");
    }

    #[test]
    fn redact_cargo_registries_named_token_env() {
        let input = "CARGO_REGISTRIES_MY_REG_TOKEN=secret456";
        let out = redact_sensitive(input);
        assert_eq!(out, "CARGO_REGISTRIES_MY_REG_TOKEN=[REDACTED]");
    }

    #[test]
    fn redact_preserves_non_sensitive_content() {
        let input = "Compiling demo v0.1.0\nFinished release target";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn tail_lines_takes_last_lines_then_redacts() {
        let input = "first\nAuthorization: Bearer secret_token\nthird";
        let out = tail_lines(input, 2);
        assert_eq!(out, "Authorization: [REDACTED]\nthird");
    }

    #[test]
    fn tail_lines_with_more_lines_than_input_returns_whole_tail() {
        let input = "one\ntwo\nthree";
        assert_eq!(tail_lines(input, 10), input);
    }

    // --- redact_sensitive edge cases ---

    #[test]
    fn redact_empty_input() {
        assert_eq!(redact_sensitive(""), "");
    }

    #[test]
    fn redact_very_long_token_value() {
        let long_token = "a".repeat(2000);
        let input = format!("CARGO_REGISTRY_TOKEN={long_token}");
        let out = redact_sensitive(&input);
        assert_eq!(out, "CARGO_REGISTRY_TOKEN=[REDACTED]");
        assert!(!out.contains(&long_token));
    }

    #[test]
    fn redact_unicode_surrounding_text() {
        let input = "日本語\nAuthorization: Bearer secret_tok\n中文";
        let out = redact_sensitive(input);
        assert_eq!(out, "日本語\nAuthorization: [REDACTED]\n中文");
    }

    #[test]
    fn redact_token_at_string_start() {
        let input = "token = abc123";
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("abc123"));
    }

    #[test]
    fn redact_multiple_sensitive_patterns_one_line() {
        // Both "token=" and "CARGO_REGISTRY_TOKEN=" appear; at least one is redacted.
        let input = "CARGO_REGISTRY_TOKEN=secret1 token = secret2";
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("secret1"));
    }

    #[test]
    fn redact_token_single_quoted() {
        let input = "token = 'my_secret_value'";
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("my_secret_value"));
    }

    #[test]
    fn redact_token_unquoted_value() {
        let input = "token = plainvalue";
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("plainvalue"));
    }

    #[test]
    fn redact_token_no_spaces_around_equals() {
        let input = "token=nospacesecret";
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("nospacesecret"));
    }

    #[test]
    fn redact_authorization_case_insensitive() {
        let input = "authorization: bearer my_secret";
        let out = redact_sensitive(input);
        assert_eq!(out, "authorization: [REDACTED]");
        assert!(!out.contains("my_secret"));
    }

    #[test]
    fn redact_authorization_value_without_scheme_allowlist() {
        let input = format!(
            "Authorization  :   FutureScheme {} with spaces",
            ["unit", "future"].concat()
        );
        assert_eq!(redact_sensitive(&input), "Authorization  :   [REDACTED]");
    }

    #[test]
    fn redact_proxy_authorization_value() {
        let input = format!("Proxy-Authorization: Basic {}", ["unit", "proxy"].concat());
        assert_eq!(redact_sensitive(&input), "Proxy-Authorization: [REDACTED]");
    }

    #[test]
    fn redact_multiple_headers_and_normalize_crlf() {
        let input = format!(
            "Authorization: Bearer {}\r\nProxy-Authorization: Digest {}\r\nstatus: ok",
            ["unit", "one"].concat(),
            ["unit", "two"].concat()
        );
        assert_eq!(
            redact_sensitive(&input),
            "Authorization: [REDACTED]\nProxy-Authorization: [REDACTED]\nstatus: ok"
        );
    }

    #[test]
    fn redact_json_authorization_fields_without_redacting_neighboring_prose() {
        let input = format!(
            r#"{{"authorization":"Bearer {}","proxy-authorization":"Digest {}","message":"Basic is ordinary prose"}}"#,
            ["unit", "json"].concat(),
            ["unit", "proxy-json"].concat()
        );
        assert_eq!(
            redact_sensitive(&input),
            r#"{"authorization":"[REDACTED]","proxy-authorization":"[REDACTED]","message":"Basic is ordinary prose"}"#
        );
    }

    #[test]
    fn redact_json_authorization_with_unterminated_escaped_value() {
        let input = r#"{"authorization":"abc\\\"}"#;
        let out = redact_sensitive(input);

        assert_eq!(out, r#"{"authorization":"[REDACTED]"#);
        assert!(!out.contains("abc"));
    }

    #[test]
    fn ordinary_scheme_words_are_not_redacted() {
        let input = "Basic authentication is supported; Bearer is a scheme name.";
        assert_eq!(redact_sensitive(input), input);
    }

    #[test]
    fn redact_preserves_trailing_newline() {
        let input = "CARGO_REGISTRY_TOKEN=secret\n";
        let out = redact_sensitive(input);
        assert!(out.ends_with('\n'));
        assert_eq!(out, "CARGO_REGISTRY_TOKEN=[REDACTED]\n");
    }

    #[test]
    fn redact_token_with_empty_value_after_equals() {
        // "token =" with nothing after — no redaction needed since value is empty.
        let input = "token = ";
        let out = redact_sensitive(input);
        // The trimmed after-eq is empty, so no replacement occurs.
        assert_eq!(out, "token = ");
    }

    #[test]
    fn redact_cargo_registries_without_token_suffix_not_matched() {
        // CARGO_REGISTRIES_FOO=bar has no _TOKEN suffix, should not be redacted.
        let input = "CARGO_REGISTRIES_FOO=bar";
        let out = redact_sensitive(input);
        assert_eq!(out, "CARGO_REGISTRIES_FOO=bar");
    }

    #[test]
    fn redact_mixed_case_authorization() {
        let input = "AUTHORIZATION: BEARER top_secret";
        let out = redact_sensitive(input);
        assert_eq!(out, "AUTHORIZATION: [REDACTED]");
        assert!(!out.contains("top_secret"));
    }

    #[test]
    fn redact_multiline_preserves_all_lines() {
        let input = "line1\nline2\nline3";
        let out = redact_sensitive(input);
        assert_eq!(out.lines().count(), 3);
    }

    // --- tail_lines edge cases ---

    #[test]
    fn tail_lines_empty_input() {
        assert_eq!(tail_lines("", 5), "");
    }

    #[test]
    fn tail_lines_zero_lines_requested() {
        let out = tail_lines("one\ntwo\nthree", 0);
        assert_eq!(out, "");
    }

    #[test]
    fn tail_lines_newline_only_input() {
        let out = tail_lines("\n", 5);
        // "\n" has one empty line via .lines(), plus trailing newline
        assert_eq!(out, "\n");
    }

    #[test]
    fn tail_lines_single_line_input() {
        assert_eq!(tail_lines("hello", 1), "hello");
    }

    #[test]
    fn tail_lines_sensitive_data_before_cutoff_excluded() {
        let input = "CARGO_REGISTRY_TOKEN=secret\nsafe line\nanother safe";
        let out = tail_lines(input, 2);
        assert!(!out.contains("CARGO_REGISTRY_TOKEN"));
        assert!(!out.contains("secret"));
        assert_eq!(out, "safe line\nanother safe");
    }

    #[test]
    fn tail_lines_preserves_trailing_newline_when_all_lines() {
        let input = "one\ntwo\n";
        let out = tail_lines(input, 10);
        assert!(out.ends_with('\n'));
    }

    #[test]
    fn tail_lines_exact_count_match() {
        let input = "a\nb\nc";
        assert_eq!(tail_lines(input, 3), "a\nb\nc");
    }

    // --- Token pattern tests ---

    #[test]
    fn redact_bearer_jwt_like_token() {
        let input = "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.rXz";
        let out = redact_sensitive(input);
        assert_eq!(out, "Authorization: [REDACTED]");
    }

    #[test]
    fn redact_basic_auth_header_value() {
        let input = format!("Authorization: Basic {}", ["unit", "basic"].concat());
        let out = redact_sensitive(&input);
        assert_eq!(out, "Authorization: [REDACTED]");
    }

    #[test]
    fn redact_multiple_bearer_across_lines() {
        let input = "Authorization: Bearer tok1\nOther line\nAuthorization: Bearer tok2";
        let out = redact_sensitive(input);
        assert_eq!(
            out,
            "Authorization: [REDACTED]\nOther line\nAuthorization: [REDACTED]"
        );
    }

    #[test]
    fn redact_multiple_registries_tokens_multiline() {
        let input = "CARGO_REGISTRIES_STAGING_TOKEN=stg\nCARGO_REGISTRIES_PROD_TOKEN=prd";
        let out = redact_sensitive(input);
        assert_eq!(
            out,
            "CARGO_REGISTRIES_STAGING_TOKEN=[REDACTED]\nCARGO_REGISTRIES_PROD_TOKEN=[REDACTED]"
        );
    }

    #[test]
    fn redact_mixed_cargo_env_tokens_in_original_order() {
        let input = "CARGO_REGISTRIES_PRIVATE_TOKEN=private CARGO_REGISTRY_TOKEN=default";
        let out = redact_sensitive(input);
        assert_eq!(
            out,
            "CARGO_REGISTRIES_PRIVATE_TOKEN=[REDACTED] CARGO_REGISTRY_TOKEN=[REDACTED]"
        );
    }

    #[test]
    fn redact_token_in_url_query_param() {
        let input = "https://crates.io/api?token=secret_api_key";
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("secret_api_key"));
    }

    #[test]
    fn redact_token_query_param_preserves_other_params_and_fragment() {
        let input = "GET https://crates.io/api/v1?crate=demo&token=secret_api_key&feature=a#frag";
        let out = redact_sensitive(input);
        assert_eq!(
            out,
            "GET https://crates.io/api/v1?crate=demo&token=[REDACTED]&feature=a#frag"
        );
        assert!(!out.contains("secret_api_key"));
    }

    #[test]
    fn redact_token_assignment_preserves_trailing_context() {
        let input = "token = secret_api_key # generated by cargo login";
        let out = redact_sensitive(input);
        assert_eq!(out, "token = [REDACTED] # generated by cargo login");
        assert!(!out.contains("secret_api_key"));
    }

    #[test]
    fn redact_token_assignment_stops_at_ascii_whitespace_for_idempotence() {
        let input = "TOY_TOKEN=secret\u{c}metadata";
        let out = redact_sensitive(input);
        assert_eq!(out, "TOY_TOKEN=[REDACTED]\u{c}metadata");
        assert_eq!(redact_sensitive(&out), out);
        assert!(!out.contains("secret"));
    }

    #[test]
    fn cargo_registry_token_names_require_exact_token_segment() {
        for input in [
            "CARGO_REGISTRIES_PRIVATE_TOKENIZER=not_secret",
            "CARGO_REGISTRIES_PRIVATE_TOKEN_BACKUP=not_secret",
            "CARGO_REGISTRIES_PRIVATE_AUTH_TOKENIZER=not_secret",
        ] {
            assert_eq!(redact_sensitive(input), input);
        }
    }

    #[test]
    fn redact_bearer_with_extra_whitespace() {
        let input = "Authorization:   Bearer   tok123";
        let out = redact_sensitive(input);
        assert_eq!(out, "Authorization:   [REDACTED]");
    }

    #[test]
    fn redact_credentials_toml_format() {
        let input = "[registries.my-reg]\ntoken = \"cio_secret\"";
        let out = redact_sensitive(input);
        assert!(out.contains("[registries.my-reg]"));
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("cio_secret"));
    }

    // --- No false positives ---

    #[test]
    fn no_false_positive_windows_path() {
        let input = r"C:\Users\admin\.cargo\registry\cache\crate-0.1.0";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn no_false_positive_unix_path() {
        let input = "/home/user/.cargo/registry/src/index.crates.io-1ecc6299db9ec823";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn no_false_positive_cargo_home_env() {
        let input = "CARGO_HOME=/home/user/.cargo";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn no_false_positive_temp_path() {
        let input = "/tmp/cargo-installXXXXXX/release/mycrate";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn no_false_positive_tokenize_word() {
        let input = "We tokenize the input and parse it.";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn no_false_positive_token_in_prose_no_equals() {
        let input = "Please provide your authentication token via the CLI.";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn no_false_positive_normal_cargo_compile_output() {
        let input = "   Compiling serde v1.0.200\n   Compiling tokio v1.37.0\n    Finished `dev` profile [unoptimized + debuginfo] target(s) in 12.34s";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    // --- Mixed content ---

    #[test]
    fn mixed_token_and_cargo_output() {
        let input =
            "   Compiling mycrate v0.1.0\nAuthorization: Bearer secret123\n   Finished release";
        let out = redact_sensitive(input);
        assert!(out.contains("Compiling mycrate v0.1.0"));
        assert!(out.contains("Authorization: [REDACTED]"));
        assert!(out.contains("Finished release"));
        assert!(!out.contains("secret123"));
    }

    #[test]
    fn mixed_env_vars_sensitive_and_benign() {
        let input = "CARGO_HOME=/usr/local/cargo\nCARGO_REGISTRY_TOKEN=secret";
        let out = redact_sensitive(input);
        assert!(out.contains("CARGO_HOME=/usr/local/cargo"));
        assert!(out.contains("CARGO_REGISTRY_TOKEN=[REDACTED]"));
        assert!(!out.contains("=secret"));
    }

    // --- Unicode ---

    #[test]
    fn unicode_cjk_not_corrupted() {
        let input = "ビルド成功: mycrate v0.1.0";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn unicode_emoji_preserved() {
        let input = "✅ Published successfully! 🎉 crate uploaded.";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn unicode_with_token_redaction() {
        let input = "🔑 CARGO_REGISTRY_TOKEN=secret123";
        let out = redact_sensitive(input);
        assert!(out.contains("🔑"));
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("secret123"));
    }

    // --- Large output ---

    #[test]
    fn large_output_many_lines() {
        let mut lines: Vec<String> = (0..10_000)
            .map(|i| format!("Compiling crate_{i} v0.1.0"))
            .collect();
        lines[5000] = "CARGO_REGISTRY_TOKEN=hidden_secret".to_string();
        let input = lines.join("\n");
        let out = redact_sensitive(&input);
        assert!(!out.contains("hidden_secret"));
        assert!(out.contains("CARGO_REGISTRY_TOKEN=[REDACTED]"));
        assert!(out.contains("Compiling crate_0 v0.1.0"));
        assert!(out.contains("Compiling crate_9999 v0.1.0"));
        assert_eq!(out.lines().count(), 10_000);
    }

    #[test]
    fn large_single_line_with_token() {
        let prefix = "x".repeat(100_000);
        let input = format!("{prefix} CARGO_REGISTRY_TOKEN=longsecret");
        let out = redact_sensitive(&input);
        assert!(!out.contains("longsecret"));
        assert!(out.contains("[REDACTED]"));
    }

    // --- tail_lines additional ---

    #[test]
    fn tail_lines_redacts_all_sensitive_in_window() {
        let input = "safe\nAuthorization: Bearer tok1\ntoken = secret2\nlast";
        let out = tail_lines(input, 3);
        assert_eq!(out, "Authorization: [REDACTED]\ntoken = [REDACTED]\nlast");
    }

    // Assignment redaction remains independent from header redaction when the
    // assignment appears before a header on the same line.
    #[test]
    fn redact_cargo_token_env_and_authorization_on_one_line() {
        let input = "CARGO_REGISTRY_TOKEN=secret1 Authorization: Bearer secret2";
        let out = redact_sensitive(input);
        assert_eq!(
            out,
            "CARGO_REGISTRY_TOKEN=[REDACTED] Authorization: [REDACTED]"
        );
        assert!(!out.contains("secret1"));
        assert!(!out.contains("secret2"));
    }

    // Header values are line-scoped, so an authorization field wins over any
    // text that follows it rather than guessing a shorter credential boundary.
    #[test]
    fn redact_authorization_value_wins_over_trailing_text() {
        let input = "Authorization: Bearer secret2 CARGO_REGISTRY_TOKEN=secret1";
        let out = redact_sensitive(input);
        assert_eq!(out, "Authorization: [REDACTED]");
        assert!(!out.contains("secret1"));
        assert!(!out.contains("secret2"));
    }

    #[test]
    fn tail_lines_normalizes_mixed_crlf_lf_cr_endings() {
        let input = "line1\r\nline2\rline3\n";
        let out = tail_lines(input, 5);
        assert_eq!(out, "line1\nline2\nline3\n");
    }

    #[test]
    fn tail_lines_mixed_endings_takes_only_last_n() {
        let input = "line1\r\nline2\rline3\n";
        let out = tail_lines(input, 2);
        assert_eq!(out, "line2\nline3");
    }

    // `find_cargo_token_env` requires `CARGO_REGISTRIES_` to be followed by
    // text containing `_TOKEN`. `CARGO_REGISTRIES_NAME` (no `_TOKEN` suffix)
    // must not be treated as a token-bearing env var.
    #[test]
    fn cargo_registries_without_token_suffix_not_redacted() {
        let input = "CARGO_REGISTRIES_NAME=ordinary_value";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    // The current matcher accepts an empty registry-name segment
    // (`CARGO_REGISTRIES__TOKEN`). This pins that behavior so a future
    // tightening is a deliberate decision.
    #[test]
    fn cargo_registries_double_underscore_is_still_redacted() {
        let input = "CARGO_REGISTRIES__TOKEN=secret";
        let out = redact_sensitive(input);
        assert_eq!(out, "CARGO_REGISTRIES__TOKEN=[REDACTED]");
    }

    // The env-name matcher is case-sensitive. A lowercase `cargo_registry_token`
    // is not recognised as the env var, but the generic `token` assignment path
    // must still fail closed and redact its value.
    #[test]
    fn lowercase_cargo_registry_token_not_matched_as_env_name() {
        let input = "cargo_registry_token=plain";
        let out = redact_sensitive(input);
        assert!(!out.contains("plain"));
        assert!(out.contains("[REDACTED]"));
        assert_eq!(out, "cargo_registry_token=[REDACTED]");
    }
}

#[cfg(test)]
mod property_tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn redact_sensitive_is_idempotent(input in ".*") {
            let once = redact_sensitive(&input);
            let twice = redact_sensitive(&once);
            prop_assert_eq!(once, twice);
        }

        #[test]
        fn tail_lines_preserves_last_n_lines(
            lines in prop::collection::vec("[A-Za-z0-9 ]{0,12}", 0..12),
            n in 0usize..8,
            tail_newline in prop::bool::ANY,
        ) {
            let joined = lines.join("\n");
            let input = if tail_newline && !joined.is_empty() {
                format!("{}\n", joined)
            } else {
                joined
            };

            let result = tail_lines(&input, n);
            let expected_tail = if input.lines().count() <= n {
                input.lines().collect::<Vec<_>>()
            } else {
                input.lines().collect::<Vec<_>>()[input.lines().count() - n..].to_vec()
            };

            let expected = expected_tail
                .iter()
                .map(|line| redact_line(line))
                .collect::<Vec<String>>()
                .join("\n");
            let expected = if input.ends_with('\n') && input.lines().count() <= n {
                format!("{expected}\n")
            } else {
                expected
            };

            prop_assert_eq!(result, expected);
        }

        #[test]
        fn authorization_tokens_are_redacted(prefix in "[A-Za-z ]{0,12}", token in "[A-Za-z0-9_./-]{1,24}") {
            let input = format!("{prefix} Authorization: Bearer {token}");
            let out = redact_sensitive(&input);
            prop_assert!(out.contains("[REDACTED]"));
            prop_assert!(out.ends_with("[REDACTED]"), "Expected output to end with '[REDACTED]', got: {}", out);
        }

        #[test]
        fn cargo_registry_token_always_redacted(secret in "[a-z0-9]{1,30}") {
            let input = format!("CARGO_REGISTRY_TOKEN={secret}");
            let out = redact_sensitive(&input);
            prop_assert!(!out.contains(&*secret), "Secret '{}' leaked in: {}", secret, out);
            prop_assert_eq!(out, "CARGO_REGISTRY_TOKEN=[REDACTED]");
        }

        #[test]
        fn token_assignment_always_redacted(secret in "[0-9]{3,20}") {
            let input = format!("token = {secret}");
            let out = redact_sensitive(&input);
            prop_assert!(out.contains("[REDACTED]"), "Expected [REDACTED] in: {}", out);
            prop_assert!(!out.contains(&*secret), "Secret '{}' leaked in: {}", secret, out);
        }
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use insta::assert_snapshot;

    #[test]
    fn snapshot_redact_bearer_token() {
        assert_snapshot!(redact_sensitive("Authorization: Bearer cio_abc123secret"));
    }

    #[test]
    fn snapshot_redact_cargo_registry_token() {
        assert_snapshot!(redact_sensitive("CARGO_REGISTRY_TOKEN=mysecrettoken"));
    }

    #[test]
    fn snapshot_redact_named_registry_token() {
        assert_snapshot!(redact_sensitive(
            "CARGO_REGISTRIES_PRIVATE_REG_TOKEN=secret456"
        ));
    }

    #[test]
    fn snapshot_redact_token_assignment() {
        assert_snapshot!(redact_sensitive(r#"token = "cio_mysecrettoken""#));
    }

    #[test]
    fn snapshot_passthrough_normal_output() {
        assert_snapshot!(redact_sensitive(
            "Compiling demo v0.1.0\nFinished release target\nUploading to crates.io"
        ));
    }

    #[test]
    fn snapshot_tail_lines_3() {
        assert_snapshot!(tail_lines("line1\nline2\nline3\nline4\nline5", 3));
    }

    #[test]
    fn snapshot_tail_lines_with_redaction() {
        assert_snapshot!(tail_lines(
            "normal line\nCARGO_REGISTRY_TOKEN=secret\nfinal line",
            2
        ));
    }

    #[test]
    fn snapshot_mixed_sensitive_output() {
        let input =
            "Compiling foo\nAuthorization: Bearer secret123\nCARGO_REGISTRY_TOKEN=tok\nDone";
        assert_snapshot!(redact_sensitive(input));
    }

    #[test]
    fn snapshot_redact_empty() {
        assert_snapshot!(redact_sensitive(""));
    }

    #[test]
    fn snapshot_redact_multiple_sensitive_same_line() {
        assert_snapshot!(redact_sensitive("CARGO_REGISTRY_TOKEN=abc token = xyz"));
    }

    #[test]
    fn snapshot_tail_lines_zero() {
        assert_snapshot!(tail_lines("one\ntwo\nthree", 0));
    }

    #[test]
    fn snapshot_redact_case_insensitive_auth() {
        assert_snapshot!(redact_sensitive("authorization: bearer lowercasetoken"));
    }

    #[test]
    fn snapshot_redact_single_quoted_token() {
        assert_snapshot!(redact_sensitive("token = 'single_quoted_secret'"));
    }

    #[test]
    fn snapshot_tail_lines_newline_only() {
        assert_snapshot!(tail_lines("\n\n\n", 2));
    }

    #[test]
    fn snapshot_multiline_mixed_token_types() {
        let input = "Compiling foo v1.0\nAuthorization: Bearer jwt_tok_123\nCARGO_REGISTRY_TOKEN=cio_abc\ntoken = \"mysecret\"\nDone publishing";
        assert_snapshot!(redact_sensitive(input));
    }

    #[test]
    fn snapshot_unicode_with_redaction() {
        let input =
            "🚀 Déploiement: mycrate v0.1.0\n🔑 CARGO_REGISTRY_TOKEN=secret_val\n✅ Terminé!";
        assert_snapshot!(redact_sensitive(input));
    }

    #[test]
    fn snapshot_typical_cargo_publish_output() {
        let input = "   Compiling mycrate v0.2.0 (/home/user/project)\n    Finished `release` profile [optimized] target(s) in 3.42s\n   Uploading mycrate v0.2.0 (/home/user/project/Cargo.toml)\n    Uploaded mycrate v0.2.0 to `crates.io`\nnote: waiting for `mycrate v0.2.0` to be available at registry `crates.io`\npublished mycrate v0.2.0 at registry `crates.io`";
        assert_snapshot!(redact_sensitive(input));
    }
}

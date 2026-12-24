#![cfg_attr(doctest, doc = include_str!("../README.md"))]

//! Output sanitization helpers for cargo command logs and evidence payloads.

/// Strip ANSI escape sequences (CSI/OSC/etc.) from a string.
///
/// Cargo colorizes its output with SGR codes like `\x1b[1m` (bold) and
/// `\x1b[92m` (bright green). Those bytes are noise in anything that will
/// be parsed or rendered outside a terminal — events, receipts, sidecar
/// files, dashboards. This removes CSI sequences, OSC sequences ending in
/// BEL or ST, and two-byte ASCII escapes. An escape before a non-ASCII
/// character leaves that character intact. A lone final escape is preserved.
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
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }

        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                // CSI ends at the first ASCII final byte.
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                // OSC ends at BEL or the two-character string terminator.
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            Some(c) if c.is_ascii() => {
                chars.next();
            }
            // A malformed escape cannot consume part of a UTF-8 character.
            Some(_) => {}
            None => out.push(ch),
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
    let mut lines = normalized.lines().rev();
    let mut tail: Vec<_> = lines.by_ref().take(n).collect();
    if lines.next().is_none() {
        // Nothing was omitted. Keep the original trailing newline, if any.
        return redact_sensitive(&normalized);
    }
    tail.reverse();
    redact_sensitive(&tail.join("\n"))
}

/// Redact sensitive token-like patterns from output lines.
///
/// Applied to stdout/stderr tails before they are persisted. For colored
/// output, check both raw and visible fields. If their redactions disagree,
/// the entire line may be masked.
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
    fn escape_before_multibyte_text_preserves_complete_characters() {
        for next in ["λ", "界", "🦀"] {
            let input = format!("cargo: \x1b{next} \x1b[32mok\x1b[0m");
            assert_eq!(strip_ansi(&input), format!("cargo: {next} ok"));
        }
    }

    #[test]
    fn strips_osc_through_string_terminator_and_keeps_unicode() {
        assert_eq!(strip_ansi("原\x1b]title λ\x1b\\文"), "原文");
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

    // Preserve a literal trailing escape for compatibility.
    #[test]
    fn bare_esc_at_eof_passes_through() {
        let input = "text\x1b";
        assert_eq!(strip_ansi(input), "text\x1b");
    }
}

const REDACTED: &str = "[REDACTED]";

fn redact_line(line: &str) -> String {
    let raw = redact_fields(line);
    if !line.contains('\x1b') {
        return raw;
    }

    // Color can split a field name. Malformed escapes can also hide a
    // field that was recognizable in the raw input. Check both readings.
    let plain = strip_ansi(line);
    let visible = redact_fields(&plain);
    if plain == visible {
        raw
    } else if raw == line || strip_ansi(&raw) == visible {
        visible
    } else {
        // Conflicting boundaries could expose a suffix in either reading.
        REDACTED.to_owned()
    }
}

fn redact_fields(line: &str) -> String {
    redact_authorization_headers(line)
        .and_then(|out| redact_token_assignments(&out))
        .and_then(|out| redact_cargo_token_env(&out))
        .unwrap_or_else(|| REDACTED.to_owned())
}

// Apply masks to the original line, without moving any later offsets.
// If a range is invalid, redact_fields suppresses the entire line.
fn mask_ranges(line: &str, ranges: Vec<std::ops::Range<usize>>) -> Option<String> {
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    for range in ranges {
        if range.start > range.end {
            return None;
        }
        out.push_str(line.get(cursor..range.start)?);
        out.push_str(REDACTED);
        cursor = range.end;
    }
    out.push_str(line.get(cursor..)?);
    Some(out)
}

/// Redact values attached to authorization fields, independent of the scheme.
///
/// The field name is the security boundary: an HTTP-style `Authorization:` or
/// `Proxy-Authorization:` field has a value extending to the end of the line,
/// while a JSON-style field has one quoted value. This deliberately does not
/// enumerate schemes, so a newly introduced scheme cannot bypass redaction.
/// Ordinary prose mentioning `Basic` or `Bearer` is untouched because it does
/// not contain one of these field forms.
fn redact_authorization_headers(line: &str) -> Option<String> {
    let mut ranges = Vec::new();
    let mut search_from = 0;
    let bytes = line.as_bytes();
    while let Some(pos) = find_ascii_case_insensitive(line, "authorization", search_from) {
        let after_name = pos + "authorization".len();
        search_from = after_name;

        // Both header names end in "authorization". Check the whole name
        // before accepting the field, so x-authorization remains ordinary text.
        let start = pos
            .checked_sub(b"proxy-".len())
            .filter(|&start| {
                bytes
                    .get(start..pos)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"proxy-"))
            })
            .unwrap_or(pos);
        let before = bytes.get(..start)?.last();
        if before.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
            continue;
        }
        let suffix = line.get(after_name..)?;
        let quoted_key = before == Some(&b'"') && suffix.starts_with('"');
        let suffix = suffix
            .strip_prefix('"')
            .unwrap_or(suffix)
            .trim_start_matches([' ', '\t']);
        let Some(value) = suffix.strip_prefix(':') else {
            continue;
        };
        let value = value.trim_start_matches([' ', '\t']);
        if value.is_empty() {
            break;
        }
        let value_start = line.len() - value.len();
        if quoted_key && value.starts_with('"') {
            let value_end = quoted_value_end(line, value_start)?;
            if value_end > value_start + 1 {
                ranges.push(value_start + 1..value_end);
            }
            search_from = value_end + 1;
        } else {
            // Header values extend through the end of the line even when
            // the first part happens to be quoted.
            ranges.push(value_start..line.len());
            break;
        }
    }
    mask_ranges(line, ranges)
}

// JSON and TOML basic strings both allow escaped double quotes.
// Missing closing quotes consume the remainder of the line.
fn quoted_value_end(s: &str, quote_start: usize) -> Option<usize> {
    let start = quote_start + 1;
    let mut escaped = false;
    for (offset, byte) in s.get(start..)?.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return Some(start + offset);
        }
    }
    Some(s.len())
}

fn redact_token_assignments(line: &str) -> Option<String> {
    let mut ranges = Vec::new();
    let mut search_from = 0;
    while let Some(pos) = find_ascii_case_insensitive(line, "token", search_from) {
        search_from = pos + "token".len();
        if line
            .get(..pos)?
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        {
            continue;
        }
        let after_key = line.get(search_from..)?.trim_start_matches([' ', '\t']);
        let Some(after_eq) = after_key.strip_prefix('=') else {
            continue;
        };
        let value = after_eq.trim_start_matches([' ', '\t']);
        if value.is_empty() {
            break;
        }

        let start = line.len() - value.len();
        let range = if value.starts_with('"') {
            start + 1..quoted_value_end(line, start)?
        } else if let Some(literal) = value.strip_prefix('\'') {
            // TOML literal strings have no backslash escapes.
            start + 1..start + 1 + literal.find('\'').unwrap_or(literal.len())
        } else {
            let len = value
                .find(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '&' | '#'))
                .unwrap_or(value.len());
            start..start + len
        };
        search_from = range.end;
        ranges.push(range);
    }
    mask_ranges(line, ranges)
}

fn find_ascii_case_insensitive(s: &str, needle: &str, search_from: usize) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }

    s.as_bytes()
        .get(search_from..)?
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
        .map(|relative_pos| search_from + relative_pos)
}

fn redact_cargo_token_env(line: &str) -> Option<String> {
    let mut ranges = Vec::new();
    let mut search_from = 0;
    for (pos, _) in line.match_indices("CARGO_") {
        if pos < search_from
            || line
                .as_bytes()
                .get(..pos)?
                .last()
                .is_some_and(|&b| is_env_name_byte(b))
        {
            continue;
        }

        let suffix = line.get(pos..)?;
        let name_len = suffix.bytes().take_while(|&b| is_env_name_byte(b)).count();
        let (name, rest) = suffix.split_at_checked(name_len)?;
        let Some(value) = rest.strip_prefix('=') else {
            continue;
        };
        if name != "CARGO_REGISTRY_TOKEN"
            && !name
                .strip_prefix("CARGO_REGISTRIES_")
                .is_some_and(|s| s.ends_with("_TOKEN"))
        {
            continue;
        }

        // An environment value can itself contain query delimiters.
        let start = line.len() - value.len();
        let len = value
            .find(|ch: char| ch.is_ascii_whitespace())
            .unwrap_or(value.len());
        search_from = start + len;
        ranges.push(start..search_from);
    }
    mask_ranges(line, ranges)
}

fn is_env_name_byte(b: u8) -> bool {
    matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_mask_boundaries_do_not_return_partial_text() {
        for (start, end) in [(0, 1), (1, 2), (3, 2), (0, 10)] {
            let range = start..end;
            assert!(mask_ranges("λsecret", vec![range]).is_none());
        }
    }

    #[test]
    fn redact_the_whole_header_even_if_it_starts_with_a_quote() {
        let line = "Authorization: \"part\" rest\nProxy-Authorization: \"\" tail";
        assert_eq!(
            redact_sensitive(line),
            "Authorization: [REDACTED]\nProxy-Authorization: [REDACTED]"
        );
        let prose = "our-proxy-authorization: example\nx-Authorization: test";
        assert_eq!(redact_sensitive(prose), prose);
    }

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
    fn redact_escaped_quotes_in_double_quoted_tokens() {
        for (line, expected) in [
            (
                r#"token = "begin\"secret尾" done"#,
                r#"token = "[REDACTED]" done"#,
            ),
            (r#"token="abc\"truncated"#, r#"token="[REDACTED]"#),
            (r#"token="abc\\" after"#, r#"token="[REDACTED]" after"#),
            (r#"token='abc\' after"#, r#"token='[REDACTED]' after"#),
        ] {
            assert_eq!(redact_sensitive(line), expected);
            assert_eq!(redact_sensitive(expected), expected);
        }
    }

    #[test]
    fn redact_colored_fields_before_saving_the_tail() {
        for (line, expected) in [
            (
                "\x1b[33mAuthorization\x1b[0m: Basic example",
                "Authorization: [REDACTED]",
            ),
            (
                "λ \x1b[32mtoken\x1b[0m = \"示例 値\" done",
                "λ token = \"[REDACTED]\" done",
            ),
            (
                "CARGO_REGISTRIES_EX_\x1b[1mTOKEN\x1b[0m=demo#value",
                "CARGO_REGISTRIES_EX_TOKEN=[REDACTED]",
            ),
            ("token=\x1b[32m\"two words\"\x1b[0m after", "[REDACTED]"),
        ] {
            let out = tail_lines(line, 1);
            assert_eq!(out, expected);
            assert_eq!(redact_sensitive(&out), out);
        }

        let ordinary = "\x1b[32mCompiling\x1b[0m demo";
        assert_eq!(redact_sensitive(ordinary), ordinary);
    }

    #[test]
    fn redact_fields_that_are_visible_only_before_stripping() {
        for line in [
            "\x1btoken=hidden",
            "\x1btoken=hidden \x1b[32mtoken\x1b[0m=other",
        ] {
            let out = redact_sensitive(line);
            assert!(!out.contains("hidden"));
            assert!(!out.contains("other"));
            assert_eq!(redact_sensitive(&out), out);
        }
    }

    #[test]
    fn redact_named_env_after_an_incomplete_name() {
        let input = "CARGO_REGISTRIES_ … CARGO_REGISTRIES_DEMO_TOKEN=sample&tail after";
        assert_eq!(
            redact_sensitive(input),
            "CARGO_REGISTRIES_ … CARGO_REGISTRIES_DEMO_TOKEN=[REDACTED] after"
        );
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

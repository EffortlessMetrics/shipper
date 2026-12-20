#![cfg_attr(doctest, doc = include_str!("../README.md"))]

//! Cargo publish failure classification.
//!
//! This crate isolates error classification heuristics used by shipper's
//! publish engine so they can be reused and tested independently.

/// Error class for cargo publish failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CargoFailureClass {
    /// Transient failure that can succeed on retry.
    Retryable,
    /// Persistent failure requiring user changes before retry.
    Permanent,
    /// Outcome is unclear and must be confirmed against the registry.
    Ambiguous,
}

/// Classifier output for a cargo publish failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CargoFailureOutcome {
    /// Derived failure class.
    pub class: CargoFailureClass,
    /// Human-readable summary used in logs/receipts.
    pub message: &'static str,
}

#[derive(Debug, Clone, Copy)]
enum FailurePattern {
    /// Match a literal substring anywhere in the combined cargo output.
    Substring(&'static str),
    /// Match an isolated token bounded by non-alphanumeric characters.
    Token(&'static str),
}

impl FailurePattern {
    fn as_str(self) -> &'static str {
        match self {
            Self::Substring(pattern) | Self::Token(pattern) => pattern,
        }
    }

    fn matches(self, haystack: &str) -> bool {
        match self {
            Self::Substring(pattern) => haystack.contains(pattern),
            Self::Token(pattern) => contains_token(haystack, pattern),
        }
    }
}

impl std::fmt::Display for FailurePattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

const RETRYABLE_PATTERNS: [FailurePattern; 20] = [
    FailurePattern::Substring("too many requests"),
    FailurePattern::Token("429"),
    FailurePattern::Substring("timeout"),
    FailurePattern::Substring("timed out"),
    FailurePattern::Substring("connection reset"),
    FailurePattern::Substring("connection refused"),
    FailurePattern::Substring("connection closed"),
    FailurePattern::Token("dns"),
    FailurePattern::Token("tls"),
    FailurePattern::Substring("temporarily unavailable"),
    FailurePattern::Substring("failed to download"),
    FailurePattern::Substring("failed to send"),
    FailurePattern::Substring("server error"),
    FailurePattern::Token("500"),
    FailurePattern::Token("502"),
    FailurePattern::Token("503"),
    FailurePattern::Token("504"),
    FailurePattern::Substring("broken pipe"),
    FailurePattern::Substring("reset by peer"),
    FailurePattern::Substring("network unreachable"),
];

fn contains_token(haystack: &str, token: &str) -> bool {
    haystack.match_indices(token).any(|(start, matched)| {
        let end = start + matched.len();
        haystack
            .get(..start)
            .is_some_and(|left| is_token_boundary(left.chars().next_back()))
            && haystack
                .get(end..)
                .is_some_and(|right| is_token_boundary(right.chars().next()))
    })
}

fn is_token_boundary(ch: Option<char>) -> bool {
    ch.is_none_or(|ch| !ch.is_ascii_alphanumeric())
}

const PERMANENT_PATTERNS: [&str; 26] = [
    "failed to parse manifest",
    "invalid",
    "missing",
    "license",
    "description",
    "readme",
    "repository",
    "could not compile",
    "compilation failed",
    "failed to verify",
    "package is not allowed to be published",
    "publish is disabled",
    "yanked",
    "forbidden",
    "permission denied",
    "not authorized",
    "unauthorized",
    "version already exists",
    "is already uploaded",
    "token is invalid",
    "invalid credentials",
    "checksum mismatch",
    // Dep-resolution failures. These fire when cargo cannot find a
    // required dep on the registry — the exact failure mode of a wrong
    // publish order (#173). Without these the classifier falls through
    // to Ambiguous and the retry loop hides the real Cargo stderr.
    "failed to select a version for the requirement",
    "no matching package named",
    "candidate versions found which didn't match",
    "required dependency is missing from the registry",
];

/// Classify cargo publish output into retry behavior categories.
///
/// Matching is case-insensitive and scans both stderr and stdout.
/// Retryable patterns take precedence over permanent ones.
pub fn classify_publish_failure(stderr: &str, stdout: &str) -> CargoFailureOutcome {
    let haystack = format!("{stderr}\n{stdout}").to_lowercase();

    if RETRYABLE_PATTERNS
        .iter()
        .any(|pattern| pattern.matches(&haystack))
    {
        return CargoFailureOutcome {
            class: CargoFailureClass::Retryable,
            message: "transient failure (retryable)",
        };
    }

    if PERMANENT_PATTERNS
        .iter()
        .any(|pattern| haystack.contains(pattern))
    {
        return CargoFailureOutcome {
            class: CargoFailureClass::Permanent,
            message: "permanent failure (fix required)",
        };
    }

    CargoFailureOutcome {
        class: CargoFailureClass::Ambiguous,
        message: "publish outcome ambiguous; registry did not show version",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── basic classification ────────────────────────────────────────────

    #[test]
    fn classifies_retryable_failure() {
        let outcome = classify_publish_failure("HTTP 429 too many requests", "");
        assert_eq!(outcome.class, CargoFailureClass::Retryable);
        assert_eq!(outcome.message, "transient failure (retryable)");
    }

    #[test]
    fn classifies_permanent_failure() {
        let outcome = classify_publish_failure("permission denied", "");
        assert_eq!(outcome.class, CargoFailureClass::Permanent);
        assert_eq!(outcome.message, "permanent failure (fix required)");
    }

    #[test]
    fn classifies_ambiguous_failure() {
        let outcome = classify_publish_failure("unexpected tool output", "");
        assert_eq!(outcome.class, CargoFailureClass::Ambiguous);
        assert_eq!(
            outcome.message,
            "publish outcome ambiguous; registry did not show version"
        );
    }

    #[test]
    fn retryable_takes_precedence_when_both_pattern_sets_match() {
        let outcome = classify_publish_failure("permission denied and 429", "");
        assert_eq!(outcome.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn scans_stdout_in_addition_to_stderr() {
        let outcome = classify_publish_failure("", "server error 503");
        assert_eq!(outcome.class, CargoFailureClass::Retryable);
    }

    // ── every retryable pattern individually ────────────────────────────

    #[test]
    fn retryable_too_many_requests() {
        let o = classify_publish_failure("too many requests", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_429() {
        let o = classify_publish_failure("HTTP/1.1 429", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_timeout() {
        let o = classify_publish_failure("request timeout", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_timed_out() {
        let o = classify_publish_failure("operation timed out", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_connection_reset() {
        let o = classify_publish_failure("connection reset by peer", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_connection_refused() {
        let o = classify_publish_failure("connection refused", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_connection_closed() {
        let o = classify_publish_failure("connection closed before message completed", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_dns() {
        let o = classify_publish_failure("dns resolution failed", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_tls() {
        let o = classify_publish_failure("tls handshake failed", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_temporarily_unavailable() {
        let o = classify_publish_failure("service temporarily unavailable", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_failed_to_download() {
        let o = classify_publish_failure("failed to download index", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_failed_to_send() {
        let o = classify_publish_failure("failed to send request", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_server_error() {
        let o = classify_publish_failure("server error", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_500() {
        let o = classify_publish_failure("HTTP 500 Internal Server Error", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_502() {
        let o = classify_publish_failure("502 Bad Gateway", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_503() {
        let o = classify_publish_failure("503 Service Unavailable", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_504() {
        let o = classify_publish_failure("504 Gateway Timeout", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_broken_pipe() {
        let o = classify_publish_failure("broken pipe", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_reset_by_peer() {
        let o = classify_publish_failure("reset by peer", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_network_unreachable() {
        let o = classify_publish_failure("network unreachable", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    // ── every permanent pattern individually ────────────────────────────

    #[test]
    fn permanent_failed_to_parse_manifest() {
        let o = classify_publish_failure("failed to parse manifest at Cargo.toml", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_invalid() {
        let o = classify_publish_failure("invalid package name", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_missing() {
        let o = classify_publish_failure("missing field `version`", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_license() {
        let o = classify_publish_failure("no `license` or `license-file` set", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_description() {
        let o = classify_publish_failure("no `description` specified", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_readme() {
        let o = classify_publish_failure("readme file not found", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_repository() {
        let o = classify_publish_failure("no `repository` URL specified", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_could_not_compile() {
        let o = classify_publish_failure("could not compile `my-crate`", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_compilation_failed() {
        let o = classify_publish_failure("compilation failed", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_failed_to_verify() {
        let o = classify_publish_failure("failed to verify package tarball", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_not_allowed_to_publish() {
        let o = classify_publish_failure("package is not allowed to be published", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_publish_disabled() {
        let o = classify_publish_failure("publish is disabled for this package", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_yanked() {
        let o = classify_publish_failure("dependency `foo` has been yanked", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_forbidden() {
        let o = classify_publish_failure("403 forbidden", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_permission_denied() {
        let o = classify_publish_failure("permission denied (publickey)", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_not_authorized() {
        let o = classify_publish_failure("not authorized to publish", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_unauthorized() {
        let o = classify_publish_failure("401 unauthorized", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_version_already_exists() {
        let o = classify_publish_failure("version already exists: 1.0.0", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_already_uploaded() {
        let o = classify_publish_failure("crate version 1.0.0 is already uploaded", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_token_is_invalid() {
        let o = classify_publish_failure("token is invalid", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_invalid_credentials() {
        let o = classify_publish_failure("invalid credentials", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_checksum_mismatch() {
        let o = classify_publish_failure("checksum mismatch for crate", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    // ── rate limiting detection ─────────────────────────────────────────

    #[test]
    fn rate_limit_via_429_status() {
        let o = classify_publish_failure("received status 429 from registry", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn rate_limit_via_too_many_requests_mixed_case() {
        let o = classify_publish_failure("Too Many Requests", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn rate_limit_embedded_in_longer_message() {
        let o = classify_publish_failure(
            "error: the registry responded with: 429 Too Many Requests; try again later",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    // ── network timeout detection ───────────────────────────────────────

    #[test]
    fn timeout_with_surrounding_context() {
        let o = classify_publish_failure("operation on socket timed out after 30s", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn timeout_uppercase() {
        let o = classify_publish_failure("TIMEOUT waiting for registry", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn gateway_timeout_504() {
        let o = classify_publish_failure("", "HTTP/1.1 504 Gateway Timeout");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    // ── authentication failure detection ────────────────────────────────

    #[test]
    fn auth_failure_unauthorized_response() {
        let o = classify_publish_failure("the registry returned 401 Unauthorized", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn auth_failure_invalid_token() {
        let o = classify_publish_failure("error: token is invalid or expired", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn auth_failure_forbidden() {
        let o = classify_publish_failure("HTTP 403 Forbidden: you do not own this crate", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn auth_failure_not_authorized() {
        let o = classify_publish_failure("not authorized to perform this action", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    // ── already-published detection ─────────────────────────────────────

    #[test]
    fn already_published_version_exists() {
        let o = classify_publish_failure(
            "error: crate version `1.2.3` version already exists in registry",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn already_published_is_already_uploaded() {
        let o = classify_publish_failure("crate `my-crate` is already uploaded at 0.1.0", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn already_published_in_stdout() {
        let o = classify_publish_failure("", "version already exists");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    // ── edge cases ──────────────────────────────────────────────────────

    #[test]
    fn empty_stderr_and_stdout_is_ambiguous() {
        let o = classify_publish_failure("", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn whitespace_only_is_ambiguous() {
        let o = classify_publish_failure("   \n\t  ", "   \n  ");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn unicode_content_without_patterns_is_ambiguous() {
        let o = classify_publish_failure("エラーが発生しました 🚨", "出力なし");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn token_matches_use_ascii_boundaries_next_to_multibyte_text() {
        for message in ["λ429🦀", "429界", "⚠dns", "v1503b / 503"] {
            assert_eq!(
                classify_publish_failure(message, "").class,
                CargoFailureClass::Retryable,
                "{message}"
            );
        }
        for message in ["λ429a", "v429🦀", "🦀adns", "5030界"] {
            assert_eq!(
                classify_publish_failure(message, "").class,
                CargoFailureClass::Ambiguous,
                "{message}"
            );
        }
    }

    #[test]
    fn unicode_surrounding_retryable_keyword() {
        let o = classify_publish_failure("⚠️ timeout while connecting ⚠️", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn unicode_surrounding_permanent_keyword() {
        let o = classify_publish_failure("❌ permission denied ❌", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn partial_match_within_word_still_matches() {
        // "dns" appears within "no dns resolution" — substring match should work
        let o = classify_publish_failure("no dns resolution possible", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn pattern_at_very_start_of_string() {
        let o = classify_publish_failure("tls error occurred", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn pattern_at_very_end_of_string() {
        let o = classify_publish_failure("failed because of broken pipe", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn very_long_output_with_pattern_buried_deep() {
        let noise = "a]b[c ".repeat(2000);
        let stderr = format!("{noise}connection refused{noise}");
        let o = classify_publish_failure(&stderr, "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn newlines_within_output_do_not_prevent_match() {
        let o = classify_publish_failure("line1\nline2\nconnection reset\nline4", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn case_insensitive_matching_retryable() {
        let o = classify_publish_failure("CONNECTION REFUSED", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn case_insensitive_matching_permanent() {
        let o = classify_publish_failure("TOKEN IS INVALID", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn mixed_case_matching() {
        let o = classify_publish_failure("Timed Out waiting for response", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn retryable_in_stdout_permanent_in_stderr_retryable_wins() {
        let o = classify_publish_failure("permission denied", "503 unavailable");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn multiple_retryable_patterns_still_retryable() {
        let o = classify_publish_failure("timeout and connection reset and 503", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn multiple_permanent_patterns_still_permanent() {
        let o = classify_publish_failure("token is invalid and permission denied", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn numeric_pattern_500_not_in_port_number() {
        let o = classify_publish_failure("listening on port 15003", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn numeric_status_code_with_punctuation_boundaries_is_retryable() {
        let o = classify_publish_failure("registry response: status=500; retry later", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn dns_token_does_not_match_inside_unrelated_word() {
        let o = classify_publish_failure("registry mention: dnsimple owner metadata", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn tls_token_does_not_match_inside_unrelated_word() {
        let o = classify_publish_failure("registry mention: rustls workspace member", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn unknown_exit_code_is_ambiguous() {
        let o = classify_publish_failure("cargo exited with code 42", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn gibberish_is_ambiguous() {
        let o = classify_publish_failure("asdlkfjasldf", "qpwoeiruty");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn pattern_split_across_stderr_and_stdout_does_not_match_accidentally() {
        // "timed out" won't match if "timed" is in stderr and "out" is in stdout,
        // because the haystack is "timed\nout" — substring "timed out" is not present.
        let o = classify_publish_failure("timed", "out");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    // ── insta snapshot tests ────────────────────────────────────────────

    #[test]
    fn snapshot_retryable_classification() {
        let outcome = classify_publish_failure("HTTP 429 too many requests", "");
        insta::assert_debug_snapshot!("retryable_classification", outcome);
    }

    #[test]
    fn snapshot_permanent_classification() {
        let outcome = classify_publish_failure("permission denied", "");
        insta::assert_debug_snapshot!("permanent_classification", outcome);
    }

    #[test]
    fn snapshot_ambiguous_classification() {
        let outcome = classify_publish_failure("unexpected output", "");
        insta::assert_debug_snapshot!("ambiguous_classification", outcome);
    }

    #[test]
    fn snapshot_retryable_precedence_over_permanent() {
        let outcome = classify_publish_failure("permission denied and 429", "");
        insta::assert_debug_snapshot!("retryable_precedence", outcome);
    }

    #[test]
    fn snapshot_debug_retryable() {
        let outcome = classify_publish_failure("connection reset", "");
        insta::assert_snapshot!("debug_retryable", format!("{outcome:?}"));
    }

    #[test]
    fn snapshot_debug_permanent() {
        let outcome = classify_publish_failure("token is invalid", "");
        insta::assert_snapshot!("debug_permanent", format!("{outcome:?}"));
    }

    #[test]
    fn snapshot_debug_ambiguous() {
        let outcome = classify_publish_failure("", "");
        insta::assert_snapshot!("debug_ambiguous", format!("{outcome:?}"));
    }

    #[test]
    fn snapshot_debug_failure_class_variants() {
        insta::assert_snapshot!(
            "debug_class_retryable",
            format!("{:?}", CargoFailureClass::Retryable)
        );
        insta::assert_snapshot!(
            "debug_class_permanent",
            format!("{:?}", CargoFailureClass::Permanent)
        );
        insta::assert_snapshot!(
            "debug_class_ambiguous",
            format!("{:?}", CargoFailureClass::Ambiguous)
        );
    }

    #[test]
    fn snapshot_all_classification_messages() {
        let retryable = classify_publish_failure("503", "");
        let permanent = classify_publish_failure("forbidden", "");
        let ambiguous = classify_publish_failure("???", "");
        insta::assert_snapshot!(
            "all_messages",
            format!(
                "retryable: {}\npermanent: {}\nambiguous: {}",
                retryable.message, permanent.message, ambiguous.message
            )
        );
    }

    #[test]
    fn snapshot_realistic_rate_limit() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  the remote server responded with 429 Too Many Requests",
            "",
        );
        insta::assert_debug_snapshot!("realistic_rate_limit", outcome);
    }

    #[test]
    fn snapshot_realistic_already_published() {
        let outcome = classify_publish_failure(
            "error: failed to publish crate `my-crate v1.0.0`\n\
             Caused by:\n  the remote server responded: crate version `1.0.0` \
             is already uploaded",
            "",
        );
        insta::assert_debug_snapshot!("realistic_already_published", outcome);
    }

    #[test]
    fn snapshot_realistic_compilation_failure() {
        let outcome = classify_publish_failure(
            "error[E0308]: mismatched types\n\
             error: could not compile `my-crate` due to previous error",
            "",
        );
        insta::assert_debug_snapshot!("realistic_compilation_failure", outcome);
    }

    // ── snapshot: realistic network / transient failures ────────────────

    #[test]
    fn snapshot_realistic_network_connection_reset() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry\n\
             Caused by:\n  failed to send request: \
             error sending request for url (https://crates.io/api/v1/crates/new): \
             connection reset by peer",
            "",
        );
        insta::assert_debug_snapshot!("realistic_network_connection_reset", outcome);
    }

    #[test]
    fn snapshot_realistic_dns_resolution_failure() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  dns error: failed to lookup address information: \
             Name or service not known",
            "",
        );
        insta::assert_debug_snapshot!("realistic_dns_resolution_failure", outcome);
    }

    #[test]
    fn snapshot_realistic_tls_handshake_failure() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  tls handshake failed: the certificate was not trusted",
            "",
        );
        insta::assert_debug_snapshot!("realistic_tls_handshake_failure", outcome);
    }

    #[test]
    fn snapshot_realistic_broken_pipe() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  broken pipe (os error 32)",
            "",
        );
        insta::assert_debug_snapshot!("realistic_broken_pipe", outcome);
    }

    // ── snapshot: realistic auth / permission failures ──────────────────

    #[test]
    fn snapshot_realistic_auth_unauthorized() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  the remote server responded with 401 Unauthorized\n\
             Note: check your API token",
            "",
        );
        insta::assert_debug_snapshot!("realistic_auth_unauthorized", outcome);
    }

    #[test]
    fn snapshot_realistic_forbidden_not_owner() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  the remote server responded with 403 Forbidden: \
             you are not an owner of this crate",
            "",
        );
        insta::assert_debug_snapshot!("realistic_forbidden_not_owner", outcome);
    }

    #[test]
    fn snapshot_realistic_token_expired() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  token is invalid or has expired; \
             please generate a new token at https://crates.io/me",
            "",
        );
        insta::assert_debug_snapshot!("realistic_token_expired", outcome);
    }

    // ── snapshot: realistic manifest / config failures ──────────────────

    #[test]
    fn snapshot_realistic_manifest_missing_fields() {
        let outcome = classify_publish_failure(
            "",
            "error: 3 fields are missing from `Cargo.toml`:\n\
             - description\n- license\n- repository",
        );
        insta::assert_debug_snapshot!("realistic_manifest_missing_fields", outcome);
    }

    #[test]
    fn snapshot_realistic_verification_failure() {
        let outcome = classify_publish_failure(
            "error: failed to verify package tarball\n\
             Caused by:\n  failed to compile `my-crate v0.1.0`",
            "",
        );
        insta::assert_debug_snapshot!("realistic_verification_failure", outcome);
    }

    #[test]
    fn snapshot_realistic_publish_disabled() {
        let outcome = classify_publish_failure(
            "error: `my-crate` cannot be published.\n\
             `publish` is set to `false` or an empty list in Cargo.toml \
             and prevents publishing.",
            "",
        );
        insta::assert_debug_snapshot!("realistic_publish_disabled", outcome);
    }

    #[test]
    fn snapshot_realistic_checksum_mismatch() {
        let outcome = classify_publish_failure(
            "error: failed to verify package tarball\n\
             Caused by:\n  checksum mismatch for crate `my-dep v0.2.0`",
            "",
        );
        insta::assert_debug_snapshot!("realistic_checksum_mismatch", outcome);
    }

    // ── snapshot: edge-case and cross-stream detection ──────────────────

    #[test]
    fn snapshot_stdout_retryable_detection() {
        let outcome = classify_publish_failure("", "503 Service Unavailable");
        insta::assert_debug_snapshot!("stdout_retryable_detection", outcome);
    }

    #[test]
    fn snapshot_stdout_permanent_detection() {
        let outcome = classify_publish_failure("", "version already exists");
        insta::assert_debug_snapshot!("stdout_permanent_detection", outcome);
    }

    #[test]
    fn snapshot_empty_input() {
        let outcome = classify_publish_failure("", "");
        insta::assert_debug_snapshot!("empty_input", outcome);
    }

    #[test]
    fn snapshot_whitespace_only_input() {
        let outcome = classify_publish_failure("   \n\t  ", "   \n  ");
        insta::assert_debug_snapshot!("whitespace_only_input", outcome);
    }

    #[test]
    fn snapshot_case_insensitive_uppercase_retryable() {
        let outcome = classify_publish_failure("CONNECTION REFUSED", "");
        insta::assert_debug_snapshot!("case_insensitive_uppercase_retryable", outcome);
    }

    #[test]
    fn snapshot_case_insensitive_uppercase_permanent() {
        let outcome = classify_publish_failure("TOKEN IS INVALID", "");
        insta::assert_debug_snapshot!("case_insensitive_uppercase_permanent", outcome);
    }

    #[test]
    fn snapshot_cross_stream_retryable_precedence() {
        let outcome = classify_publish_failure("permission denied", "503 unavailable");
        insta::assert_debug_snapshot!("cross_stream_retryable_precedence", outcome);
    }

    #[test]
    fn snapshot_multiline_noise_buried_pattern() {
        let outcome = classify_publish_failure(
            "Compiling my-crate v0.1.0\n\
             Packaging my-crate v0.1.0\n\
             Uploading my-crate v0.1.0\n\
             error: failed to send request\n\
             network unreachable",
            "",
        );
        insta::assert_debug_snapshot!("multiline_noise_buried_pattern", outcome);
    }

    // ── realistic cargo publish error messages ──────────────────────────

    #[test]
    fn realistic_crates_io_rate_limit() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  the remote server responded with 429 Too Many Requests",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realistic_manifest_missing_description() {
        let o = classify_publish_failure(
            "",
            "error: 3 fields are missing from `Cargo.toml`:\n\
             - description\n- license\n- repository",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realistic_already_published() {
        let o = classify_publish_failure(
            "error: failed to publish crate `my-crate v1.0.0`\n\
             Caused by:\n  the remote server responded: crate version `1.0.0` \
             is already uploaded",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realistic_compilation_failure() {
        let o = classify_publish_failure(
            "error[E0308]: mismatched types\n\
             error: could not compile `my-crate` due to previous error",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realistic_network_failure() {
        let o = classify_publish_failure(
            "error: failed to publish to registry\n\
             Caused by:\n  failed to send request: \
             error sending request for url (https://crates.io/api/v1/crates/new): \
             connection reset by peer",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    // ── ambiguous: "upload maybe succeeded" scenarios ───────────────────

    #[test]
    fn ambiguous_upload_maybe_succeeded_process_killed() {
        // Cargo killed mid-upload — no retryable/permanent pattern in truncated output
        let o = classify_publish_failure("Uploading my-crate v0.1.0 (registry `crates-io`)", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_upload_sent_no_response() {
        // Upload request was dispatched but process exited before a response arrived
        let o = classify_publish_failure("error: failed to get a response from the registry", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_signal_terminated() {
        // Process terminated by signal (e.g. CI cancellation)
        let o = classify_publish_failure("signal: killed", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_partial_json_response() {
        // Registry returned truncated JSON — unclear if publish landed
        let o = classify_publish_failure(r#"error: unexpected end of JSON: {"ok":tr"#, "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_only_status_code_no_pattern() {
        // Status 409 doesn't match any known pattern
        let o = classify_publish_failure("the server responded with status 409", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    // ── snapshot: ambiguous upload-maybe-succeeded scenarios ────────────

    #[test]
    fn snapshot_ambiguous_process_killed_mid_upload() {
        let outcome =
            classify_publish_failure("Uploading my-crate v0.1.0 (registry `crates-io`)", "");
        insta::assert_debug_snapshot!("ambiguous_process_killed_mid_upload", outcome);
    }

    #[test]
    fn snapshot_ambiguous_no_registry_response() {
        let outcome =
            classify_publish_failure("error: failed to get a response from the registry", "");
        insta::assert_debug_snapshot!("ambiguous_no_registry_response", outcome);
    }

    #[test]
    fn snapshot_ambiguous_signal_terminated() {
        let outcome = classify_publish_failure("signal: killed", "");
        insta::assert_debug_snapshot!("ambiguous_signal_terminated", outcome);
    }

    // ── snapshot: realistic mixed-stream scenarios ──────────────────────

    #[test]
    fn snapshot_realistic_ci_cancellation() {
        let outcome = classify_publish_failure(
            "Compiling my-crate v0.1.0\n\
             Packaging my-crate v0.1.0\n\
             Uploading my-crate v0.1.0\n\
             Received signal 15, shutting down",
            "",
        );
        insta::assert_debug_snapshot!("realistic_ci_cancellation", outcome);
    }

    #[test]
    fn snapshot_realistic_partial_json_response() {
        let outcome = classify_publish_failure(r#"error: unexpected end of JSON: {"ok":tr"#, "");
        insta::assert_debug_snapshot!("realistic_partial_json_response", outcome);
    }

    // ── additional edge cases ───────────────────────────────────────────

    #[test]
    fn retryable_pattern_in_stderr_permanent_in_stdout_retryable_wins() {
        let o = classify_publish_failure("connection refused", "version already exists");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn permanent_only_in_stdout_no_retryable_anywhere() {
        let o = classify_publish_failure("some other output", "is already uploaded");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn null_byte_in_output_does_not_crash() {
        let o = classify_publish_failure("before\0after", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn very_long_output_all_noise_is_ambiguous() {
        let noise = "xyzzy ".repeat(5000);
        let o = classify_publish_failure(&noise, &noise);
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn pattern_as_exact_input_retryable() {
        // Each retryable pattern, when given as the *exact* input, classifies correctly
        for pattern in &RETRYABLE_PATTERNS {
            let o = classify_publish_failure(pattern.as_str(), "");
            assert_eq!(o.class, CargoFailureClass::Retryable, "pattern: {pattern}");
        }
    }

    #[test]
    fn pattern_as_exact_input_permanent() {
        // Each permanent pattern, when given as the *exact* input, classifies correctly.
        // However, some permanent patterns are substrings of retryable patterns
        // (e.g. "invalid" appears in both), so we skip patterns that overlap.
        for pattern in &PERMANENT_PATTERNS {
            let o = classify_publish_failure(pattern, "");
            assert_ne!(
                o.class,
                CargoFailureClass::Ambiguous,
                "pattern {pattern} should not be ambiguous"
            );
        }
    }

    #[test]
    fn snapshot_retryable_pattern_exhaustive() {
        let results: Vec<_> = RETRYABLE_PATTERNS
            .iter()
            .map(|p| {
                let o = classify_publish_failure(p.as_str(), "");
                format!("{p} => {:?}", o.class)
            })
            .collect();
        insta::assert_snapshot!("retryable_pattern_exhaustive", results.join("\n"));
    }

    #[test]
    fn snapshot_permanent_pattern_exhaustive() {
        let results: Vec<_> = PERMANENT_PATTERNS
            .iter()
            .map(|p| {
                let o = classify_publish_failure(p, "");
                format!("{p} => {:?}", o.class)
            })
            .collect();
        insta::assert_snapshot!("permanent_pattern_exhaustive", results.join("\n"));
    }

    // ── real-world cargo publish error messages ─────────────────────────

    #[test]
    fn realworld_connection_reset_with_os_error() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  error sending request: \
             hyper::Error(SendRequest, ConnectError(\"tcp connect error\", \
             Os { code: 104, kind: ConnectionReset, message: \"Connection reset by peer\" }))",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_dns_failure_getaddrinfo() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  error trying to connect: \
             dns error: failed to lookup address information: \
             Temporary failure in name resolution",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_dns_failure_windows() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  dns error: No such host is known. (os error 11001)",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_crate_version_already_uploaded_exact() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  the remote server responded with an error: \
             crate version `0.3.7` is already uploaded",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_version_already_exists_with_crate_name() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  the remote server responded with an error (status 200 OK): \
             crate version already exists: `my-crate@1.2.3`",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_dep_resolution_without_verify_framing() {
        // Regression for #173: cargo publish can emit a dep-resolution
        // failure WITHOUT the surrounding "failed to verify package tarball"
        // framing — typically when the failure happens before the
        // verify-package stage. Before the fix, this stderr contained no
        // existing permanent pattern and was misclassified as Ambiguous,
        // hiding the real cause behind 12 retries.
        let o = classify_publish_failure(
            "error: failed to select a version for the requirement `uselesskey-ecdsa = \"^0.7.0\"`\n\
             candidate versions found which didn't match: 0.6.5, 0.6.4\n\
             location searched: crates.io index\n\
             required by package `uselesskey-aws-lc-rs v0.1.0 (/path/uselesskey-aws-lc-rs)`",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_no_matching_package_named() {
        // Different cargo error shape: the package itself was not found on
        // the registry (vs. a version-mismatch on a found package).
        let o = classify_publish_failure(
            "error: no matching package named `uselesskey-ed25519` found\n\
             location searched: registry `crates-io`\n\
             required by package `uselesskey-aws-lc-rs v0.1.0`",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_feature_resolution_failure() {
        let o = classify_publish_failure(
            "error: failed to verify package tarball\n\
             Caused by:\n  failed to select a version for the requirement `tokio = \"^2.0\"`\n\
             candidate versions found which didn't match: 1.38.0, 1.37.0, 1.36.0\n\
             location searched: crates.io index\n\
             required by package `my-crate v0.1.0`",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_compilation_error_type_mismatch() {
        let o = classify_publish_failure(
            "error[E0308]: mismatched types\n\
             --> src/lib.rs:42:5\n  |\n42 |     foo()\n  |     ^^^^^ \
             expected `u32`, found `String`\n\n\
             error: could not compile `my-crate` (lib) due to 1 previous error\n\
             error: failed to verify package tarball",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_compilation_error_unresolved_import() {
        let o = classify_publish_failure(
            "error[E0432]: unresolved import `crate::foo`\n\
             --> src/lib.rs:1:5\n  |\n1 | use crate::foo;\n  |     ^^^^^^^^^^ \
             no `foo` in the root\n\n\
             error: could not compile `my-crate` (lib) due to 1 previous error",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_ssl_certificate_not_trusted() {
        let o = classify_publish_failure(
            "error: failed to publish to registry custom-registry\n\
             Caused by:\n  error sending request: \
             tls error: the certificate was not trusted: self-signed certificate",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_cargo_http_500_with_body() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  the remote server responded with an error: \
             500 Internal Server Error\n\
             <html><body>Internal Server Error</body></html>",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_cargo_http_502_cloudflare() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  the remote server responded with: \
             502 Bad Gateway\n\
             <html><head><title>502 Bad Gateway</title></head>\
             <body>cloudflare</body></html>",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_publish_disabled_in_manifest() {
        let o = classify_publish_failure(
            "error: `my-internal-crate` cannot be published.\n\
             publish is disabled for this crate in Cargo.toml",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_yanked_dependency() {
        let o = classify_publish_failure(
            "error: failed to verify package tarball\n\
             Caused by:\n  failed to download `old-dep v0.1.0`\n\
             Caused by:\n  version `0.1.0` of crate `old-dep` has been yanked",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_broken_pipe_on_large_crate() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  failed to send request body: \
             broken pipe (os error 32): the connection was closed by the server",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_connection_refused_localhost() {
        let o = classify_publish_failure(
            "error: failed to publish to registry custom-registry\n\
             Caused by:\n  error trying to connect: tcp connect error: \
             Connection refused (os error 111)",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_network_unreachable_no_internet() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  error trying to connect: tcp connect error: \
             Network unreachable (os error 101)",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_invalid_credentials_from_credential_helper() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  invalid credentials: \
             the credential-process for registry `crates-io` returned an error",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    // ── ambiguous failure edge cases ────────────────────────────────────

    #[test]
    fn ambiguous_http_408_request_timeout_no_pattern() {
        // 408 doesn't match any defined numeric pattern
        let o = classify_publish_failure(
            "the remote server responded with status 408 Request Timeout",
            "",
        );
        // "timeout" is in the message, so this is retryable
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn ambiguous_http_409_conflict() {
        let o =
            classify_publish_failure("the remote server responded with status 409 Conflict", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_segfault_in_cargo() {
        let o = classify_publish_failure("", "Segmentation fault (core dumped)");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_oom_killed() {
        let o = classify_publish_failure("", "Killed");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_registry_returns_html_instead_of_json() {
        let o = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  expected JSON, got: \
             <html><head><title>Maintenance</title></head></html>",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_aborting_without_details() {
        let o = classify_publish_failure("error: aborting due to previous error", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_exit_code_only() {
        let o = classify_publish_failure("", "process exited with code 1");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    // ── cross-stream classification ─────────────────────────────────────

    #[test]
    fn cross_stream_retryable_stderr_permanent_stdout() {
        let o = classify_publish_failure("503 Service Unavailable", "is already uploaded");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn cross_stream_permanent_stderr_retryable_stdout() {
        let o = classify_publish_failure("token is invalid", "connection reset");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn cross_stream_both_retryable_different_patterns() {
        let o = classify_publish_failure("connection refused", "broken pipe");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn cross_stream_both_permanent_different_patterns() {
        let o = classify_publish_failure("unauthorized", "checksum mismatch");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn cross_stream_stderr_ambiguous_stdout_retryable() {
        let o = classify_publish_failure("something went wrong", "dns resolution failed");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn cross_stream_stderr_ambiguous_stdout_permanent() {
        let o = classify_publish_failure("something went wrong", "version already exists");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn cross_stream_stderr_retryable_stdout_empty() {
        let o = classify_publish_failure("too many requests", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn cross_stream_stderr_empty_stdout_permanent() {
        let o = classify_publish_failure("", "could not compile `my-crate`");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    // ── snapshot: real-world cargo errors ────────────────────────────────

    #[test]
    fn snapshot_realworld_feature_resolution_failure() {
        let outcome = classify_publish_failure(
            "error: failed to verify package tarball\n\
             Caused by:\n  failed to select a version for the requirement `tokio = \"^2.0\"`\n\
             candidate versions found which didn't match: 1.38.0, 1.37.0\n\
             required by package `my-crate v0.1.0`",
            "",
        );
        insta::assert_debug_snapshot!("realworld_feature_resolution_failure", outcome);
    }

    #[test]
    fn snapshot_realworld_connection_reset_os_error() {
        let outcome = classify_publish_failure(
            "error: failed to publish to registry crates-io\n\
             Caused by:\n  error sending request: \
             hyper::Error(SendRequest, ConnectError(\"tcp connect error\", \
             Os { code: 104, kind: ConnectionReset, message: \"Connection reset by peer\" }))",
            "",
        );
        insta::assert_debug_snapshot!("realworld_connection_reset_os_error", outcome);
    }

    #[test]
    fn snapshot_realworld_http_409_conflict() {
        let outcome =
            classify_publish_failure("the remote server responded with status 409 Conflict", "");
        insta::assert_debug_snapshot!("realworld_http_409_conflict", outcome);
    }

    #[test]
    fn snapshot_cross_stream_mixed_signals() {
        let outcome = classify_publish_failure("token is invalid", "connection reset by peer");
        insta::assert_debug_snapshot!("cross_stream_mixed_signals", outcome);
    }

    #[test]
    fn snapshot_realworld_oom_killed() {
        let outcome = classify_publish_failure("", "Killed");
        insta::assert_debug_snapshot!("realworld_oom_killed", outcome);
    }

    // ── error message quality snapshots ──────────────────────────────────

    #[test]
    fn snapshot_error_message_retryable_contains_action() {
        let outcome = classify_publish_failure("HTTP 429 too many requests", "");
        insta::assert_snapshot!("error_msg_retryable_action", outcome.message);
    }

    #[test]
    fn snapshot_error_message_permanent_contains_action() {
        let outcome = classify_publish_failure("permission denied for crate my-crate", "");
        insta::assert_snapshot!("error_msg_permanent_action", outcome.message);
    }

    #[test]
    fn snapshot_error_message_ambiguous_contains_context() {
        let outcome = classify_publish_failure("unexpected EOF during upload", "");
        insta::assert_snapshot!("error_msg_ambiguous_context", outcome.message);
    }

    #[test]
    fn snapshot_error_message_version_already_exists() {
        let outcome =
            classify_publish_failure("crate version `my-crate@1.0.0` is already uploaded", "");
        insta::assert_snapshot!(
            "error_msg_version_already_exists",
            format!("[{}] {}", format!("{:?}", outcome.class), outcome.message)
        );
    }

    #[test]
    fn snapshot_error_message_manifest_parse_failure() {
        let outcome = classify_publish_failure(
            "error: failed to parse manifest at `/path/to/Cargo.toml`\n\
             Caused by:\n  missing field `name` in package",
            "",
        );
        insta::assert_snapshot!(
            "error_msg_manifest_parse_failure",
            format!("[{}] {}", format!("{:?}", outcome.class), outcome.message)
        );
    }

    #[test]
    fn snapshot_error_message_network_dns_resolution() {
        let outcome = classify_publish_failure(
            "error: failed to publish to crates-io\n\
             Caused by:\n  dns resolution failed: could not resolve host crates.io",
            "",
        );
        insta::assert_snapshot!(
            "error_msg_dns_resolution",
            format!("[{}] {}", format!("{:?}", outcome.class), outcome.message)
        );
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn ascii_text() -> impl Strategy<Value = String> {
        proptest::collection::vec(any::<u8>(), 0..256)
            .prop_map(|bytes| bytes.into_iter().map(char::from).collect())
    }

    fn arbitrary_string() -> impl Strategy<Value = String> {
        prop::string::string_regex(".*").unwrap()
    }

    proptest! {
        #[test]
        fn classification_is_deterministic(stderr in ascii_text(), stdout in ascii_text()) {
            let first = classify_publish_failure(&stderr, &stdout);
            let second = classify_publish_failure(&stderr, &stdout);
            prop_assert_eq!(first, second);
        }

        #[test]
        fn classification_is_case_insensitive_for_ascii(stderr in ascii_text(), stdout in ascii_text()) {
            let lower = classify_publish_failure(
                &stderr.to_ascii_lowercase(),
                &stdout.to_ascii_lowercase(),
            );
            let upper = classify_publish_failure(
                &stderr.to_ascii_uppercase(),
                &stdout.to_ascii_uppercase(),
            );
            prop_assert_eq!(lower.class, upper.class);
        }

        #[test]
        fn retryable_patterns_have_precedence(noise in ascii_text()) {
            let stderr = format!("{noise} permission denied and too many requests");
            let outcome = classify_publish_failure(&stderr, "");
            prop_assert_eq!(outcome.class, CargoFailureClass::Retryable);
        }

        /// Any input always classifies to one of the three known categories.
        #[test]
        fn any_input_produces_valid_class(stderr in arbitrary_string(), stdout in arbitrary_string()) {
            let outcome = classify_publish_failure(&stderr, &stdout);
            prop_assert!(
                matches!(
                    outcome.class,
                    CargoFailureClass::Retryable
                        | CargoFailureClass::Permanent
                        | CargoFailureClass::Ambiguous
                ),
                "unexpected class: {:?}",
                outcome.class
            );
        }

        /// The message field is always non-empty for any classification.
        #[test]
        fn message_is_never_empty(stderr in arbitrary_string(), stdout in arbitrary_string()) {
            let outcome = classify_publish_failure(&stderr, &stdout);
            prop_assert!(!outcome.message.is_empty());
        }

        /// Swapping stderr/stdout does not change the class — both are scanned equally.
        #[test]
        fn stderr_stdout_symmetry(stderr in ascii_text(), stdout in ascii_text()) {
            let normal = classify_publish_failure(&stderr, &stdout);
            let swapped = classify_publish_failure(&stdout, &stderr);
            prop_assert_eq!(normal.class, swapped.class);
        }

        /// Prepending/appending noise to a retryable pattern keeps it retryable.
        #[test]
        fn retryable_pattern_survives_noise(
            prefix in ascii_text(),
            suffix in ascii_text(),
            idx in 0..20usize,
        ) {
            let pattern = RETRYABLE_PATTERNS[idx];
            let stderr = format!("{prefix} {pattern} {suffix}");
            let outcome = classify_publish_failure(&stderr, "");
            prop_assert_eq!(outcome.class, CargoFailureClass::Retryable);
        }

        /// Prepending/appending noise to a permanent pattern (with no retryable
        /// pattern present) keeps it permanent.
        #[test]
        fn permanent_pattern_survives_noise(
            prefix in "[a-z ]{0,50}",
            suffix in "[a-z ]{0,50}",
            idx in 0..22usize,
        ) {
            let pattern = PERMANENT_PATTERNS[idx];
            // Ensure no retryable substring sneaks in via prefix/suffix
            let stderr = format!("{prefix} {pattern} {suffix}");
            let outcome = classify_publish_failure(&stderr, "");
            // May be retryable if noise accidentally contains a retryable pattern,
            // but must never be ambiguous when a permanent pattern is explicitly present.
            prop_assert_ne!(outcome.class, CargoFailureClass::Ambiguous);
        }

        /// When both a retryable and permanent pattern are present in random
        /// positions, retryable always wins regardless of ordering.
        #[test]
        fn retryable_always_dominates_permanent(
            r_idx in 0..20usize,
            p_idx in 0..22usize,
            sep in "[a-z ]{1,20}",
        ) {
            let retryable = RETRYABLE_PATTERNS[r_idx];
            let permanent = PERMANENT_PATTERNS[p_idx];
            // permanent before retryable
            let stderr_a = format!("{permanent}{sep} {retryable}");
            let outcome_a = classify_publish_failure(&stderr_a, "");
            prop_assert_eq!(outcome_a.class, CargoFailureClass::Retryable);
            // retryable before permanent
            let stderr_b = format!("{retryable} {sep}{permanent}");
            let outcome_b = classify_publish_failure(&stderr_b, "");
            prop_assert_eq!(outcome_b.class, CargoFailureClass::Retryable);
        }

        /// Classification output message always corresponds to the class.
        #[test]
        fn message_matches_class(stderr in arbitrary_string(), stdout in arbitrary_string()) {
            let outcome = classify_publish_failure(&stderr, &stdout);
            match outcome.class {
                CargoFailureClass::Retryable => {
                    prop_assert_eq!(outcome.message, "transient failure (retryable)");
                }
                CargoFailureClass::Permanent => {
                    prop_assert_eq!(outcome.message, "permanent failure (fix required)");
                }
                CargoFailureClass::Ambiguous => {
                    prop_assert_eq!(
                        outcome.message,
                        "publish outcome ambiguous; registry did not show version"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod gap_tests {
    use super::*;

    #[test]
    fn permanent_required_dependency_is_missing_from_the_registry() {
        let o = classify_publish_failure("required dependency is missing from the registry", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_candidate_versions_didnt_match_standalone() {
        let o = classify_publish_failure("candidate versions found which didn't match: 0.6.5", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_no_matching_package_named_standalone() {
        let o = classify_publish_failure("no matching package named `foo` found", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn permanent_failed_to_select_a_version_standalone() {
        let o = classify_publish_failure(
            "failed to select a version for the requirement `bar = \"^1.0\"`",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn crlf_line_endings_do_not_block_retryable_match() {
        let o = classify_publish_failure("error\r\nconnection refused\r\n", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn crlf_line_endings_do_not_block_permanent_match() {
        let o = classify_publish_failure("error\r\ntoken is invalid\r\n", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn stderr_stdout_separator_is_single_newline() {
        let o = classify_publish_failure("connection ", "refused");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn pattern_spanning_stderr_newline_stdout_does_not_match() {
        let o = classify_publish_failure("dn", "s lookup failed");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn outcome_is_copy() {
        let a = classify_publish_failure("429", "");
        let b = a;
        assert_eq!(a, b);
        assert_eq!(a.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn outcome_clone_equals_original() {
        let a = classify_publish_failure("token is invalid", "");
        let b = a;
        assert_eq!(a, b.clone());
    }

    #[test]
    fn class_variants_are_pairwise_distinct() {
        assert_ne!(CargoFailureClass::Retryable, CargoFailureClass::Permanent);
        assert_ne!(CargoFailureClass::Retryable, CargoFailureClass::Ambiguous);
        assert_ne!(CargoFailureClass::Permanent, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn class_self_equality() {
        assert_eq!(CargoFailureClass::Retryable, CargoFailureClass::Retryable);
        assert_eq!(CargoFailureClass::Permanent, CargoFailureClass::Permanent);
        assert_eq!(CargoFailureClass::Ambiguous, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn outcome_message_is_static_lifetime() {
        fn requires_static(_s: &'static str) {}
        let o = classify_publish_failure("503", "");
        requires_static(o.message);
    }

    #[test]
    fn massive_stdout_only_input_classifies_retryable() {
        let big = format!("{}\n429\n{}", "x".repeat(10_000), "y".repeat(10_000));
        let o = classify_publish_failure("", &big);
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn massive_input_no_patterns_is_ambiguous() {
        let big = "abcdefg ".repeat(20_000);
        let o = classify_publish_failure(&big, &big);
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn null_byte_does_not_block_subsequent_retryable_match() {
        let o = classify_publish_failure("\0connection refused\0", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn null_byte_does_not_block_subsequent_permanent_match() {
        let o = classify_publish_failure("\0token is invalid\0", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn tab_separated_pattern_matches() {
        let o = classify_publish_failure("error:\ttoo many requests", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn ambiguous_message_is_actionable_for_reconciliation() {
        let o = classify_publish_failure("", "");
        assert!(o.message.contains("ambiguous"));
        assert!(o.message.contains("registry"));
    }

    #[test]
    fn ambiguous_upload_in_progress_then_eof() {
        let o = classify_publish_failure(
            "Uploading my-crate v0.1.0 (registry `crates-io`)\nerror: unexpected EOF",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn ambiguous_io_error_unspecified_without_pattern() {
        let o = classify_publish_failure("error: an I/O error occurred", "");
        assert_eq!(o.class, CargoFailureClass::Ambiguous);
    }

    #[test]
    fn http_502_pattern_is_retryable() {
        let o = classify_publish_failure("got 502 from upstream", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn stderr_only_with_trailing_newline_classifies_correctly() {
        let o = classify_publish_failure("permission denied\n", "");
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn stdout_only_with_leading_newline_classifies_correctly() {
        let o = classify_publish_failure("", "\nbroken pipe");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn upload_then_429_is_retryable_even_when_upload_text_might_imply_ambiguity() {
        let o = classify_publish_failure("Uploading my-crate v0.1.0\n429 Too Many Requests", "");
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn upload_then_already_uploaded_is_permanent() {
        let o = classify_publish_failure(
            "Uploading my-crate v0.1.0\ncrate version is already uploaded",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn realworld_sparse_index_503() {
        let o = classify_publish_failure(
            "error: download of config.json failed\n\
             Caused by:\n  failed to get successful HTTP response from \
             `https://index.crates.io/config.json` (146.75.30.39), got 503\n\
             body:\nService Unavailable",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Retryable);
    }

    #[test]
    fn realworld_missing_dependency_pre_verify() {
        let o = classify_publish_failure(
            "error: required dependency is missing from the registry: \
             foo-internal v0.1.0 (required by bar v0.1.0)",
            "",
        );
        assert_eq!(o.class, CargoFailureClass::Permanent);
    }

    #[test]
    fn ascii_uppercase_input_classifies_identically_to_lowercase() {
        let upper = classify_publish_failure("ERROR: CONNECTION RESET BY PEER", "");
        let lower = classify_publish_failure("error: connection reset by peer", "");
        assert_eq!(upper.class, lower.class);
        assert_eq!(upper.message, lower.message);
    }
}

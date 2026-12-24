#![no_main]

use libfuzzer_sys::fuzz_target;
use shipper_output_sanitizer::{redact_sensitive, tail_lines};

fuzz_target!(|data: &[u8]| {
    let input = match std::str::from_utf8(data) {
        Ok(v) => v,
        Err(_) => return,
    };

    // Redact must never panic and must be idempotent
    let once = redact_sensitive(input);
    let twice = redact_sensitive(&once);
    assert_eq!(once, twice, "redact_sensitive must be idempotent");

    // Redact a known assignment inside the selected tail. An arbitrary
    // mention of the variable name need not have a value to redact.
    let tagged = format!("{input}\nCARGO_REGISTRY_TOKEN=synthetic-fuzz-marker");
    assert_eq!(tail_lines(&tagged, 1), "CARGO_REGISTRY_TOKEN=[REDACTED]");

    // Compare against a forward scan, including CR-only diagnostics and
    // the trailing newline when no lines were omitted.
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<_> = normalized.lines().collect();
    for n in [0, 1, 2, 5, 10, 100, usize::MAX, data.len() % 16] {
        let expected = if lines.len() <= n {
            once.clone()
        } else {
            redact_sensitive(&lines[lines.len() - n..].join("\n"))
        };
        assert_eq!(tail_lines(input, n), expected);
    }
});

//! The commit is a debugging hint about the CLI source, never release authority.

use std::io::{self, Write};

pub(super) fn print_version(verbose: bool) -> io::Result<()> {
    let mut output = io::stdout().lock();
    writeln!(output, "shipper {}", env!("CARGO_PKG_VERSION"))?;
    if verbose {
        #[cfg(shipper_packaged)]
        let commit = archive_commit(include_bytes!("../.cargo_vcs_info.json"));
        #[cfg(not(shipper_packaged))]
        let commit = env!("SHIPPER_GIT_SHA");

        writeln!(
            output,
            "commit: {commit}\nbuild:  {}\nrustc:  {}",
            env!("SHIPPER_BUILD_PROFILE"),
            env!("SHIPPER_RUSTC_VERSION"),
        )?;
    }
    output.flush()
}

// Parse only on --verbose in a packaged binary. This keeps the build script
// std-only and avoids opening a file from the caller's working directory.
#[cfg(any(shipper_packaged, test))]
fn archive_commit(bytes: &[u8]) -> &str {
    #[derive(serde::Deserialize)]
    struct VcsInfo<'a> {
        #[serde(borrow)]
        git: Git<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Git<'a> {
        sha1: &'a str,
        #[serde(default)]
        dirty: bool,
    }

    // A derived struct also accepts positional arrays. Require an object
    // with a Git object, then decode the original bytes so duplicate fields
    // are rejected instead of being collapsed by Value.
    let Ok(shape) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return "unknown";
    };
    if !shape.get("git").is_some_and(serde_json::Value::is_object) {
        return "unknown";
    }
    let Ok(info) = serde_json::from_slice::<VcsInfo>(bytes) else {
        return "unknown";
    };
    let sha = info.git.sha1;
    if info.git.dirty || sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return "unknown";
    }
    sha.get(..7).unwrap_or("unknown")
}

#[cfg(test)]
mod tests {
    use super::archive_commit;

    #[test]
    fn clean_archive_reports_its_own_short_commit() {
        let info = br#"{"git":{"sha1":"0123456789abcdef0123456789abcdef01234567"},"path_in_vcs":"crates/shipper-cli"}"#;
        assert_eq!(archive_commit(info), "0123456");
    }

    #[test]
    fn archive_commit_requires_objects_and_unique_fields() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        for info in [
            format!(r#"[{{"sha1":"{sha}"}}]"#),
            format!(r#"{{"git":["{sha}",false]}}"#),
            format!(r#"{{"git":{{"sha1":"{sha}"}},"git":{{"sha1":"{sha}"}}}}"#),
            format!(r#"{{"git":{{"sha1":"{sha}","sha1":"{sha}"}}}}"#),
            format!(r#"{{"git":{{"sha1":"{sha}","dirty":false,"dirty":false}}}}"#),
        ] {
            assert_eq!(archive_commit(info.as_bytes()), "unknown", "{info}");
        }
    }

    #[test]
    fn incomplete_or_dirty_archive_does_not_claim_a_commit() {
        for info in [
            "invalid",
            "{}",
            r#"{"git":{"sha1":"0123456"}}"#,
            r#"{"git":{"sha1":"012345λ89abcdef0123456789abcdef01234567"}}"#,
            r#"{"git":{"sha1":"0123456789abcdef0123456789abcdef0123456Z"}}"#,
            r#"{"git":{"sha1":"0123456789abcdef0123456789abcdef01234567","dirty":true}}"#,
        ] {
            assert_eq!(archive_commit(info.as_bytes()), "unknown");
        }
    }
}

//! Read the actual repository file at test time. Cargo archives contain only
//! the package, so callers that require a checkout are marked accordingly.

pub(crate) fn fixture(relative: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read checkout fixture {}: {err}", path.display()))
        .replace("\r\n", "\n")
}

//! The fixture puts a fake cargo first on PATH. Forwarding to a bare cargo
//! would start the proxy again when the test runs outside the Cargo driver.

pub fn upstream() -> String {
    let cargo = env!("CARGO");
    assert!(
        std::path::Path::new(cargo).is_absolute(),
        "fixture requires an absolute build-time Cargo path"
    );
    cargo.to_owned()
}

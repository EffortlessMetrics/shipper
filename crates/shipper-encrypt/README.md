# shipper-encrypt

Read and write Shipper's encrypted data format with an application-supplied
passphrase. The library uses AES-256-GCM and PBKDF2-HMAC-SHA256.

## Round-trip an in-memory sample

```rust
use shipper_encrypt::{decrypt, encrypt};

let sample = b"example payload";
let passphrase = "test fixture only";
let encoded = encrypt(sample, passphrase).expect("encrypt sample");
let text = String::from_utf8(encoded).expect("base64 text");
assert_eq!(decrypt(&text, passphrase).expect("decrypt sample"), sample);
```

Supply production passphrases through a protected input. Keep the original
bytes until decryption succeeds. `is_encrypted` is a format heuristic and
cannot establish that the content is authentic.

## Shipper CLI limits

The library can write encrypted data independently. Shipper's execution
commands block encrypted evidence writes. For inspection of existing
encrypted state or receipts, follow the
[0.5 migration guide](https://github.com/EffortlessMetrics/shipper/blob/main/docs/release/0.5.0-migration.md).

## Development

From a Shipper checkout with Rust 1.95 or newer, run
`cargo test --locked -p shipper-encrypt` to check the crate and its
documentation examples.

Licensed under MIT OR Apache-2.0.

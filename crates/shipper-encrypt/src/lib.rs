#![cfg_attr(doctest, doc = include_str!("../README.md"))]

//! State file encryption using AES-256-GCM with PBKDF2 key derivation.
//!
//! This crate provides transparent encryption and decryption of sensitive data using
//! AES-256-GCM with PBKDF2 key derivation from user passphrases.
//!
//! ## Usage
//!
//! ```
//! use shipper_encrypt::{encrypt, decrypt};
//!
//! let plaintext = b"Secret data";
//! let passphrase = "my-secret-passphrase";
//!
//! let encrypted = encrypt(plaintext, passphrase).expect("encryption failed");
//! let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
//! let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption failed");
//!
//! assert_eq!(plaintext.to_vec(), decrypted);
//! ```
//!
//! ## Security
//!
//! - Uses AES-256-GCM for authenticated encryption
//! - PBKDF2 with 600,000 iterations for key derivation (OWASP guidance for
//!   PBKDF2-HMAC-SHA256)
//! - Random salt and nonce for each encryption operation
//! - Encrypted data format (v2): `base64(header || salt || nonce || ciphertext || auth_tag)`
//!
//! ## On-disk format
//!
//! Two payload layouts are readable; only the current one is ever written.
//!
//! **v2 (current, written by [`encrypt`])**
//!
//! ```text
//! magic       7 bytes   b"SHPRENC"
//! version     1 byte    2
//! kdf_id      1 byte    1 = PBKDF2-HMAC-SHA256
//! iterations  4 bytes   u32, big-endian
//! salt       16 bytes
//! nonce      12 bytes
//! ciphertext N bytes    plaintext length
//! auth_tag   16 bytes
//! ```
//!
//! The 13-byte header is passed to AES-GCM as additional authenticated data,
//! so the recorded iteration count cannot be downgraded without invalidating
//! the auth tag.
//!
//! **v1 (legacy, read-only)**
//!
//! ```text
//! salt       16 bytes
//! nonce      12 bytes
//! ciphertext N bytes
//! auth_tag   16 bytes
//! ```
//!
//! v1 has no header and always used 100,000 PBKDF2 iterations. [`decrypt`]
//! detects v1 payloads by the absence of the v2 magic prefix and derives with
//! the legacy iteration count, so state written by older shipper versions
//! keeps decrypting.

use std::fmt;
use std::path::Path;

use aes_gcm::{
    Aes256Gcm,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use pbkdf2::pbkdf2_hmac_array;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

/// Size of the salt for key derivation (16 bytes)
const SALT_SIZE: usize = 16;
/// Size of the nonce for AES-GCM (12 bytes)
const NONCE_SIZE: usize = 12;
/// Size of the AES-GCM authentication tag (16 bytes)
const TAG_SIZE: usize = 16;
/// Number of PBKDF2 iterations used for all new payloads (OWASP guidance for
/// PBKDF2-HMAC-SHA256).
const PBKDF2_ITERATIONS: u32 = 600_000;
/// Iteration count used by the unversioned v1 payload format. Read-only: it is
/// applied when decrypting legacy payloads and is never used for new writes.
const PBKDF2_ITERATIONS_V1: u32 = 100_000;
/// Size of the derived key (256 bits for AES-256)
const KEY_SIZE: usize = 32;

/// Magic prefix marking a versioned (v2 or later) payload.
const FORMAT_MAGIC: [u8; 7] = *b"SHPRENC";
/// Current on-disk payload format version.
const FORMAT_VERSION: u8 = 2;
/// KDF identifier for PBKDF2-HMAC-SHA256.
const KDF_PBKDF2_HMAC_SHA256: u8 = 1;
/// Size of the v2 header: magic(7) || version(1) || kdf_id(1) || iterations(4).
const HEADER_SIZE: usize = FORMAT_MAGIC.len() + 1 + 1 + 4;
/// Offset of the salt inside a v2 payload.
const V2_SALT_OFFSET: usize = HEADER_SIZE;
/// Offset of the nonce inside a v2 payload.
const V2_NONCE_OFFSET: usize = V2_SALT_OFFSET + SALT_SIZE;
/// Offset of the ciphertext (and trailing tag) inside a v2 payload.
const V2_BODY_OFFSET: usize = V2_NONCE_OFFSET + NONCE_SIZE;
/// Upper bound on an iteration count read from a payload header. Bounds the
/// work a malformed or hostile file can force us to perform.
const MAX_ACCEPTED_ITERATIONS: u32 = 10_000_000;

/// Encryption configuration
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EncryptionConfig {
    /// Whether encryption is enabled
    #[serde(default)]
    pub enabled: bool,
    /// Passphrase for encryption/decryption (if enabled)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
    /// Environment variable name to read passphrase from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
}

impl EncryptionConfig {
    /// Create a new encryption config with the given passphrase
    pub fn new(passphrase: String) -> Self {
        Self {
            enabled: true,
            passphrase: Some(passphrase),
            env_var: None,
        }
    }

    /// Create a new encryption config that reads passphrase from environment variable
    pub fn from_env(env_var: String) -> Self {
        Self {
            enabled: true,
            passphrase: None,
            env_var: Some(env_var),
        }
    }

    /// Get the passphrase, either directly or from environment
    pub fn get_passphrase(&self) -> Result<Option<String>> {
        if let Some(passphrase) = &self.passphrase {
            return Ok(Some(passphrase.clone()));
        }

        if let Some(ref env_var) = self.env_var {
            return Ok(std::env::var(env_var).ok());
        }

        Ok(None)
    }
}

impl Drop for EncryptionConfig {
    /// Wipe any in-memory passphrase when the config is dropped, so it does
    /// not linger in freed heap memory.
    fn drop(&mut self) {
        if let Some(passphrase) = self.passphrase.as_mut() {
            passphrase.zeroize();
        }
    }
}

impl fmt::Display for EncryptionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.enabled {
            return write!(f, "encryption: disabled");
        }
        match (&self.passphrase, &self.env_var) {
            (Some(p), _) => write!(
                f,
                "encryption: enabled (passphrase: {})",
                mask_passphrase(p)
            ),
            (None, Some(var)) => write!(f, "encryption: enabled (env: {var})"),
            (None, None) => write!(f, "encryption: enabled (no passphrase configured)"),
        }
    }
}

/// Mask a passphrase for safe display, showing only the first and last
/// characters with asterisks in between. Passphrases with fewer than 3
/// characters are fully masked.
pub fn mask_passphrase(passphrase: &str) -> String {
    let mut chars = passphrase.chars();
    let (Some(first), Some(last)) = (chars.next(), chars.next_back()) else {
        return "*".to_owned();
    };
    let middle = chars.count();
    if middle == 0 {
        return "**".to_owned();
    }
    format!("{first}{}{last}", "*".repeat(middle))
}

impl fmt::Display for StateEncryption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.config)
    }
}

/// Encrypt data using AES-256-GCM with PBKDF2 key derivation
///
/// # Arguments
/// * `data` - The plaintext data to encrypt
/// * `passphrase` - The passphrase to derive the encryption key from
///
/// # Returns
/// Base64 text containing the v2 header, salt, nonce and authenticated ciphertext.
///
/// # Example
///
/// ```
/// use shipper_encrypt::encrypt;
///
/// let data = b"Secret message";
/// let passphrase = "my-passphrase";
///
/// let encrypted = encrypt(data, passphrase).expect("encryption failed");
/// // encrypted is base64-encoded and can be safely stored as text
/// ```
pub fn encrypt(data: &[u8], passphrase: &str) -> Result<Vec<u8>> {
    encrypt_with_iterations(data, passphrase, PBKDF2_ITERATIONS)
}

/// Encrypt with an explicit PBKDF2 iteration count, emitting a v2 payload.
///
/// Deliberately private: the public [`encrypt`] entry point is the only way in
/// from outside this crate, so no caller can lower the production iteration
/// count. Tests inside the crate use it (via `test_kdf`) to keep the suite
/// fast without touching the default.
fn encrypt_with_iterations(data: &[u8], passphrase: &str, iterations: u32) -> Result<Vec<u8>> {
    // Generate random salt and nonce
    let mut salt = [0u8; SALT_SIZE];
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    getrandom::fill(&mut salt).context("failed to obtain encryption randomness")?;
    getrandom::fill(&mut nonce_bytes).context("failed to obtain encryption randomness")?;

    // Build the versioned header; it is authenticated as AAD below so the
    // recorded KDF parameters cannot be tampered with.
    let header = build_header(iterations);

    // Derive key from passphrase using PBKDF2
    let key = derive_key(passphrase, &salt, iterations);

    // Create cipher and encrypt
    let cipher =
        Aes256Gcm::new_from_slice(key.as_slice()).context("failed to create AES-256-GCM cipher")?;
    let nonce = &nonce_bytes.into();
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: data,
                aad: &header,
            },
        )
        .map_err(|e| anyhow::anyhow!("encryption failed: {:?}", e))?;

    // Format: header || salt || nonce || ciphertext
    let mut result = Vec::with_capacity(V2_BODY_OFFSET + ciphertext.len());
    result.extend_from_slice(&header);
    result.extend_from_slice(&salt);
    result.extend_from_slice(&nonce_bytes);
    result.extend_from_slice(&ciphertext);

    // Return base64-encoded result
    Ok(BASE64.encode(&result).into_bytes())
}

/// Build the 13-byte v2 header for the given iteration count.
fn build_header(iterations: u32) -> [u8; HEADER_SIZE] {
    let mut header = [0u8; HEADER_SIZE];
    let [magic @ .., version, kdf, a, b, c, d] = &mut header;
    *magic = FORMAT_MAGIC;
    *version = FORMAT_VERSION;
    *kdf = KDF_PBKDF2_HMAC_SHA256;
    [*a, *b, *c, *d] = iterations.to_be_bytes();
    header
}

/// Decrypt data using AES-256-GCM with PBKDF2 key derivation
///
/// # Arguments
/// * `encrypted_data` - Base64-encoded encrypted data (as string or bytes)
/// * `passphrase` - The passphrase to derive the decryption key from
///
/// # Returns
/// The decrypted plaintext data
///
/// # Example
///
/// ```
/// use shipper_encrypt::{encrypt, decrypt};
///
/// let data = b"Secret message";
/// let passphrase = "my-passphrase";
///
/// let encrypted = encrypt(data, passphrase).expect("encryption failed");
/// let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
/// let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption failed");
///
/// assert_eq!(data.to_vec(), decrypted);
/// ```
pub fn decrypt(encrypted_data: impl AsRef<str>, passphrase: &str) -> Result<Vec<u8>> {
    let encrypted_str = encrypted_data.as_ref();
    // Decode base64
    let data = BASE64
        .decode(encrypted_str)
        .context("invalid base64 encoding")?;

    // Versioned (v2) payloads are identified by the magic prefix. If the
    // header parses and the payload authenticates, we are done.
    if let Some(plaintext) = try_decrypt_v2(&data, passphrase) {
        return Ok(plaintext);
    }

    // Otherwise fall back to the unversioned v1 layout. This is also the path
    // taken by the astronomically unlikely v1 payload whose random salt begins
    // with the magic bytes: AES-GCM authentication makes the v2 attempt fail
    // rather than silently producing wrong plaintext, so the fallback is what
    // makes detection unambiguous rather than merely probable.
    decrypt_v1(&data, passphrase)
}

// Both layouts place the tag at the end of the ciphertext. Check every
// field before deriving a key and leave the original bytes in place.
struct EncryptedBody<'a> {
    salt: &'a [u8],
    nonce: &'a [u8],
    ciphertext: &'a [u8],
}

fn split_body(data: &[u8]) -> Option<EncryptedBody<'_>> {
    let (salt, rest) = data.split_at_checked(SALT_SIZE)?;
    let (nonce, ciphertext) = rest.split_at_checked(NONCE_SIZE)?;
    if ciphertext.len() < TAG_SIZE {
        return None;
    }
    Some(EncryptedBody {
        salt,
        nonce,
        ciphertext,
    })
}

/// Attempt to decrypt `data` as a versioned (v2) payload.
///
/// Returns `None` when the payload is not v2 or does not authenticate, so the
/// caller can fall back to the legacy layout. AES-GCM authentication means a
/// `Some` result is the genuine plaintext, never a misparse.
fn try_decrypt_v2(data: &[u8], passphrase: &str) -> Option<Vec<u8>> {
    let (header, rest) = data.split_first_chunk::<HEADER_SIZE>()?;
    let [
        magic @ ..,
        FORMAT_VERSION,
        KDF_PBKDF2_HMAC_SHA256,
        a,
        b,
        c,
        d,
    ] = *header
    else {
        return None;
    };
    if magic != FORMAT_MAGIC {
        return None;
    }
    let iterations = u32::from_be_bytes([a, b, c, d]);
    if iterations == 0 || iterations > MAX_ACCEPTED_ITERATIONS {
        return None;
    }

    let body = split_body(rest)?;
    let key = derive_key(passphrase, body.salt, iterations);
    let cipher = Aes256Gcm::new_from_slice(key.as_slice()).ok()?;
    let nonce = body.nonce.try_into().ok()?;
    cipher
        .decrypt(
            nonce,
            Payload {
                msg: body.ciphertext,
                aad: header,
            },
        )
        .ok()
}

/// Decrypt an unversioned (v1) payload: `salt || nonce || ciphertext || tag`,
/// keyed at the legacy 100,000-iteration PBKDF2 cost.
fn decrypt_v1(data: &[u8], passphrase: &str) -> Result<Vec<u8>> {
    let body = split_body(data).context("encrypted data too short")?;

    // Derive key from passphrase using PBKDF2
    let key = derive_key(passphrase, body.salt, PBKDF2_ITERATIONS_V1);

    // Create cipher and decrypt
    let cipher =
        Aes256Gcm::new_from_slice(key.as_slice()).context("failed to create AES-256-GCM cipher")?;
    let nonce = body.nonce.try_into().context("invalid encryption nonce")?;
    let plaintext = cipher.decrypt(nonce, body.ciphertext).map_err(|e| {
        anyhow::anyhow!(
            "decryption failed - wrong passphrase or corrupted data: {:?}",
            e
        )
    })?;

    Ok(plaintext)
}

/// Derive a 256-bit key from passphrase using PBKDF2-SHA256.
///
/// The returned key zeroizes itself when dropped.
fn derive_key(passphrase: &str, salt: &[u8], iterations: u32) -> Zeroizing<[u8; KEY_SIZE]> {
    Zeroizing::new(pbkdf2_hmac_array::<Sha256, KEY_SIZE>(
        passphrase.as_bytes(),
        salt,
        iterations,
    ))
}

/// Check if data appears to be encrypted (starts with base64-encoded salt)
/// This is a heuristic check - it may give false negatives for very short
/// or specially crafted plaintexts, but should work for normal JSON state files.
pub fn is_encrypted(content: &str) -> bool {
    // Try to decode as base64
    let Ok(data) = BASE64.decode(content) else {
        return false;
    };

    // Check minimum length for encrypted data
    if data.len() < SALT_SIZE + NONCE_SIZE + 16 {
        return false;
    }

    // Additional heuristic: encrypted data should have high entropy
    // and not be valid UTF-8 JSON (encrypted data is not valid JSON)
    // This is a simple check - we rely on the decryption to confirm

    true
}

/// Read and decrypt a file
///
/// # Arguments
/// * `path` - Path to the encrypted file
/// * `passphrase` - The passphrase to decrypt with
///
/// # Returns
/// The decrypted file contents as a string
pub fn read_decrypted(path: &Path, passphrase: &str) -> Result<String> {
    let encrypted = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read encrypted file: {}", path.display()))?;

    // Try to decrypt
    let decrypted = decrypt(&encrypted, passphrase)?;
    String::from_utf8(decrypted).context("decrypted data is not valid UTF-8")
}

/// Write and encrypt data to a file
///
/// # Arguments
/// * `path` - Path to the file
/// * `data` - The plaintext data to encrypt and write
/// * `passphrase` - The passphrase to encrypt with
pub fn write_encrypted(path: &Path, data: &[u8], passphrase: &str) -> Result<()> {
    let encrypted = encrypt(data, passphrase)?;

    // Write as base64 string
    let encrypted_str =
        String::from_utf8(encrypted).context("encrypted data is not valid UTF-8")?;

    std::fs::write(path, encrypted_str)
        .with_context(|| format!("failed to write encrypted file: {}", path.display()))?;

    Ok(())
}

/// Transparent encryption wrapper for file operations.
///
/// This provides a simple interface for encrypting/decrypting files
/// transparently without changing the rest of the codebase.
pub struct StateEncryption {
    config: EncryptionConfig,
    /// PBKDF2 iteration count used for writes. Private, and only ever set to
    /// anything but [`PBKDF2_ITERATIONS`] by the `#[cfg(test)]` constructor.
    iterations: u32,
}

impl StateEncryption {
    /// Create a new state encryption handler
    pub fn new(config: EncryptionConfig) -> Result<Self> {
        Ok(Self {
            config,
            iterations: PBKDF2_ITERATIONS,
        })
    }

    /// Test-only constructor that derives keys at the cheap test iteration
    /// count. Crate-private and `#[cfg(test)]`, so production callers cannot
    /// reach it.
    #[cfg(test)]
    pub(crate) fn new_for_test(config: EncryptionConfig) -> Result<Self> {
        Ok(Self {
            config,
            iterations: test_kdf::TEST_ITERATIONS,
        })
    }

    /// Get the passphrase, trying environment variable first if configured.
    ///
    /// The passphrase is returned in a [`Zeroizing`] wrapper so the copy this
    /// crate holds is wiped when it goes out of scope.
    fn get_passphrase(&self) -> Result<Option<Zeroizing<String>>> {
        if !self.config.enabled {
            return Ok(None);
        }

        // Try env var first if configured
        if let Some(ref env_var) = self.config.env_var
            && let Ok(passphrase) = std::env::var(env_var)
        {
            return Ok(Some(Zeroizing::new(passphrase)));
        }

        // Fall back to direct passphrase
        Ok(self.config.get_passphrase()?.map(Zeroizing::new))
    }

    /// Check if encryption is enabled and we have a passphrase
    pub fn is_enabled(&self) -> bool {
        self.config.enabled && self.get_passphrase().ok().flatten().is_some()
    }

    /// Encrypt data if encryption is enabled
    pub fn encrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        let passphrase = self.get_passphrase()?.context(
            "encryption is enabled but no passphrase available. Set SHIPPER_ENCRYPT_KEY environment variable or provide passphrase in config.",
        )?;

        encrypt_with_iterations(data, &passphrase, self.iterations)
    }

    /// Decrypt data if encryption is enabled
    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        // First, try to decrypt assuming it's encrypted
        if let Some(passphrase) = self.get_passphrase()? {
            // Try decryption first
            if let Ok(decrypted) = decrypt(String::from_utf8_lossy(data), &passphrase) {
                return Ok(decrypted);
            }
        }

        // If decryption didn't work or encryption not enabled, return original data
        // This allows for transparent fallback to unencrypted data
        Ok(data.to_vec())
    }

    /// Read and decrypt a file if encrypted
    pub fn read_file(&self, path: &Path) -> Result<String> {
        if !self.is_enabled() {
            // Read as plain text
            return std::fs::read_to_string(path)
                .with_context(|| format!("failed to read file: {}", path.display()));
        }

        let passphrase = self
            .get_passphrase()?
            .context("encryption is enabled but no passphrase available")?;

        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read file: {}", path.display()))?;

        // Try to decrypt - if it fails, assume it's not encrypted
        match decrypt(&content, &passphrase) {
            Ok(decrypted) => {
                String::from_utf8(decrypted).context("decrypted data is not valid UTF-8")
            }
            Err(_) => {
                // File might not be encrypted yet - try reading as plain
                Ok(content)
            }
        }
    }

    /// Write and encrypt a file if encryption is enabled
    pub fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
        if !self.is_enabled() {
            // Write as plain text
            return std::fs::write(path, data)
                .with_context(|| format!("failed to write file: {}", path.display()));
        }

        let passphrase = self
            .get_passphrase()?
            .context("encryption is enabled but no passphrase available")?;

        let encrypted = encrypt_with_iterations(data, &passphrase, self.iterations)?;
        let encrypted_str =
            String::from_utf8(encrypted).context("encrypted data is not valid UTF-8")?;

        std::fs::write(path, encrypted_str)
            .with_context(|| format!("failed to write encrypted file: {}", path.display()))
    }
}

/// Test-only key-derivation shims.
///
/// PBKDF2 at the production cost (600,000 iterations) is ~6x slower than the
/// legacy 100,000 and would push this crate's unit and property tests into the
/// hour range in a debug build. These wrappers let tests exercise the real
/// format at a low iteration count.
///
/// This module is `#[cfg(test)]` and both it and [`encrypt_with_iterations`]
/// are crate-private, so there is no way for production code — in this crate
/// or any other — to reach a weakened iteration count. Dedicated tests call
/// the public [`encrypt`] and assert the header records
/// [`PBKDF2_ITERATIONS`].
#[cfg(test)]
mod test_kdf {
    use super::{KEY_SIZE, Result, Zeroizing};

    /// Iteration count used by tests. Never reachable from production code.
    pub(crate) const TEST_ITERATIONS: u32 = 1_000;

    /// `encrypt` at [`TEST_ITERATIONS`]; produces a real v2 payload.
    pub(crate) fn encrypt(data: &[u8], passphrase: &str) -> Result<Vec<u8>> {
        super::encrypt_with_iterations(data, passphrase, TEST_ITERATIONS)
    }

    /// `derive_key` at [`TEST_ITERATIONS`].
    pub(crate) fn derive_key(passphrase: &str, salt: &[u8]) -> Zeroizing<[u8; KEY_SIZE]> {
        super::derive_key(passphrase, salt, TEST_ITERATIONS)
    }

    /// Build a legacy v1 payload (`salt || nonce || ciphertext || tag`, keyed
    /// at 100,000 PBKDF2 iterations, no header, no AAD) exactly as shipper
    /// wrote it before the format was versioned. Used to prove old state still
    /// decrypts, without checking in a binary fixture.
    pub(crate) fn encrypt_v1_legacy(data: &[u8], passphrase: &str) -> Vec<u8> {
        use super::{
            Aes256Gcm, BASE64, Engine, KeyInit, NONCE_SIZE, PBKDF2_ITERATIONS_V1, SALT_SIZE,
        };
        use aes_gcm::aead::Aead;

        let mut salt = [0u8; SALT_SIZE];
        let mut nonce_bytes = [0u8; NONCE_SIZE];
        getrandom::fill(&mut salt).unwrap();
        getrandom::fill(&mut nonce_bytes).unwrap();

        let key = super::derive_key(passphrase, &salt, PBKDF2_ITERATIONS_V1);
        let cipher = Aes256Gcm::new_from_slice(key.as_slice()).expect("cipher");
        let ciphertext = cipher
            .encrypt(&nonce_bytes.into(), data)
            .expect("v1 encrypt");

        let mut raw = Vec::with_capacity(SALT_SIZE + NONCE_SIZE + ciphertext.len());
        raw.extend_from_slice(&salt);
        raw.extend_from_slice(&nonce_bytes);
        raw.extend_from_slice(&ciphertext);
        BASE64.encode(&raw).into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Shadow the production `encrypt`/`derive_key` with the low-iteration test
    // wrappers so the suite stays fast. Tests that must pin the production
    // parameters call `super::encrypt` / `super::derive_key` explicitly.
    use super::test_kdf::{TEST_ITERATIONS, derive_key, encrypt, encrypt_v1_legacy};
    use serial_test::serial;
    use tempfile::tempdir;

    // ── Core encrypt/decrypt roundtrip ──────────────────────────────────

    #[test]
    fn aes256_gcm_implements_zeroize_on_drop() {
        // A successful round trip alone cannot detect a missing zeroize feature.
        fn require_zeroize_on_drop<T: zeroize::ZeroizeOnDrop>() {}
        require_zeroize_on_drop::<Aes256Gcm>();
    }

    #[test]
    fn reads_state_written_before_rustcrypto_upgrade() {
        // Written by the production encrypt() at c8e3ab1 with aes-gcm 0.10 and pbkdf2 0.12.
        let saved = "U0hQUkVOQwIBAAknwB6O19+zFSCgjQV5RnKHNcNlraPUnGxXNTFdKcRObZmTcaZzdGS3/Pkw5TBSwp3OC/OF+oA4x/o=";
        assert_eq!(decrypt(saved, "compatibility").unwrap(), b"saved state");
    }

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let plaintext = b"Hello, World! This is a test message.";
        let passphrase = "test-passphrase-123";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption should succeed");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    #[test]
    fn encrypt_produces_different_output_for_same_plaintext() {
        let plaintext = b"Hello, World!";
        let passphrase = "test-passphrase";

        let encrypted1 = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted2 = encrypt(plaintext, passphrase).expect("encryption should succeed");

        // Should be different due to random salt/nonce
        assert_ne!(encrypted1, encrypted2);

        // But both should decrypt to the same plaintext
        let decrypted1 = decrypt(
            String::from_utf8(encrypted1).expect("valid UTF-8"),
            passphrase,
        )
        .expect("decryption should succeed");
        let decrypted2 = decrypt(
            String::from_utf8(encrypted2).expect("valid UTF-8"),
            passphrase,
        )
        .expect("decryption should succeed");

        assert_eq!(decrypted1, decrypted2);
    }

    #[test]
    fn decrypt_wrong_passphrase_fails() {
        let plaintext = b"Secret data";
        let passphrase = "correct-passphrase";
        let wrong_passphrase = "wrong-passphrase";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        let result = decrypt(&encrypted_str, wrong_passphrase);
        assert!(result.is_err());
    }

    // ── Empty input ─────────────────────────────────────────────────────

    #[test]
    fn encrypt_decrypt_empty_input() {
        let plaintext = b"";
        let passphrase = "test-passphrase";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption should succeed");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    #[test]
    fn encrypt_empty_with_empty_passphrase() {
        let plaintext = b"";
        let passphrase = "";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption should succeed");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    // ── Large input ─────────────────────────────────────────────────────

    #[test]
    fn encrypt_decrypt_large_input() {
        // 1 MiB of data
        let plaintext: Vec<u8> = (0..1_048_576).map(|i| (i % 256) as u8).collect();
        let passphrase = "large-data-passphrase";

        let encrypted = encrypt(&plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption should succeed");

        assert_eq!(plaintext, decrypted);
    }

    #[test]
    fn encrypt_decrypt_single_byte() {
        let plaintext = b"\x42";
        let passphrase = "single-byte";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption should succeed");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    // ── Decrypt error cases ─────────────────────────────────────────────

    #[test]
    fn decrypt_invalid_base64_fails() {
        let result = decrypt("not-valid-base64!!!", "passphrase");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("base64"),
            "error should mention base64, got: {err}"
        );
    }

    #[test]
    fn decrypt_too_short_data_fails() {
        // Encode data that is too short (less than salt + nonce + 16-byte tag)
        let short_data = vec![0u8; SALT_SIZE + NONCE_SIZE + 15];
        let encoded = BASE64.encode(&short_data);

        let result = decrypt(&encoded, "passphrase");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("too short"),
            "error should mention 'too short', got: {err}"
        );
    }

    #[test]
    fn decrypt_corrupted_ciphertext_fails() {
        let plaintext = b"Some data to encrypt";
        let passphrase = "test-pass";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        // Decode, corrupt a byte in the ciphertext region, re-encode
        let mut raw = BASE64.decode(&encrypted_str).expect("valid base64");
        let idx = V2_BODY_OFFSET + 1;
        raw[idx] ^= 0xFF;
        let corrupted = BASE64.encode(&raw);

        let result = decrypt(&corrupted, passphrase);
        assert!(result.is_err());
    }

    #[test]
    fn decrypt_corrupted_salt_fails() {
        let plaintext = b"Some data";
        let passphrase = "test-pass";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        // Flip a bit in the salt region
        let mut raw = BASE64.decode(&encrypted_str).expect("valid base64");
        raw[V2_SALT_OFFSET] ^= 0xFF;
        let corrupted = BASE64.encode(&raw);

        let result = decrypt(&corrupted, passphrase);
        assert!(result.is_err());
    }

    #[test]
    fn decrypt_corrupted_nonce_fails() {
        let plaintext = b"Some data";
        let passphrase = "test-pass";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        // Flip a bit in the nonce region
        let mut raw = BASE64.decode(&encrypted_str).expect("valid base64");
        raw[V2_NONCE_OFFSET] ^= 0xFF;
        let corrupted = BASE64.encode(&raw);

        let result = decrypt(&corrupted, passphrase);
        assert!(result.is_err());
    }

    #[test]
    fn decrypt_empty_string_fails() {
        let result = decrypt("", "passphrase");
        assert!(result.is_err());
    }

    #[test]
    fn decrypt_exactly_minimum_length_minus_one_fails() {
        // Exactly salt + nonce + 15 bytes (one less than the 16-byte auth tag)
        let data = vec![0u8; SALT_SIZE + NONCE_SIZE + 15];
        let encoded = BASE64.encode(&data);
        assert!(decrypt(&encoded, "pass").is_err());
    }

    #[test]
    fn decrypt_exactly_minimum_length_fails_with_wrong_key() {
        // salt + nonce + 16 bytes of garbage "ciphertext"
        let data = vec![0u8; SALT_SIZE + NONCE_SIZE + 16];
        let encoded = BASE64.encode(&data);
        // Passes the length check but fails decryption
        assert!(decrypt(&encoded, "pass").is_err());
    }

    // ── is_encrypted heuristic ──────────────────────────────────────────

    #[test]
    fn is_encrypted_detects_encrypted_data() {
        let plaintext = b"Hello, World!";
        let passphrase = "test-passphrase";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        assert!(is_encrypted(&encrypted_str));
    }

    #[test]
    fn is_encrypted_rejects_plaintext() {
        let plaintext = r#"{"key": "value"}"#;
        assert!(!is_encrypted(plaintext));
    }

    #[test]
    fn is_encrypted_rejects_empty_string() {
        assert!(!is_encrypted(""));
    }

    #[test]
    fn is_encrypted_rejects_short_base64() {
        // Valid base64 but too short to be encrypted data
        let short = BASE64.encode(vec![0u8; SALT_SIZE + NONCE_SIZE + 10]);
        assert!(!is_encrypted(&short));
    }

    #[test]
    fn is_encrypted_rejects_non_base64() {
        assert!(!is_encrypted("definitely not base64 $$$ !!!"));
    }

    // ── Passphrase edge cases ───────────────────────────────────────────

    #[test]
    fn roundtrip_with_unicode_passphrase() {
        let plaintext = b"Unicode passphrase test";
        let passphrase = "pässwörd-密码-🔑";

        let encrypted = encrypt(plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption should succeed");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    #[test]
    fn roundtrip_with_very_long_passphrase() {
        let plaintext = b"Long passphrase test";
        let passphrase: String = "a".repeat(10_000);

        let encrypted = encrypt(plaintext, &passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, &passphrase).expect("decryption should succeed");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    #[test]
    fn different_passphrases_produce_different_ciphertexts_when_decoded() {
        let plaintext = b"Same plaintext";
        let pass1 = "passphrase-one";
        let pass2 = "passphrase-two";

        let enc1 = encrypt(plaintext, pass1).expect("encrypt");
        let enc2 = encrypt(plaintext, pass2).expect("encrypt");

        // Different passphrases → different raw bytes (even ignoring salt/nonce randomness)
        let raw1 = BASE64
            .decode(String::from_utf8(enc1).expect("utf8"))
            .expect("base64");
        let raw2 = BASE64
            .decode(String::from_utf8(enc2).expect("utf8"))
            .expect("base64");

        // Ciphertext portions must differ
        let ct1 = &raw1[V2_BODY_OFFSET..];
        let ct2 = &raw2[V2_BODY_OFFSET..];
        assert_ne!(ct1, ct2);
    }

    // ── Binary / non-UTF8 plaintext ─────────────────────────────────────

    #[test]
    fn roundtrip_binary_data() {
        let plaintext: Vec<u8> = (0..=255).collect();
        let passphrase = "binary-data-test";

        let encrypted = encrypt(&plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(plaintext, decrypted);
    }

    #[test]
    fn roundtrip_all_zero_bytes() {
        let plaintext = vec![0u8; 1024];
        let passphrase = "zeroes";

        let encrypted = encrypt(&plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(plaintext, decrypted);
    }

    // ── derive_key ──────────────────────────────────────────────────────

    #[test]
    fn derive_key_produces_consistent_output() {
        let passphrase = "test-passphrase";
        let salt = [0u8; SALT_SIZE];

        let key1 = derive_key(passphrase, &salt);
        let key2 = derive_key(passphrase, &salt);

        assert_eq!(key1, key2);
    }

    #[test]
    fn derive_key_different_salts_produce_different_keys() {
        let passphrase = "test-passphrase";
        let salt1 = [0u8; SALT_SIZE];
        let mut salt2 = [0u8; SALT_SIZE];
        salt2[0] = 1;

        let key1 = derive_key(passphrase, &salt1);
        let key2 = derive_key(passphrase, &salt2);

        assert_ne!(key1, key2);
    }

    #[test]
    fn derive_key_different_passphrases_produce_different_keys() {
        let salt = [42u8; SALT_SIZE];

        let key1 = derive_key("passphrase-a", &salt);
        let key2 = derive_key("passphrase-b", &salt);

        assert_ne!(key1, key2);
    }

    #[test]
    fn derive_key_empty_passphrase() {
        let salt = [0u8; SALT_SIZE];
        // Should not panic – just produces a deterministic key
        let key1 = derive_key("", &salt);
        let key2 = derive_key("", &salt);
        assert_eq!(key1, key2);
    }

    // ── EncryptionConfig ────────────────────────────────────────────────

    #[test]
    fn encryption_config_default_is_disabled() {
        let cfg = EncryptionConfig::default();
        assert!(!cfg.enabled);
        assert!(cfg.passphrase.is_none());
        assert!(cfg.env_var.is_none());
    }

    #[test]
    fn encryption_config_new_is_enabled() {
        let cfg = EncryptionConfig::new("secret".to_string());
        assert!(cfg.enabled);
        assert_eq!(cfg.passphrase.as_deref(), Some("secret"));
        assert!(cfg.env_var.is_none());
    }

    #[test]
    fn encryption_config_from_env_is_enabled() {
        let cfg = EncryptionConfig::from_env("MY_VAR".to_string());
        assert!(cfg.enabled);
        assert!(cfg.passphrase.is_none());
        assert_eq!(cfg.env_var.as_deref(), Some("MY_VAR"));
    }

    #[test]
    fn encryption_config_get_passphrase_direct() {
        let cfg = EncryptionConfig::new("hello".to_string());
        assert_eq!(cfg.get_passphrase().unwrap(), Some("hello".to_string()));
    }

    #[test]
    fn encryption_config_get_passphrase_none_when_disabled() {
        let cfg = EncryptionConfig::default();
        assert_eq!(cfg.get_passphrase().unwrap(), None);
    }

    #[test]
    fn encryption_config_serde_roundtrip() {
        let cfg = EncryptionConfig::new("test".to_string());
        let json = serde_json::to_string(&cfg).expect("serialize");
        let deserialized: EncryptionConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(deserialized.enabled, cfg.enabled);
        assert_eq!(deserialized.passphrase, cfg.passphrase);
    }

    #[test]
    fn encryption_config_serde_skips_none_fields() {
        let cfg = EncryptionConfig::default();
        let json = serde_json::to_string(&cfg).expect("serialize");
        assert!(!json.contains("passphrase"));
        assert!(!json.contains("env_var"));
    }

    // ── StateEncryption ─────────────────────────────────────────────────

    #[test]
    fn state_encryption_enabled_disabled() {
        let config = EncryptionConfig::default();
        let encryption = StateEncryption::new_for_test(config.clone()).expect("should create");
        assert!(!encryption.is_enabled());

        let config = EncryptionConfig::new("test-passphrase".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("should create");
        assert!(encryption.is_enabled());
    }

    #[test]
    fn state_encryption_roundtrip() {
        let config = EncryptionConfig::new("my-secret-passphrase".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("should create");

        let data = b"Test state data";

        let encrypted = encryption.encrypt(data).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted =
            decrypt(&encrypted_str, "my-secret-passphrase").expect("decryption should succeed");

        assert_eq!(data.to_vec(), decrypted);
    }

    #[test]
    fn state_encryption_decrypt_roundtrip() {
        let config = EncryptionConfig::new("my-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("should create");

        let data = b"state data to encrypt";
        let encrypted = encryption.encrypt(data).expect("encrypt");
        let decrypted = encryption.decrypt(&encrypted).expect("decrypt");

        assert_eq!(data.to_vec(), decrypted);
    }

    #[test]
    fn state_encryption_disabled_passthrough() {
        let config = EncryptionConfig::default();
        let encryption = StateEncryption::new_for_test(config).expect("should create");

        let data = b"Plain text data";

        let result = encryption.decrypt(data).expect("should succeed");
        assert_eq!(data.to_vec(), result);
    }

    #[test]
    fn state_encryption_disabled_encrypt_passthrough_on_decrypt() {
        // When disabled, decrypt returns data as-is even if it looks like garbage
        let config = EncryptionConfig::default();
        let encryption = StateEncryption::new_for_test(config).expect("should create");

        let garbage = b"\x00\x01\x02\x03";
        let result = encryption.decrypt(garbage).expect("should succeed");
        assert_eq!(garbage.to_vec(), result);
    }

    // ── encrypt output format ───────────────────────────────────────────

    #[test]
    fn encrypt_produces_valid_base64() {
        let plaintext = b"Test data";
        let passphrase = "test";

        let encrypted = encrypt(plaintext, passphrase).expect("should encrypt");
        let encrypted_str = String::from_utf8(encrypted.clone()).expect("valid UTF-8");

        let decoded = BASE64.decode(&encrypted_str).expect("valid base64");
        assert!(decoded.len() > plaintext.len());
    }

    #[test]
    fn encrypted_output_has_expected_structure() {
        let plaintext = b"Hello";
        let passphrase = "test";

        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let raw = BASE64.decode(&encrypted_str).expect("base64");

        // raw = header(13) + salt(16) + nonce(12) + ciphertext(len(plaintext) + 16 GCM tag)
        let expected_len = HEADER_SIZE + SALT_SIZE + NONCE_SIZE + plaintext.len() + TAG_SIZE;
        assert_eq!(raw.len(), expected_len);
    }

    // ── File I/O ────────────────────────────────────────────────────────

    #[test]
    fn read_write_encrypted_file() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("test.enc");

        let plaintext = b"Secret file content";
        let passphrase = "file-passphrase";

        write_encrypted(&path, plaintext, passphrase).expect("write encrypted");
        let decrypted = read_decrypted(&path, passphrase).expect("read decrypted");

        assert_eq!(plaintext.to_vec(), decrypted.into_bytes());
    }

    #[test]
    fn read_decrypted_wrong_passphrase_fails() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("test.enc");

        write_encrypted(&path, b"data", "correct").expect("write");
        let result = read_decrypted(&path, "wrong");
        assert!(result.is_err());
    }

    #[test]
    fn read_decrypted_nonexistent_file_fails() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("does-not-exist.enc");

        let result = read_decrypted(&path, "pass");
        assert!(result.is_err());
    }

    #[test]
    fn write_encrypted_file_is_base64_on_disk() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("test.enc");

        write_encrypted(&path, b"data", "pass").expect("write");
        let on_disk = std::fs::read_to_string(&path).expect("read");

        // Should be valid base64
        assert!(BASE64.decode(&on_disk).is_ok());
        // Should NOT be the plaintext
        assert_ne!(on_disk, "data");
    }

    #[test]
    fn state_encryption_file_roundtrip() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("state.json");

        let config = EncryptionConfig::new("test-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("should create");

        let data = br#"{"key": "value"}"#;

        encryption.write_file(&path, data).expect("write file");
        let content = encryption.read_file(&path).expect("read file");

        assert_eq!(String::from_utf8_lossy(data), content);
    }

    #[test]
    fn state_encryption_unencrypted_fallback() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("plain.json");

        let config = EncryptionConfig::new("test-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("should create");

        // Write unencrypted file directly
        let data = r#"{"plain": "data"}"#;
        std::fs::write(&path, data).expect("write plain");

        // Should be able to read it back
        let content = encryption.read_file(&path).expect("read file");
        assert_eq!(data, content);
    }

    #[test]
    fn state_encryption_disabled_writes_plaintext() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("plain.json");

        let config = EncryptionConfig::default();
        let encryption = StateEncryption::new_for_test(config).expect("create");

        let data = b"plain text content";
        encryption.write_file(&path, data).expect("write");

        let on_disk = std::fs::read(&path).expect("read");
        assert_eq!(data.to_vec(), on_disk);
    }

    #[test]
    fn state_encryption_disabled_reads_plaintext() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("plain.txt");
        std::fs::write(&path, "hello").expect("write");

        let config = EncryptionConfig::default();
        let encryption = StateEncryption::new_for_test(config).expect("create");

        let content = encryption.read_file(&path).expect("read");
        assert_eq!(content, "hello");
    }

    #[test]
    fn state_encryption_read_nonexistent_file_fails() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("nope.json");

        let config = EncryptionConfig::new("pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        assert!(encryption.read_file(&path).is_err());
    }

    // ── Edge-case: large data >1 MB ─────────────────────────────────────

    #[test]
    fn encrypt_decrypt_data_over_1mb() {
        // 2 MiB of pseudo-random data
        let plaintext: Vec<u8> = (0u64..2_097_152)
            .map(|i| (i.wrapping_mul(7) % 256) as u8)
            .collect();
        let passphrase = "large-2mb-passphrase";

        let encrypted = encrypt(&plaintext, passphrase).expect("encryption should succeed");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decryption should succeed");

        assert_eq!(plaintext, decrypted);
    }

    // ── Edge-case: key boundary values ──────────────────────────────────

    #[test]
    fn roundtrip_single_char_passphrase() {
        let plaintext = b"single char key";
        let passphrase = "x";

        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    #[test]
    fn roundtrip_whitespace_only_passphrase() {
        let plaintext = b"whitespace key test";
        let passphrase = "   \t\n  ";

        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    #[test]
    fn roundtrip_max_reasonable_passphrase() {
        let plaintext = b"max key test";
        // 100 KB passphrase
        let passphrase: String = "Z".repeat(100_000);

        let encrypted = encrypt(plaintext, &passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, &passphrase).expect("decrypt");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    // ── Edge-case: nonce uniqueness at raw byte level ───────────────────

    #[test]
    fn nonce_uniqueness_raw_salt_and_nonce_differ() {
        let plaintext = b"nonce uniqueness check";
        let passphrase = "same-passphrase";

        let enc1 = encrypt(plaintext, passphrase).expect("encrypt");
        let enc2 = encrypt(plaintext, passphrase).expect("encrypt");

        let raw1 = BASE64
            .decode(String::from_utf8(enc1).expect("utf8"))
            .expect("base64");
        let raw2 = BASE64
            .decode(String::from_utf8(enc2).expect("utf8"))
            .expect("base64");

        let salt_nonce_1 = &raw1[V2_SALT_OFFSET..V2_BODY_OFFSET];
        let salt_nonce_2 = &raw2[V2_SALT_OFFSET..V2_BODY_OFFSET];

        // Random salt+nonce must differ between encryptions
        assert_ne!(salt_nonce_1, salt_nonce_2);
    }

    // ── Edge-case: tampered auth tag detection ──────────────────────────

    #[test]
    fn tampered_auth_tag_detected() {
        let plaintext = b"auth tag tamper test";
        let passphrase = "test-pass";

        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        let mut raw = BASE64.decode(&encrypted_str).expect("base64");
        // Flip the last byte (inside the GCM auth tag)
        let last = raw.len() - 1;
        raw[last] ^= 0xFF;
        let corrupted = BASE64.encode(&raw);

        assert!(decrypt(&corrupted, passphrase).is_err());
    }

    #[test]
    fn tampered_single_bit_flip_detected() {
        let plaintext = b"bit flip detection";
        let passphrase = "bit-flip-pass";

        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        let mut raw = BASE64.decode(&encrypted_str).expect("base64");
        // Flip a single bit in the middle of the ciphertext
        let mid = raw.len() / 2;
        raw[mid] ^= 0x01;
        let corrupted = BASE64.encode(&raw);

        assert!(decrypt(&corrupted, passphrase).is_err());
    }

    // ── Edge-case: wrong key returns error, not garbage ─────────────────

    #[test]
    fn wrong_key_returns_error_not_garbage_data() {
        let plaintext = b"This must not leak through wrong key";
        let correct = "correct-key";
        let wrong = "wrong-key";

        let encrypted = encrypt(plaintext, correct).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        let result = decrypt(&encrypted_str, wrong);
        // Must be Err — AES-GCM authenticated encryption must reject wrong keys
        assert!(
            result.is_err(),
            "wrong key must return Err, not Ok with garbage"
        );

        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("wrong passphrase or corrupted data"),
            "error message should indicate wrong passphrase, got: {err_msg}"
        );
    }

    #[test]
    fn wrong_key_similar_passphrase_returns_error() {
        let plaintext = b"subtle key difference";
        let correct = "my-passphrase-abc";
        let wrong = "my-passphrase-abd"; // off by one char

        let encrypted = encrypt(plaintext, correct).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");

        assert!(
            decrypt(&encrypted_str, wrong).is_err(),
            "even a single-char difference must cause decryption failure"
        );
    }

    // ── Realistic data roundtrips ───────────────────────────────────────

    #[test]
    fn roundtrip_realistic_json_state() {
        let state_json = br#"{
            "plan_id": "abc123",
            "workspace": "/home/user/project",
            "crates": [
                {"name": "core", "version": "0.1.0", "status": "published"},
                {"name": "cli", "version": "0.2.0", "status": "pending"}
            ],
            "started_at": "2024-01-15T10:30:00Z",
            "token": "cio_supersecrettoken1234567890"
        }"#;
        let passphrase = "ci-pipeline-key-2024";

        let encrypted = encrypt(state_json, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(state_json.to_vec(), decrypted);
    }

    #[test]
    fn roundtrip_event_log_jsonl() {
        let events = b"{\"event\":\"publish_start\",\"crate\":\"core\",\"ts\":1700000000}\n\
                       {\"event\":\"publish_ok\",\"crate\":\"core\",\"ts\":1700000005}\n\
                       {\"event\":\"publish_start\",\"crate\":\"cli\",\"ts\":1700000010}\n";
        let passphrase = "event-log-key";

        let encrypted = encrypt(events, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(events.to_vec(), decrypted);
    }

    // ── Key derivation edge cases ───────────────────────────────────────

    #[test]
    fn derive_key_always_produces_32_bytes() {
        for passphrase in ["", "a", "short", &"x".repeat(10_000)] {
            for salt in [&[0u8; 0][..], &[0u8; 1], &[0u8; SALT_SIZE], &[0xFF; 64]] {
                let key = derive_key(passphrase, salt);
                assert_eq!(
                    key.len(),
                    KEY_SIZE,
                    "key must be {KEY_SIZE} bytes for passphrase len={}, salt len={}",
                    passphrase.len(),
                    salt.len()
                );
            }
        }
    }

    #[test]
    fn derive_key_with_empty_salt() {
        let key1 = derive_key("passphrase", &[]);
        let key2 = derive_key("passphrase", &[]);
        assert_eq!(key1, key2, "empty salt should still be deterministic");
        assert_eq!(key1.len(), KEY_SIZE);
    }

    // ── AES block boundary tests ────────────────────────────────────────

    #[test]
    fn encrypt_decrypt_exactly_aes_block_size() {
        // AES block size is 16 bytes; GCM is a stream mode, but block boundary is interesting
        let plaintext = [0xABu8; 16];
        let passphrase = "block-boundary";

        let encrypted = encrypt(&plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    #[test]
    fn encrypt_decrypt_multi_block_boundaries() {
        let passphrase = "multi-block";
        for size in [15, 16, 17, 31, 32, 33, 48, 64, 128, 255, 256, 257] {
            let plaintext: Vec<u8> = (0..size).map(|i| (i % 256) as u8).collect();
            let encrypted = encrypt(&plaintext, passphrase).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
            let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");
            assert_eq!(plaintext, decrypted, "roundtrip failed for size {size}");
        }
    }

    // ── StateEncryption error paths ─────────────────────────────────────

    #[test]
    fn state_encryption_encrypt_enabled_no_passphrase_errors() {
        let config = EncryptionConfig {
            enabled: true,
            passphrase: None,
            env_var: None,
        };
        let encryption = StateEncryption::new_for_test(config).expect("create");
        assert!(!encryption.is_enabled());

        let result = encryption.encrypt(b"data");
        assert!(result.is_err(), "encrypt with no passphrase should fail");
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("no passphrase"),
            "error should mention missing passphrase, got: {err}"
        );
    }

    #[test]
    fn state_encryption_cross_config_decrypt_fails() {
        let config_a = EncryptionConfig::new("key-alpha".to_string());
        let config_b = EncryptionConfig::new("key-beta".to_string());
        let enc_a = StateEncryption::new_for_test(config_a).expect("create");
        let enc_b = StateEncryption::new_for_test(config_b).expect("create");

        let data = b"cross-config secret";
        let encrypted = enc_a.encrypt(data).expect("encrypt with A");

        // B's decrypt should fall back to returning raw data (not the plaintext)
        let result = enc_b.decrypt(&encrypted).expect("decrypt returns fallback");
        assert_ne!(
            result,
            data.to_vec(),
            "wrong config must not produce original plaintext"
        );
    }

    // ── Truncation / malformed ciphertext ───────────────────────────────

    #[test]
    fn decrypt_truncated_after_header_fails() {
        let plaintext = b"data to truncate";
        let passphrase = "trunc-pass";

        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let raw = BASE64.decode(&encrypted_str).expect("base64");

        // Truncate to the minimum length that still passes the length check
        let truncated = &raw[..V2_BODY_OFFSET + TAG_SIZE];
        let encoded = BASE64.encode(truncated);

        assert!(
            decrypt(&encoded, passphrase).is_err(),
            "truncated ciphertext must fail decryption"
        );
    }

    // ── is_encrypted edge cases ─────────────────────────────────────────

    #[test]
    fn is_encrypted_accepts_exact_minimum_length() {
        // Exactly salt(16) + nonce(12) + 16 bytes = 44 bytes of raw data
        let data = vec![0u8; SALT_SIZE + NONCE_SIZE + 16];
        let encoded = BASE64.encode(&data);
        assert!(
            is_encrypted(&encoded),
            "minimum-length valid base64 should pass heuristic"
        );
    }

    // ── Repeated operations ─────────────────────────────────────────────

    #[test]
    fn multiple_sequential_encrypt_decrypt_cycles() {
        let passphrase = "cycle-test";
        let mut data = b"initial plaintext".to_vec();

        for i in 0..50 {
            let encrypted = encrypt(&data, passphrase)
                .unwrap_or_else(|e| panic!("encrypt failed on cycle {i}: {e}"));
            let encrypted_str = String::from_utf8(encrypted)
                .unwrap_or_else(|e| panic!("utf8 failed on cycle {i}: {e}"));
            let decrypted = decrypt(&encrypted_str, passphrase)
                .unwrap_or_else(|e| panic!("decrypt failed on cycle {i}: {e}"));
            assert_eq!(data, decrypted, "mismatch on cycle {i}");
            // Mutate data slightly for next cycle
            data.push((i % 256) as u8);
        }
    }

    // ── Null bytes and high-entropy data ────────────────────────────────

    #[test]
    fn roundtrip_null_bytes_in_plaintext() {
        let plaintext = b"before\x00middle\x00\x00after\x00";
        let passphrase = "null-byte-pass";

        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(plaintext.to_vec(), decrypted);
    }

    #[test]
    fn roundtrip_all_0xff_bytes() {
        let plaintext = vec![0xFFu8; 512];
        let passphrase = "high-entropy";

        let encrypted = encrypt(&plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");

        assert_eq!(plaintext, decrypted);
    }

    // ── Env-var passphrase resolution (temp_env) ────────────────────────

    #[test]
    #[serial]
    fn env_var_passphrase_resolution() {
        let cfg = EncryptionConfig::from_env("SHIPPER_TEST_PASS_1".to_string());
        temp_env::with_var("SHIPPER_TEST_PASS_1", Some("env-secret"), || {
            let passphrase = cfg.get_passphrase().unwrap();
            assert_eq!(passphrase, Some("env-secret".to_string()));
        });
    }

    #[test]
    #[serial]
    fn env_var_passphrase_missing_returns_none() {
        let cfg = EncryptionConfig::from_env("SHIPPER_TEST_MISSING_VAR".to_string());
        temp_env::with_var("SHIPPER_TEST_MISSING_VAR", None::<&str>, || {
            let passphrase = cfg.get_passphrase().unwrap();
            assert_eq!(passphrase, None);
        });
    }

    #[test]
    #[serial]
    fn state_encryption_from_env_var_roundtrip() {
        let config = EncryptionConfig::from_env("SHIPPER_TEST_ENC_PASS".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        temp_env::with_var("SHIPPER_TEST_ENC_PASS", Some("my-env-key"), || {
            assert!(encryption.is_enabled());

            let data = b"env-var encrypted data";
            let encrypted = encryption.encrypt(data).expect("encrypt");
            let decrypted = encryption.decrypt(&encrypted).expect("decrypt");
            assert_eq!(data.to_vec(), decrypted);
        });
    }

    #[test]
    #[serial]
    fn state_encryption_env_var_takes_precedence() {
        let config = EncryptionConfig {
            enabled: true,
            passphrase: Some("inline-pass".to_string()),
            env_var: Some("SHIPPER_TEST_PRIO_PASS".to_string()),
        };
        let encryption = StateEncryption::new_for_test(config).expect("create");

        temp_env::with_var("SHIPPER_TEST_PRIO_PASS", Some("env-pass"), || {
            // StateEncryption.get_passphrase tries env var first
            let data = b"priority test";
            let encrypted = encryption.encrypt(data).expect("encrypt");

            // Must decrypt with "env-pass" (env takes priority in StateEncryption)
            let encrypted_str = String::from_utf8(encrypted).expect("utf8");
            assert!(
                decrypt(&encrypted_str, "env-pass").is_ok(),
                "env var passphrase should take priority"
            );
        });
    }

    #[test]
    #[serial]
    fn state_encryption_file_roundtrip_with_env_var() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("env_enc.json");

        let config = EncryptionConfig::from_env("SHIPPER_TEST_FILE_PASS".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        temp_env::with_var("SHIPPER_TEST_FILE_PASS", Some("file-env-key"), || {
            let data = br#"{"encrypted_via": "env_var"}"#;
            encryption.write_file(&path, data).expect("write");
            let content = encryption.read_file(&path).expect("read");
            assert_eq!(String::from_utf8_lossy(data), content);
        });
    }

    // ── Salt uniqueness across many encryptions ─────────────────────────

    #[test]
    fn salt_uniqueness_across_10_encryptions() {
        let plaintext = b"salt uniqueness test";
        let passphrase = "salt-test";

        let mut salts = Vec::new();
        for _ in 0..10 {
            let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("utf8");
            let raw = BASE64.decode(&encrypted_str).expect("base64");
            let salt = raw[V2_SALT_OFFSET..V2_NONCE_OFFSET].to_vec();
            salts.push(salt);
        }

        // All salts must be unique
        for i in 0..salts.len() {
            for j in (i + 1)..salts.len() {
                assert_ne!(salts[i], salts[j], "salt collision at indices {i} and {j}");
            }
        }
    }

    // ── Key derivation with special passphrases ─────────────────────────

    #[test]
    fn derive_key_unicode_passphrase_is_deterministic() {
        let passphrase = "пароль-密码-🔑";
        let salt = [0x42u8; SALT_SIZE];
        let key1 = derive_key(passphrase, &salt);
        let key2 = derive_key(passphrase, &salt);
        assert_eq!(key1, key2);
    }

    #[test]
    fn derive_key_newline_passphrase_differs_from_stripped() {
        let salt = [0u8; SALT_SIZE];
        let key_with_newlines = derive_key("pass\nphrase\n", &salt);
        let key_stripped = derive_key("passphrase", &salt);
        assert_ne!(key_with_newlines, key_stripped);
    }

    // ── Double encryption ───────────────────────────────────────────────

    #[test]
    fn double_encrypt_roundtrip() {
        let plaintext = b"double layer secret";
        let pass1 = "outer-key";
        let pass2 = "inner-key";

        let inner = encrypt(plaintext, pass1).expect("encrypt inner");
        let outer = encrypt(&inner, pass2).expect("encrypt outer");

        let outer_str = String::from_utf8(outer).expect("utf8");
        let decrypted_outer = decrypt(&outer_str, pass2).expect("decrypt outer");
        let inner_str = String::from_utf8(decrypted_outer).expect("utf8");
        let decrypted_inner = decrypt(&inner_str, pass1).expect("decrypt inner");

        assert_eq!(plaintext.to_vec(), decrypted_inner);
    }

    // ── is_encrypted edge cases ─────────────────────────────────────────

    #[test]
    fn is_encrypted_rejects_whitespace_around_base64() {
        let data = vec![0u8; SALT_SIZE + NONCE_SIZE + 16];
        let encoded = format!("  {}  ", BASE64.encode(&data));
        // Leading/trailing whitespace makes it invalid base64
        assert!(!is_encrypted(&encoded));
    }

    #[test]
    fn is_encrypted_rejects_json_object() {
        assert!(!is_encrypted(r#"{"plan_id":"abc","crates":[]}"#));
    }

    // ── StateEncryption fallback on malformed data ──────────────────────

    #[test]
    fn state_encryption_decrypt_returns_original_on_bad_encrypted_data() {
        let config = EncryptionConfig::new("test-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        // Data that isn't valid encrypted content
        let raw_json = b"plain JSON content";
        let result = encryption.decrypt(raw_json).expect("should fall back");
        assert_eq!(raw_json.to_vec(), result);
    }

    // ── File I/O with unicode content ───────────────────────────────────

    #[test]
    fn file_roundtrip_unicode_content() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("unicode.enc");

        let plaintext = "Ünïcödé cöntënt: 日本語テスト 🎉";
        write_encrypted(&path, plaintext.as_bytes(), "unicode-pass").expect("write");
        let decrypted = read_decrypted(&path, "unicode-pass").expect("read");
        assert_eq!(plaintext, decrypted);
    }

    // ── Encrypt/decrypt with GCM tag-sized plaintext ────────────────────

    #[test]
    fn encrypt_decrypt_exactly_gcm_tag_size() {
        // 16 bytes, same as the GCM authentication tag size
        let plaintext = [0xCD; 16];
        let passphrase = "tag-size-test";

        let encrypted = encrypt(&plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");
        assert_eq!(plaintext.to_vec(), decrypted);
    }

    // ── EncryptionConfig Display with both sources ──────────────────────

    #[test]
    fn display_config_passphrase_takes_precedence_in_display() {
        let cfg = EncryptionConfig {
            enabled: true,
            passphrase: Some("my-pass".to_string()),
            env_var: Some("MY_ENV".to_string()),
        };
        let display = cfg.to_string();
        // Display shows passphrase arm (first match) when both are present
        assert!(
            display.contains("passphrase:"),
            "should show passphrase branch, got: {display}"
        );
    }

    // ── mask_passphrase additional cases ─────────────────────────────────

    #[test]
    fn mask_passphrase_four_chars() {
        let masked = mask_passphrase("abcd");
        assert_eq!(masked, "a**d");
    }

    #[test]
    fn mask_passphrase_five_chars() {
        let masked = mask_passphrase("hello");
        assert_eq!(masked, "h***o");
    }

    #[test]
    fn mask_passphrase_with_spaces() {
        let masked = mask_passphrase("a b c");
        assert_eq!(masked, "a***c");
    }

    // ── StateEncryption disabled ignores env var ────────────────────────

    #[test]
    #[serial]
    fn state_encryption_disabled_ignores_env_var() {
        let config = EncryptionConfig {
            enabled: false,
            passphrase: None,
            env_var: Some("SHIPPER_TEST_IGNORED_VAR".to_string()),
        };
        let encryption = StateEncryption::new_for_test(config).expect("create");

        temp_env::with_var("SHIPPER_TEST_IGNORED_VAR", Some("secret"), || {
            assert!(!encryption.is_enabled());
            // decrypt should pass through raw data
            let data = b"not encrypted";
            let result = encryption.decrypt(data).expect("passthrough");
            assert_eq!(data.to_vec(), result);
        });
    }

    // ── Coverage gap: read_decrypted with non-UTF-8 plaintext ───────────

    /// Invariant: `read_decrypted` returns a UTF-8 error (not garbage) when the
    /// decrypted bytes are not valid UTF-8. Callers must not silently receive
    /// `String::from_utf8_lossy`-style data: a binary state file would be a
    /// bug, and surfacing the error is the safe behavior.
    #[test]
    fn read_decrypted_non_utf8_plaintext_errors() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("binary.enc");

        // Bytes that are valid AES-GCM plaintext but invalid UTF-8 (lone 0x80)
        let binary = vec![0x80u8, 0xFE, 0xFF, 0xC0, 0x80];
        write_encrypted(&path, &binary, "binary-pass").expect("write");

        let result = read_decrypted(&path, "binary-pass");
        assert!(
            result.is_err(),
            "non-UTF-8 decrypted data must surface as an error"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("not valid UTF-8"),
            "error should mention UTF-8 validation, got: {err}"
        );
    }

    // ── Coverage gap: write_encrypted file IO failure ───────────────────

    /// Invariant: `write_encrypted` propagates the underlying fs::write error
    /// instead of silently dropping the encrypted payload. Writing into a
    /// non-existent parent directory must fail.
    #[test]
    fn write_encrypted_to_invalid_path_errors() {
        let td = tempdir().expect("tempdir");
        // Parent directory does not exist
        let path = td.path().join("does_not_exist_dir").join("file.enc");

        let result = write_encrypted(&path, b"data", "pass");
        assert!(result.is_err(), "writing into a missing dir must fail");
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("failed to write encrypted file"),
            "error should mention failing write context, got: {err}"
        );
    }

    // ── Coverage gap: StateEncryption::write_file IO failure ────────────

    /// Same invariant as above but via the `StateEncryption` wrapper when
    /// encryption is enabled: failing fs::write must surface as Err.
    #[test]
    fn state_encryption_write_file_encrypted_path_io_error() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("missing_subdir").join("state.enc");

        let config = EncryptionConfig::new("io-err-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        let result = encryption.write_file(&path, b"payload");
        assert!(result.is_err(), "write to missing parent dir must fail");
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("failed to write encrypted file"),
            "error should mention failing write context, got: {err}"
        );
    }

    /// Invariant: when encryption is disabled, `write_file` still surfaces IO
    /// failures (it must not silently swallow the error).
    #[test]
    fn state_encryption_write_file_plaintext_path_io_error() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("missing_subdir").join("plain.txt");

        let config = EncryptionConfig::default();
        let encryption = StateEncryption::new_for_test(config).expect("create");

        let result = encryption.write_file(&path, b"plain payload");
        assert!(result.is_err(), "plain write to missing dir must fail");
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("failed to write file"),
            "error should mention failing write context, got: {err}"
        );
    }

    // ── Coverage gap: StateEncryption::read_file non-UTF-8 decrypted ─────

    /// Invariant: `read_file` returns an error rather than mangling non-UTF-8
    /// decrypted bytes. This protects callers that expect a `String` back.
    #[test]
    fn state_encryption_read_file_non_utf8_decrypted_errors() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("binary.enc");

        let config = EncryptionConfig::new("rf-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        // Encrypt binary (non-UTF-8) data using the StateEncryption wrapper so
        // the file on disk is a valid ciphertext under the configured passphrase.
        let binary = vec![0xFFu8, 0xFE, 0xFD, 0x80, 0xC0];
        encryption
            .write_file(&path, &binary)
            .expect("write encrypted");

        let result = encryption.read_file(&path);
        assert!(
            result.is_err(),
            "non-UTF-8 decrypted state should surface as Err"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("not valid UTF-8"),
            "error should mention UTF-8 validation, got: {err}"
        );
    }

    // ── Coverage gap: read_file when enabled and file is not encrypted ──

    /// Invariant: even when encryption is configured, `read_file` falls back
    /// to returning the raw file contents if decryption fails (so existing
    /// plaintext state isn't lost during a key rotation). The returned string
    /// must equal the on-disk bytes exactly.
    #[test]
    fn state_encryption_read_file_enabled_returns_plain_when_not_encrypted() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("plain.json");

        // Make sure the file content is short enough that it is not even
        // a valid base64 encoding of a full salt+nonce+tag payload.
        let plain = r#"{"unencrypted": "legacy state"}"#;
        std::fs::write(&path, plain).expect("write plain");

        let config = EncryptionConfig::new("any-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        let content = encryption.read_file(&path).expect("read");
        assert_eq!(content, plain);
    }

    // ── Coverage gap: read_file enabled but read_to_string fails ────────

    /// Invariant: when encryption is enabled and the file cannot be read as a
    /// UTF-8 string at all (e.g., contains lone high bytes), the wrapper must
    /// surface the IO/decoding error rather than silently returning empty data.
    #[test]
    fn state_encryption_read_file_enabled_non_utf8_file_errors() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("garbage.bin");

        // Write raw non-UTF-8 bytes directly. The file is NOT a valid base64
        // ciphertext under our wrapper, and `read_to_string` will fail.
        std::fs::write(&path, [0xFFu8, 0xFE, 0xFD, 0x80, 0xC0]).expect("write");

        let config = EncryptionConfig::new("any-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        let result = encryption.read_file(&path);
        assert!(
            result.is_err(),
            "non-UTF-8 file contents must surface as Err when encryption enabled"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("failed to read file"),
            "error should mention failing read context, got: {err}"
        );
    }

    // ── Coverage gap: enabled config with no passphrase source ──────────

    /// Invariant: `EncryptionConfig::get_passphrase` returns `Ok(None)` when
    /// the config has neither an inline passphrase nor an env var. The
    /// surrounding code uses this to decide whether to require a passphrase
    /// before encrypting; surfacing `None` (not `Err`, not a default key) is
    /// the security-critical contract.
    #[test]
    fn encryption_config_enabled_no_source_returns_none_passphrase() {
        let cfg = EncryptionConfig {
            enabled: true,
            passphrase: None,
            env_var: None,
        };
        assert_eq!(cfg.get_passphrase().unwrap(), None);
    }

    /// Invariant: `EncryptionConfig::get_passphrase` returns `Ok(None)` (not
    /// `Err`) when an env_var is configured but unset. This lets callers
    /// distinguish "missing passphrase" from "lookup failure".
    #[test]
    #[serial]
    fn encryption_config_env_var_unset_returns_none_not_err() {
        let cfg = EncryptionConfig::from_env("SHIPPER_TEST_UNSET_PASS_X1".to_string());
        temp_env::with_var("SHIPPER_TEST_UNSET_PASS_X1", None::<&str>, || {
            let result = cfg.get_passphrase();
            assert!(result.is_ok());
            assert_eq!(result.unwrap(), None);
        });
    }

    // ── StateEncryption::get_passphrase fall-through semantics ───────────

    /// Invariant: when both an inline passphrase and an env_var are configured
    /// but the env_var is unset, `StateEncryption` falls back to the inline
    /// passphrase. This is required for roll-out scenarios where the env-var
    /// is the preferred source but not yet provisioned everywhere.
    #[test]
    #[serial]
    fn state_encryption_falls_back_to_inline_when_env_unset() {
        let config = EncryptionConfig {
            enabled: true,
            passphrase: Some("inline-fallback".to_string()),
            env_var: Some("SHIPPER_TEST_FALLBACK_VAR".to_string()),
        };
        let encryption = StateEncryption::new_for_test(config).expect("create");

        temp_env::with_var("SHIPPER_TEST_FALLBACK_VAR", None::<&str>, || {
            assert!(encryption.is_enabled());
            let data = b"fallback test data";
            let encrypted = encryption.encrypt(data).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("utf8");

            // Must decrypt with the inline passphrase (env wasn't set)
            assert!(
                decrypt(&encrypted_str, "inline-fallback").is_ok(),
                "must encrypt with the inline passphrase when env is unset"
            );
        });
    }

    /// Invariant: with `enabled: true` but no passphrase source whatsoever,
    /// `is_enabled` must return false so that callers don't think encryption
    /// is active when it actually has no key.
    #[test]
    fn state_encryption_is_enabled_false_when_enabled_but_no_passphrase() {
        let config = EncryptionConfig {
            enabled: true,
            passphrase: None,
            env_var: None,
        };
        let encryption = StateEncryption::new_for_test(config).expect("create");
        assert!(
            !encryption.is_enabled(),
            "enabled=true with no passphrase must report not-enabled"
        );
    }

    /// Invariant: with `enabled: true` and an env_var that is currently unset,
    /// `is_enabled` must return false (no usable passphrase available).
    #[test]
    #[serial]
    fn state_encryption_is_enabled_false_when_env_var_unset_and_no_inline() {
        let config = EncryptionConfig {
            enabled: true,
            passphrase: None,
            env_var: Some("SHIPPER_TEST_NOT_SET_AT_ALL_VAR".to_string()),
        };
        let encryption = StateEncryption::new_for_test(config).expect("create");
        temp_env::with_var("SHIPPER_TEST_NOT_SET_AT_ALL_VAR", None::<&str>, || {
            assert!(!encryption.is_enabled());
        });
    }

    /// Invariant: when `is_enabled` is false (no passphrase available), the
    /// `write_file` plaintext branch is taken and the on-disk bytes equal the
    /// input — encryption must not silently fail-open with a default key.
    #[test]
    fn state_encryption_write_file_no_passphrase_writes_plaintext() {
        let td = tempdir().expect("tempdir");
        let path = td.path().join("nopass.txt");

        let config = EncryptionConfig {
            enabled: true,
            passphrase: None,
            env_var: None,
        };
        let encryption = StateEncryption::new_for_test(config).expect("create");

        let data = b"would-be-encrypted but no passphrase";
        encryption.write_file(&path, data).expect("write plaintext");
        let on_disk = std::fs::read(&path).expect("read");
        assert_eq!(
            on_disk,
            data.to_vec(),
            "with no passphrase, write must NOT encrypt and must NOT use a default key"
        );
    }

    // ── Coverage gap: EncryptionConfig env_var serde roundtrip ──────────

    /// Invariant: `EncryptionConfig` deserialized from JSON containing only
    /// `env_var` (no inline passphrase) preserves the env_var.
    #[test]
    fn encryption_config_serde_roundtrip_env_var() {
        let cfg = EncryptionConfig::from_env("SHIPPER_TEST_SERDE_VAR".to_string());
        let json = serde_json::to_string(&cfg).expect("serialize");
        assert!(!json.contains("passphrase"));
        let de: EncryptionConfig = serde_json::from_str(&json).expect("deserialize");
        assert!(de.enabled);
        assert!(de.passphrase.is_none());
        assert_eq!(de.env_var.as_deref(), Some("SHIPPER_TEST_SERDE_VAR"));
    }

    /// Invariant: `enabled: false` is the serde default — `EncryptionConfig`
    /// deserialized from `{}` is the safe (disabled) default.
    #[test]
    fn encryption_config_deserialize_empty_object_is_disabled() {
        let cfg: EncryptionConfig = serde_json::from_str("{}").expect("deserialize empty");
        assert!(!cfg.enabled);
        assert!(cfg.passphrase.is_none());
        assert!(cfg.env_var.is_none());
    }

    // ── PBKDF2 constants invariant (security-critical pins) ─────────────

    /// Invariant pin: new payloads are written at 600,000 PBKDF2 iterations
    /// (OWASP guidance for PBKDF2-HMAC-SHA256). Reducing this lowers the cost
    /// of an offline brute-force attack; any change should be a conscious,
    /// reviewed action — this test is the trip-wire.
    #[test]
    fn pbkdf2_iteration_count_pinned_at_600k() {
        assert_eq!(
            PBKDF2_ITERATIONS, 600_000,
            "PBKDF2 iteration count is a security parameter; \
             do not change without explicit security review"
        );
    }

    /// Invariant pin: the legacy v1 iteration count is 100,000. It is a format
    /// constant, not a policy knob — changing it would make every payload
    /// written before the format was versioned undecryptable.
    #[test]
    fn legacy_v1_iteration_count_pinned_at_100k() {
        assert_eq!(
            PBKDF2_ITERATIONS_V1, 100_000,
            "v1 payloads were written at 100,000 iterations; \
             this constant is what keeps them readable"
        );
    }

    /// Invariant: the public `encrypt` entry point — the only way in from
    /// outside this crate — records 600,000 iterations in the header. This is
    /// the assertion that proves the low-cost test shims did not weaken the
    /// production default.
    #[test]
    fn public_encrypt_writes_600k_in_header() {
        // NOTE: deliberately `super::encrypt`, not the test shim.
        let encrypted = super::encrypt(b"production params", "prod-pass").expect("encrypt");
        let raw = BASE64
            .decode(String::from_utf8(encrypted).expect("utf8"))
            .expect("base64");

        assert_eq!(&raw[..FORMAT_MAGIC.len()], &FORMAT_MAGIC, "magic prefix");
        assert_eq!(raw[FORMAT_MAGIC.len()], FORMAT_VERSION, "format version 2");
        assert_eq!(
            raw[FORMAT_MAGIC.len() + 1],
            KDF_PBKDF2_HMAC_SHA256,
            "kdf id"
        );
        let iterations = u32::from_be_bytes([
            raw[FORMAT_MAGIC.len() + 2],
            raw[FORMAT_MAGIC.len() + 3],
            raw[FORMAT_MAGIC.len() + 4],
            raw[FORMAT_MAGIC.len() + 5],
        ]);
        assert_eq!(
            iterations, 600_000,
            "public encrypt must record the production iteration count"
        );
    }

    /// Invariant: a payload written by the public `encrypt` round-trips
    /// through the public `decrypt` at production parameters.
    #[test]
    fn production_params_roundtrip() {
        let plaintext = b"round trip at production cost";
        let encrypted = super::encrypt(plaintext, "prod-roundtrip").expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let decrypted = decrypt(&encrypted_str, "prod-roundtrip").expect("decrypt");
        assert_eq!(decrypted, plaintext);
    }

    // ── v1 backward compatibility ───────────────────────────────────────

    /// Invariant: a payload in the legacy unversioned format — no header,
    /// 100,000 iterations, no AAD, exactly what shipper wrote before this
    /// change — still decrypts through the current public `decrypt`.
    #[test]
    fn v1_payload_still_decrypts() {
        let plaintext = b"state written by an older shipper";
        let passphrase = "legacy-pass";

        let legacy = encrypt_v1_legacy(plaintext, passphrase);
        let legacy_str = String::from_utf8(legacy).expect("utf8");

        // The legacy payload has no magic prefix.
        let raw = BASE64.decode(&legacy_str).expect("base64");
        assert_ne!(
            &raw[..FORMAT_MAGIC.len()],
            &FORMAT_MAGIC,
            "v1 payload must not carry the v2 magic"
        );
        assert_eq!(
            raw.len(),
            SALT_SIZE + NONCE_SIZE + plaintext.len() + TAG_SIZE
        );

        let decrypted = decrypt(&legacy_str, passphrase).expect("v1 payload must still decrypt");
        assert_eq!(decrypted, plaintext);
    }

    /// Invariant: a v1 payload with the wrong passphrase still fails, i.e. the
    /// legacy path is not a decryption bypass.
    #[test]
    fn v1_payload_wrong_passphrase_fails() {
        let legacy = encrypt_v1_legacy(b"legacy secret", "right-pass");
        let legacy_str = String::from_utf8(legacy).expect("utf8");
        assert!(decrypt(&legacy_str, "wrong-pass").is_err());
    }

    /// Invariant: `StateEncryption` reads a legacy v1 file transparently, so
    /// an existing `.shipper/state.json` keeps loading after upgrade.
    #[test]
    fn state_encryption_reads_legacy_v1_file() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        let plaintext = br#"{"plan_id":"legacy"}"#;

        let legacy = encrypt_v1_legacy(plaintext, "legacy-file-pass");
        std::fs::write(&path, &legacy).expect("write legacy file");

        let config = EncryptionConfig::new("legacy-file-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");
        let content = encryption.read_file(&path).expect("read legacy file");
        assert_eq!(content.as_bytes(), plaintext);
    }

    /// Invariant: writes always use the current format. A legacy file that is
    /// read and then rewritten comes back as v2 — the upgrade happens through
    /// the normal write path, with no separate migration step that could lose
    /// data part-way.
    #[test]
    fn rewrite_of_legacy_file_upgrades_to_v2() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        let plaintext = br#"{"plan_id":"legacy"}"#;

        std::fs::write(&path, encrypt_v1_legacy(plaintext, "upgrade-pass")).expect("write legacy");

        let config = EncryptionConfig::new("upgrade-pass".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        let content = encryption.read_file(&path).expect("read legacy");
        encryption
            .write_file(&path, content.as_bytes())
            .expect("rewrite");

        let raw = BASE64
            .decode(std::fs::read_to_string(&path).expect("read back"))
            .expect("base64");
        assert_eq!(
            &raw[..FORMAT_MAGIC.len()],
            &FORMAT_MAGIC,
            "rewritten file must be v2"
        );

        let reread = encryption.read_file(&path).expect("read upgraded");
        assert_eq!(reread.as_bytes(), plaintext);
    }

    // ── Header integrity ────────────────────────────────────────────────

    /// Invariant: the header is authenticated. Rewriting the recorded
    /// iteration count to a cheap value makes decryption fail rather than
    /// causing a weakened key derivation to succeed — there is no downgrade
    /// attack against an already-written payload.
    #[test]
    fn header_iteration_downgrade_is_rejected() {
        let plaintext = b"downgrade me";
        let passphrase = "downgrade-pass";
        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let mut raw = BASE64
            .decode(String::from_utf8(encrypted).expect("utf8"))
            .expect("base64");

        raw[FORMAT_MAGIC.len() + 2..HEADER_SIZE].copy_from_slice(&1u32.to_be_bytes());
        let tampered = BASE64.encode(&raw);

        assert!(
            decrypt(&tampered, passphrase).is_err(),
            "tampering with the recorded iteration count must not decrypt"
        );
    }

    /// Invariant: an out-of-range iteration count in the header is refused
    /// outright, so a hostile file cannot force unbounded key-derivation work.
    #[test]
    fn header_absurd_iteration_count_is_rejected() {
        let encrypted = encrypt(b"bounded work", "bound-pass").expect("encrypt");
        let mut raw = BASE64
            .decode(String::from_utf8(encrypted).expect("utf8"))
            .expect("base64");

        raw[FORMAT_MAGIC.len() + 2..HEADER_SIZE].copy_from_slice(&u32::MAX.to_be_bytes());
        let tampered = BASE64.encode(&raw);

        assert!(decrypt(&tampered, "bound-pass").is_err());
    }

    /// Invariant: an unknown format version is not silently parsed as v2.
    #[test]
    fn unknown_format_version_does_not_decrypt() {
        let encrypted = encrypt(b"future format", "future-pass").expect("encrypt");
        let mut raw = BASE64
            .decode(String::from_utf8(encrypted).expect("utf8"))
            .expect("base64");

        raw[FORMAT_MAGIC.len()] = 99;
        let tampered = BASE64.encode(&raw);

        assert!(decrypt(&tampered, "future-pass").is_err());
    }

    /// Invariant: a v1 payload whose random salt happens to start with the v2
    /// magic bytes still decrypts. The v2 attempt fails authentication and the
    /// reader falls back to v1, which is what makes version detection
    /// unambiguous rather than merely improbable.
    #[test]
    fn v1_payload_with_magic_prefix_still_decrypts() {
        let plaintext = b"salt collides with magic";
        let passphrase = "collision-pass";

        // Construct a v1 payload with a chosen salt that begins with the magic
        // prefix, plus a plausible-looking version/kdf/iterations tail.
        let mut salt = [0u8; SALT_SIZE];
        salt[..FORMAT_MAGIC.len()].copy_from_slice(&FORMAT_MAGIC);
        salt[FORMAT_MAGIC.len()] = FORMAT_VERSION;
        salt[FORMAT_MAGIC.len() + 1] = KDF_PBKDF2_HMAC_SHA256;
        salt[FORMAT_MAGIC.len() + 2..HEADER_SIZE].copy_from_slice(&600_000u32.to_be_bytes());

        let nonce_bytes = [7u8; NONCE_SIZE];
        let key = super::derive_key(passphrase, &salt, PBKDF2_ITERATIONS_V1);
        let cipher = Aes256Gcm::new_from_slice(key.as_slice()).expect("cipher");
        let ciphertext = cipher
            .encrypt(&nonce_bytes.into(), &plaintext[..])
            .expect("v1 encrypt");

        let mut raw = Vec::new();
        raw.extend_from_slice(&salt);
        raw.extend_from_slice(&nonce_bytes);
        raw.extend_from_slice(&ciphertext);
        let encoded = BASE64.encode(&raw);

        let decrypted = decrypt(&encoded, passphrase)
            .expect("magic-prefixed v1 payload must fall back to the v1 reader");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn body_requires_every_field_even_for_an_empty_message() {
        let mut data = vec![1; SALT_SIZE];
        data.extend([2; NONCE_SIZE]);
        data.extend([3; TAG_SIZE]);
        for end in 0..data.len() {
            assert!(split_body(&data[..end]).is_none(), "accepted {end} bytes");
        }
        let body = split_body(&data).expect("complete body");
        assert_eq!(body.salt, [1; SALT_SIZE]);
        assert_eq!(body.nonce, [2; NONCE_SIZE]);
        assert_eq!(body.ciphertext, [3; TAG_SIZE]);
    }

    #[test]
    fn header_encodes_each_count_byte_in_network_order() {
        assert_eq!(
            build_header(0x01020304),
            *b"SHPRENC\x02\x01\x01\x02\x03\x04"
        );
    }

    /// Invariant pin: derived key size is 256 bits (32 bytes), as required by
    /// AES-256-GCM. Any other value would break the cipher construction.
    #[test]
    fn key_size_pinned_at_32_bytes() {
        assert_eq!(KEY_SIZE, 32, "AES-256 requires a 256-bit (32-byte) key");
    }

    /// Invariant pin: AES-GCM nonce is exactly 12 bytes (96 bits), per the
    /// recommended GCM nonce size. Anything else would either break interop
    /// or weaken the construction.
    #[test]
    fn nonce_size_pinned_at_12_bytes() {
        assert_eq!(NONCE_SIZE, 12, "AES-GCM standard nonce size is 96 bits");
    }

    /// Invariant pin: salt is at least 128 bits (16 bytes). This is the
    /// minimum size that prevents practical precomputation attacks against
    /// PBKDF2.
    #[test]
    fn salt_size_pinned_at_16_bytes() {
        assert_eq!(SALT_SIZE, 16, "PBKDF2 salt should be at least 128 bits");
    }

    // ── Format compatibility invariant ──────────────────────────────────

    /// Invariant: the encrypted payload layout is exactly
    /// `header(13) || salt(16) || nonce(12) || ciphertext(N) || tag(16)`, and
    /// the header is the AES-GCM associated data. This test pins the on-disk
    /// format so a future refactor that reorders the components fails fast.
    /// (The existing `encrypted_output_has_expected_structure` test pins the
    /// total length; this one pins each component's position by re-assembling
    /// the payload manually and decrypting with our cipher.)
    #[test]
    fn ciphertext_layout_is_header_salt_nonce_ciphertext_tag() {
        let plaintext = b"layout pin";
        let passphrase = "layout-pass";
        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let raw = BASE64.decode(&encrypted_str).expect("base64");

        assert!(raw.len() >= V2_BODY_OFFSET + TAG_SIZE);
        let header = &raw[..HEADER_SIZE];
        let salt = &raw[V2_SALT_OFFSET..V2_NONCE_OFFSET];
        let nonce_bytes = &raw[V2_NONCE_OFFSET..V2_BODY_OFFSET];
        let ct_tag = &raw[V2_BODY_OFFSET..];

        // Manually derive the key from the extracted salt and decrypt, using
        // the header as AAD exactly as `decrypt` does.
        let key = super::derive_key(passphrase, salt, TEST_ITERATIONS);
        let cipher = Aes256Gcm::new_from_slice(key.as_slice()).expect("cipher");
        let nonce = nonce_bytes.try_into().unwrap();
        let decrypted = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ct_tag,
                    aad: header,
                },
            )
            .expect("manual decrypt should succeed if layout matches");
        assert_eq!(decrypted, plaintext);

        // ciphertext-plus-tag must be plaintext_len + 16 (GCM tag)
        assert_eq!(ct_tag.len(), plaintext.len() + TAG_SIZE);
    }

    /// Invariant: a ciphertext produced by the public `encrypt` API today
    /// remains decryptable by the public `decrypt` API even if the
    /// intermediate representation is parsed and re-encoded byte-for-byte.
    /// This guards against silent base64 alphabet/padding regressions.
    #[test]
    fn ciphertext_survives_base64_decode_reencode_cycle() {
        let plaintext = b"base64 stability pin";
        let passphrase = "b64-stability";
        let encrypted = encrypt(plaintext, passphrase).expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");

        // Decode and re-encode using the same engine — must round-trip and
        // still decrypt successfully.
        let raw = BASE64.decode(&encrypted_str).expect("base64 decode");
        let reencoded = BASE64.encode(&raw);
        assert_eq!(reencoded, encrypted_str, "base64 round-trip must be stable");

        let decrypted = decrypt(&reencoded, passphrase).expect("decrypt");
        assert_eq!(decrypted, plaintext);
    }

    // ── is_encrypted byte-boundary checks ───────────────────────────────

    /// Invariant: `is_encrypted` returns false for base64 whose decoded length
    /// is exactly one byte below the minimum (salt + nonce + 16). This is the
    /// boundary that separates "could be a valid GCM payload" from "definitely
    /// can't be".
    #[test]
    fn is_encrypted_rejects_one_byte_below_minimum() {
        let data = vec![0u8; SALT_SIZE + NONCE_SIZE + 15];
        let encoded = BASE64.encode(&data);
        assert!(!is_encrypted(&encoded));
    }

    // ── StateEncryption::decrypt over actual encrypted bytes ────────────

    /// Invariant: `StateEncryption::decrypt` round-trips an encrypted Vec<u8>
    /// produced by the same wrapper via env-var, including when the env-var
    /// is used to source the key.
    #[test]
    #[serial]
    fn state_encryption_env_var_decrypt_handles_encrypted_bytes() {
        let config = EncryptionConfig::from_env("SHIPPER_TEST_DEC_VAR".to_string());
        let encryption = StateEncryption::new_for_test(config).expect("create");

        temp_env::with_var("SHIPPER_TEST_DEC_VAR", Some("dec-env-pass"), || {
            let data = b"env decrypt cycle";
            let encrypted = encryption.encrypt(data).expect("encrypt");
            let decrypted = encryption.decrypt(&encrypted).expect("decrypt");
            assert_eq!(decrypted, data);
        });
    }

    // ── mask_passphrase grapheme behavior ───────────────────────────────

    /// Invariant: `mask_passphrase` masks by Unicode scalar count, not byte
    /// count. A 3-char ASCII passphrase produces `*` (1 char) between the
    /// two anchor chars; a multi-byte 3-char passphrase must produce the
    /// same single-`*` shape.
    #[test]
    fn mask_passphrase_uses_char_count_not_byte_count() {
        // Three Unicode scalars, but multiple bytes each.
        let masked = mask_passphrase("αβγ");
        // Format: first + repeat(chars.len()-2) of '*' + last = "α" + "*" + "γ"
        assert_eq!(masked.chars().count(), 3);
        assert!(masked.starts_with('α'));
        assert!(masked.ends_with('γ'));
        assert!(masked.contains('*'));
    }

    /// Invariant: empty passphrases mask to a single `*` (never empty), so
    /// they can't be confused with an absent passphrase in log output.
    #[test]
    fn mask_passphrase_empty_produces_one_asterisk() {
        assert_eq!(mask_passphrase(""), "*");
    }

    // ── Negative test: never leak plaintext in masked output ────────────

    /// Invariant: masked passphrases must not contain any middle characters
    /// from the original passphrase (only the first and last). This is the
    /// "don't leak secrets in logs" contract.
    #[test]
    fn mask_passphrase_does_not_leak_middle_characters() {
        let secret = "DO-NOT-LEAK-MIDDLE";
        let masked = mask_passphrase(secret);
        let secret_chars: Vec<char> = secret.chars().collect();
        let masked_chars: Vec<char> = masked.chars().collect();

        assert_eq!(masked_chars.len(), secret_chars.len());
        assert_eq!(masked_chars.first(), secret_chars.first());
        assert_eq!(masked_chars.last(), secret_chars.last());
        assert!(
            masked_chars[1..masked_chars.len() - 1]
                .iter()
                .all(|ch| *ch == '*'),
            "masked output {masked:?} leaked middle characters"
        );
    }
}

// ── Property-based tests ────────────────────────────────────────────────

#[cfg(test)]
mod proptests {
    use super::*;
    // Low-iteration shims (see `test_kdf`): property tests run hundreds of
    // cases, so they must not pay the production KDF cost.
    use super::test_kdf::{derive_key, encrypt};
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn roundtrip_arbitrary_data(data in proptest::collection::vec(any::<u8>(), 0..4096)) {
            let passphrase = "prop-test-pass";
            let encrypted = encrypt(&data, passphrase).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
            let decrypted = decrypt(&encrypted_str, passphrase).expect("decrypt");
            prop_assert_eq!(data, decrypted);
        }

        #[test]
        fn roundtrip_arbitrary_passphrase(passphrase in "\\PC{1,200}") {
            let plaintext = b"fixed plaintext for passphrase fuzz";
            let encrypted = encrypt(plaintext, &passphrase).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
            let decrypted = decrypt(&encrypted_str, &passphrase).expect("decrypt");
            prop_assert_eq!(plaintext.to_vec(), decrypted);
        }

        #[test]
        fn roundtrip_arbitrary_data_and_passphrase(
            data in proptest::collection::vec(any::<u8>(), 0..1024),
            passphrase in "\\PC{1,100}",
        ) {
            let encrypted = encrypt(&data, &passphrase).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
            let decrypted = decrypt(&encrypted_str, &passphrase).expect("decrypt");
            prop_assert_eq!(data, decrypted);
        }

        #[test]
        fn encrypted_output_is_valid_base64(data in proptest::collection::vec(any::<u8>(), 0..512)) {
            let encrypted = encrypt(&data, "test").expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
            prop_assert!(BASE64.decode(&encrypted_str).is_ok());
        }

        #[test]
        fn wrong_passphrase_always_fails(
            data in proptest::collection::vec(any::<u8>(), 1..512),
            correct in "[a-z]{8,16}",
            wrong in "[A-Z]{8,16}",
        ) {
            // Ensure passphrases actually differ
            prop_assume!(correct != wrong);
            let encrypted = encrypt(&data, &correct).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
            prop_assert!(decrypt(&encrypted_str, &wrong).is_err());
        }

        #[test]
        fn encrypted_size_is_deterministic(data in proptest::collection::vec(any::<u8>(), 0..2048)) {
            let encrypted = encrypt(&data, "pass").expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
            let raw = BASE64.decode(&encrypted_str).expect("base64");
            // header(13) + salt(16) + nonce(12) + plaintext_len + gcm_tag(16)
            let expected = HEADER_SIZE + SALT_SIZE + NONCE_SIZE + data.len() + TAG_SIZE;
            prop_assert_eq!(raw.len(), expected);
        }

        #[test]
        fn is_encrypted_true_for_encrypt_output(data in proptest::collection::vec(any::<u8>(), 0..512)) {
            let encrypted = encrypt(&data, "test-pass").expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("valid UTF-8");
            prop_assert!(is_encrypted(&encrypted_str));
        }

        #[test]
        fn is_encrypted_never_panics(s in "\\PC{0,500}") {
            let _ = is_encrypted(&s);
        }

        #[test]
        fn decrypt_arbitrary_string_never_panics(s in "\\PC{0,500}") {
            let _ = decrypt(&s, "passphrase");
        }

        #[test]
        fn encrypt_output_is_always_utf8(
            data in proptest::collection::vec(any::<u8>(), 0..1024),
            passphrase in "\\PC{1,50}",
        ) {
            let encrypted = encrypt(&data, &passphrase).expect("encrypt");
            prop_assert!(String::from_utf8(encrypted).is_ok());
        }

        #[test]
        fn each_encrypt_produces_unique_ciphertext(data in proptest::collection::vec(any::<u8>(), 0..256)) {
            let a = encrypt(&data, "same-pass").expect("encrypt");
            let b = encrypt(&data, "same-pass").expect("encrypt");
            prop_assert_ne!(a, b);
        }

        #[test]
        fn encryption_config_serde_roundtrip_arbitrary(passphrase in "\\PC{1,100}") {
            let cfg = EncryptionConfig::new(passphrase.clone());
            let json = serde_json::to_string(&cfg).expect("serialize");
            let de: EncryptionConfig = serde_json::from_str(&json).expect("deserialize");
            prop_assert_eq!(de.enabled, true);
            prop_assert_eq!(de.passphrase.as_deref(), Some(passphrase.as_str()));
        }

        #[test]
        fn state_encryption_roundtrip_arbitrary(data in proptest::collection::vec(any::<u8>(), 0..1024)) {
            let config = EncryptionConfig::new("state-prop-pass".to_string());
            let se = StateEncryption::new_for_test(config).expect("create");
            let encrypted = se.encrypt(&data).expect("encrypt");
            let decrypted = se.decrypt(&encrypted).expect("decrypt");
            prop_assert_eq!(data, decrypted);
        }

        #[test]
        fn encryption_output_always_longer_than_input(data in proptest::collection::vec(any::<u8>(), 0..2048)) {
            let encrypted = encrypt(&data, "length-test").expect("encrypt");
            // Encrypted output (base64 of salt+nonce+ciphertext+tag) is always longer than plaintext
            prop_assert!(encrypted.len() > data.len());
        }

        #[test]
        fn tampered_ciphertext_always_fails(data in proptest::collection::vec(any::<u8>(), 1..512)) {
            let passphrase = "tamper-prop-test";
            let encrypted = encrypt(&data, passphrase).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("utf8");

            let mut raw = BASE64.decode(&encrypted_str).expect("base64");
            // Flip a byte in the ciphertext region (after header+salt+nonce)
            let idx = V2_BODY_OFFSET + (raw.len() - V2_BODY_OFFSET) / 2;
            raw[idx] ^= 0xFF;
            let corrupted = BASE64.encode(&raw);

            prop_assert!(decrypt(&corrupted, passphrase).is_err());
        }

        #[test]
        fn derive_key_always_produces_32_bytes_prop(
            passphrase in "\\PC{0,200}",
            salt in proptest::collection::vec(any::<u8>(), 0..64),
        ) {
            let key = derive_key(&passphrase, &salt);
            prop_assert_eq!(key.len(), KEY_SIZE);
        }

        #[test]
        fn decrypt_truncated_ciphertext_always_fails_prop(
            data in proptest::collection::vec(any::<u8>(), 1..512),
            trim in 1usize..17,
        ) {
            let passphrase = "truncation-prop";
            let encrypted = encrypt(&data, passphrase).expect("encrypt");
            let encrypted_str = String::from_utf8(encrypted).expect("utf8");
            let raw = BASE64.decode(&encrypted_str).expect("base64");

            // Trim `trim` bytes off the end (corrupts auth tag or ciphertext)
            if raw.len() > V2_BODY_OFFSET + TAG_SIZE {
                let truncated = &raw[..raw.len() - trim];
                if truncated.len() >= V2_BODY_OFFSET + TAG_SIZE {
                    let encoded = BASE64.encode(truncated);
                    prop_assert!(decrypt(&encoded, passphrase).is_err());
                }
            }
        }

        #[test]
        fn derive_key_deterministic_prop(
            passphrase in "\\PC{0,100}",
            salt in proptest::collection::vec(any::<u8>(), 0..32),
        ) {
            let key1 = derive_key(&passphrase, &salt);
            let key2 = derive_key(&passphrase, &salt);
            prop_assert_eq!(key1, key2, "derive_key must be deterministic");
        }

        #[test]
        fn salt_differs_across_encryptions_prop(data in proptest::collection::vec(any::<u8>(), 0..256)) {
            let a = encrypt(&data, "same-pass").expect("encrypt");
            let b = encrypt(&data, "same-pass").expect("encrypt");
            let raw_a = BASE64.decode(String::from_utf8(a).expect("utf8")).expect("base64");
            let raw_b = BASE64.decode(String::from_utf8(b).expect("utf8")).expect("base64");
            let salt_a = &raw_a[V2_SALT_OFFSET..V2_NONCE_OFFSET];
            let salt_b = &raw_b[V2_SALT_OFFSET..V2_NONCE_OFFSET];
            prop_assert_ne!(salt_a.to_vec(), salt_b.to_vec(), "salts must differ");
        }

        #[test]
        fn double_encrypt_roundtrip_prop(data in proptest::collection::vec(any::<u8>(), 0..256)) {
            let pass1 = "layer-one";
            let pass2 = "layer-two";
            let enc1 = encrypt(&data, pass1).expect("encrypt 1");
            let enc2 = encrypt(&enc1, pass2).expect("encrypt 2");
            let enc2_str = String::from_utf8(enc2).expect("utf8");
            let dec2 = decrypt(&enc2_str, pass2).expect("decrypt 2");
            let dec2_str = String::from_utf8(dec2).expect("utf8");
            let dec1 = decrypt(&dec2_str, pass1).expect("decrypt 1");
            prop_assert_eq!(data, dec1);
        }
    }
}

// ── Snapshot tests ──────────────────────────────────────────────────────

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use insta::{assert_debug_snapshot, assert_snapshot};

    // ── EncryptionConfig serialization ──────────────────────────────────

    #[test]
    fn config_default_json() {
        let cfg = EncryptionConfig::default();
        let json = serde_json::to_string_pretty(&cfg).expect("serialize");
        assert_snapshot!(json);
    }

    #[test]
    fn config_with_passphrase_json() {
        let cfg = EncryptionConfig::new("my-secret".to_string());
        let json = serde_json::to_string_pretty(&cfg).expect("serialize");
        assert_snapshot!(json);
    }

    #[test]
    fn config_with_env_var_json() {
        let cfg = EncryptionConfig::from_env("SHIPPER_ENCRYPT_KEY".to_string());
        let json = serde_json::to_string_pretty(&cfg).expect("serialize");
        assert_snapshot!(json);
    }

    #[test]
    fn config_enabled_no_passphrase_json() {
        let cfg = EncryptionConfig {
            enabled: true,
            passphrase: None,
            env_var: None,
        };
        let json = serde_json::to_string_pretty(&cfg).expect("serialize");
        assert_snapshot!(json);
    }

    #[test]
    fn config_with_both_passphrase_and_env_json() {
        let cfg = EncryptionConfig {
            enabled: true,
            passphrase: Some("inline-pass".to_string()),
            env_var: Some("SHIPPER_ENCRYPT_KEY".to_string()),
        };
        let json = serde_json::to_string_pretty(&cfg).expect("serialize");
        assert_snapshot!(json);
    }

    // ── Masked token format ─────────────────────────────────────────────

    #[test]
    fn mask_passphrase_normal() {
        assert_snapshot!(mask_passphrase("my-secret-passphrase"));
    }

    #[test]
    fn mask_passphrase_short_three_chars() {
        assert_snapshot!(mask_passphrase("abc"));
    }

    #[test]
    fn mask_passphrase_two_chars() {
        assert_snapshot!(mask_passphrase("ab"));
    }

    #[test]
    fn mask_passphrase_single_char() {
        assert_snapshot!(mask_passphrase("x"));
    }

    #[test]
    fn mask_passphrase_empty() {
        assert_snapshot!(mask_passphrase(""));
    }

    #[test]
    fn mask_passphrase_unicode() {
        assert_snapshot!(mask_passphrase("🔑secret🔒"));
    }

    // ── StateEncryption config display ──────────────────────────────────

    #[test]
    fn display_config_disabled() {
        let cfg = EncryptionConfig::default();
        assert_snapshot!(cfg.to_string());
    }

    #[test]
    fn display_config_with_passphrase() {
        let cfg = EncryptionConfig::new("super-secret-key".to_string());
        assert_snapshot!(cfg.to_string());
    }

    #[test]
    fn display_config_with_env_var() {
        let cfg = EncryptionConfig::from_env("SHIPPER_ENCRYPT_KEY".to_string());
        assert_snapshot!(cfg.to_string());
    }

    #[test]
    fn display_config_enabled_no_source() {
        let cfg = EncryptionConfig {
            enabled: true,
            passphrase: None,
            env_var: None,
        };
        assert_snapshot!(cfg.to_string());
    }

    #[test]
    fn display_state_encryption_wrapper() {
        let cfg = EncryptionConfig::new("my-passphrase".to_string());
        let se = StateEncryption::new_for_test(cfg).expect("create");
        assert_snapshot!(se.to_string());
    }

    // ── Decryption failure error messages ───────────────────────────────

    #[test]
    fn error_invalid_base64() {
        let err = decrypt("not-valid-base64!!!", "pass").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    #[test]
    fn error_data_too_short() {
        let short = BASE64.encode(vec![0u8; SALT_SIZE + NONCE_SIZE + 15]);
        let err = decrypt(&short, "pass").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    #[test]
    fn error_wrong_passphrase() {
        let encrypted = encrypt(b"secret data", "correct-pass").expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let err = decrypt(&encrypted_str, "wrong-pass").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    #[test]
    fn error_corrupted_ciphertext() {
        let encrypted = encrypt(b"data", "pass").expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let mut raw = BASE64.decode(&encrypted_str).expect("base64");
        raw[V2_BODY_OFFSET + 1] ^= 0xFF;
        let corrupted = BASE64.encode(&raw);
        let err = decrypt(&corrupted, "pass").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    #[test]
    fn error_empty_input() {
        let err = decrypt("", "pass").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    // ── Snapshot: error types for tampered regions ──────────────────────

    #[test]
    fn error_corrupted_salt_message() {
        let encrypted = encrypt(b"snapshot salt", "pass").expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let mut raw = BASE64.decode(&encrypted_str).expect("base64");
        raw[0] ^= 0xFF;
        let corrupted = BASE64.encode(&raw);
        let err = decrypt(&corrupted, "pass").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    #[test]
    fn error_corrupted_nonce_message() {
        let encrypted = encrypt(b"snapshot nonce", "pass").expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let mut raw = BASE64.decode(&encrypted_str).expect("base64");
        raw[V2_NONCE_OFFSET] ^= 0xFF;
        let corrupted = BASE64.encode(&raw);
        let err = decrypt(&corrupted, "pass").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    #[test]
    fn error_corrupted_auth_tag_message() {
        let encrypted = encrypt(b"snapshot tag", "pass").expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let mut raw = BASE64.decode(&encrypted_str).expect("base64");
        let last = raw.len() - 1;
        raw[last] ^= 0xFF;
        let corrupted = BASE64.encode(&raw);
        let err = decrypt(&corrupted, "pass").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    // ── Snapshot: key generation output format ──────────────────────────

    #[test]
    fn snapshot_derive_key_output_format() {
        let key = derive_key("test-passphrase", &[0u8; SALT_SIZE], PBKDF2_ITERATIONS);
        // Snapshot the hex-encoded key to verify deterministic output format
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_snapshot!(hex);
    }

    #[test]
    fn snapshot_derive_key_length() {
        let key = derive_key("any-passphrase", &[42u8; SALT_SIZE], PBKDF2_ITERATIONS);
        assert_debug_snapshot!(key.len());
    }

    // ── Snapshot: EncryptionConfig Debug output ─────────────────────────

    #[test]
    fn snapshot_encryption_config_debug_default() {
        let cfg = EncryptionConfig::default();
        assert_debug_snapshot!(cfg);
    }

    #[test]
    fn snapshot_encryption_config_debug_with_passphrase() {
        let cfg = EncryptionConfig::new("debug-pass".to_string());
        assert_debug_snapshot!(cfg);
    }

    #[test]
    fn snapshot_encryption_config_debug_from_env() {
        let cfg = EncryptionConfig::from_env("MY_SECRET_VAR".to_string());
        assert_debug_snapshot!(cfg);
    }

    // ── Snapshot: encrypted output structure ─────────────────────────────

    #[test]
    fn snapshot_encrypted_data_component_sizes() {
        let plaintext = b"snapshot-structure-test";
        let encrypted = encrypt(plaintext, "snap-pass").expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let raw = BASE64.decode(&encrypted_str).expect("base64");

        let info = format!(
            "header_bytes={}, salt_bytes={}, nonce_bytes={}, ciphertext_plus_tag_bytes={}, plaintext_len={}, overhead={}",
            HEADER_SIZE,
            SALT_SIZE,
            NONCE_SIZE,
            raw.len() - V2_BODY_OFFSET,
            plaintext.len(),
            raw.len() - plaintext.len(),
        );
        assert_snapshot!(info);
    }

    #[test]
    fn snapshot_derive_key_alternate_passphrase() {
        let key = derive_key(
            "alternate-passphrase-for-snapshot",
            &[0xAB; SALT_SIZE],
            PBKDF2_ITERATIONS,
        );
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_snapshot!(hex);
    }

    #[test]
    fn snapshot_is_encrypted_results() {
        let results = format!(
            "empty={}, json={}, short_b64={}, garbage={}",
            is_encrypted(""),
            is_encrypted(r#"{"key":"value"}"#),
            is_encrypted(&BASE64.encode(vec![0u8; 10])),
            is_encrypted("!!!not-base64!!!"),
        );
        assert_snapshot!(results);
    }

    // ── Snapshot: StateEncryption no-passphrase error ────────────────────

    #[test]
    fn snapshot_state_encryption_no_passphrase_error() {
        let config = EncryptionConfig {
            enabled: true,
            passphrase: None,
            env_var: None,
        };
        let encryption = StateEncryption::new_for_test(config).expect("create");
        let err = encryption.encrypt(b"data").unwrap_err();
        assert_snapshot!(err.to_string());
    }

    // ── Snapshot: Display with both passphrase and env_var ───────────────

    #[test]
    fn snapshot_display_config_with_both_sources() {
        let cfg = EncryptionConfig {
            enabled: true,
            passphrase: Some("inline-secret".to_string()),
            env_var: Some("SHIPPER_KEY".to_string()),
        };
        assert_snapshot!(cfg.to_string());
    }

    // ── Snapshot: mask_passphrase additional lengths ─────────────────────

    #[test]
    fn snapshot_mask_passphrase_four_chars() {
        assert_snapshot!(mask_passphrase("abcd"));
    }

    #[test]
    fn snapshot_mask_passphrase_with_spaces() {
        assert_snapshot!(mask_passphrase("a b c d"));
    }

    #[test]
    fn snapshot_mask_passphrase_with_newline() {
        assert_snapshot!(mask_passphrase("pass\nword"));
    }

    // ── Snapshot: encrypted output overhead for empty plaintext ──────────

    #[test]
    fn snapshot_encrypted_empty_plaintext_structure() {
        let encrypted = encrypt(b"", "snap-pass").expect("encrypt");
        let encrypted_str = String::from_utf8(encrypted).expect("utf8");
        let raw = BASE64.decode(&encrypted_str).expect("base64");

        let info = format!(
            "raw_len={}, header={}, salt={}, nonce={}, ciphertext_plus_tag={}, plaintext_len=0",
            raw.len(),
            HEADER_SIZE,
            SALT_SIZE,
            NONCE_SIZE,
            raw.len() - V2_BODY_OFFSET,
        );
        assert_snapshot!(info);
    }
}

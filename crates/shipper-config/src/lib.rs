#![cfg_attr(doctest, doc = include_str!("../README.md"))]

//! # Configuration
//!
//! Project-specific configuration for Shipper via `.shipper.toml`.
//!
//! This crate loads, validates, and merges configuration from three layers
//! (highest priority first):
//!
//! 1. **CLI flags** — passed via [`CliOverrides`]
//! 2. **Config file** — `.shipper.toml` in the workspace root
//! 3. **Built-in defaults** — sensible defaults for all settings
//!
//! The central type is [`ShipperConfig`], which maps 1:1 to the TOML file
//! and exposes [`ShipperConfig::build_runtime_options`] to produce the
//! final [`RuntimeOptions`] used by the engine.
//!
//! ## Sections
//!
//! | TOML section    | Rust type              | Controls                              |
//! |-----------------|------------------------|---------------------------------------|
//! | `[policy]`      | [`PolicyConfig`]       | Safety vs speed preset                |
//! | `[verify]`      | [`VerifyConfig`]       | Pre-publish compilation check         |
//! | `[readiness]`   | [`ReadinessConfig`]    | Post-publish visibility polling       |
//! | `[output]`      | [`OutputConfig`]       | Evidence capture line count           |
//! | `[lock]`        | [`LockConfig`]         | Legacy lock recovery age              |
//! | `[retry]`       | [`RetryConfig`]        | Retry strategy and backoff            |
//! | `[flags]`       | [`FlagsConfig`]        | Git-dirty, ownership, etc.            |
//! | `[parallel]`    | [`ParallelConfig`]     | Concurrent publishing                 |
//! | `[registry]`    | [`RegistryConfig`]     | Custom registry                       |
//! | `[registries]`  | [`MultiRegistryConfig`]| Multi-registry publishing             |
//! | `[rehearsal]`   | [`RehearsalConfig`]    | Alternate registry and receipt gate   |
//! | `[webhook]`     | [`WebhookConfig`]      | Publish notifications                 |
//! | `[encryption]`  | [`EncryptionConfigInner`] | Reading retained encrypted evidence |
//! | `[storage]`     | [`StorageConfigInner`] | Storage settings for library callers  |

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub use shipper_encrypt::EncryptionConfig;
pub use shipper_types::{
    ParallelConfig, PublishPolicy, ReadinessConfig, ReadinessMethod, Registry, RuntimeOptions,
    VerifyMode, deserialize_duration, serialize_duration,
};
pub use shipper_webhook::WebhookConfig;

use shipper_registry::{RegistryPolicy, ValidatedRegistry};
use shipper_retry::{PerErrorConfig, RetryPolicy, RetryStrategyType};
use shipper_types::storage::{CloudStorageConfig, StorageType};

/// Runtime-options conversion helpers (previously `shipper-config-runtime`).
pub mod runtime;

mod retry_support;
mod runtime_options;
mod toml_error;

pub use retry_support::{validate_jitter, validate_per_error_config};

/// Nested policy configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PolicyConfig {
    /// Publishing policy: safe, balanced, or fast
    #[serde(default)]
    pub mode: PublishPolicy,
}

/// Nested verify configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VerifyConfig {
    /// Verify mode: workspace, package, or none
    #[serde(default)]
    pub mode: VerifyMode,
}

/// Nested retry configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryConfig {
    /// Retry policy preset: default, aggressive, conservative, or custom
    #[serde(default)]
    pub policy: RetryPolicy,

    /// Cumulative max attempts per crate across publish and resume (used when policy is custom or as fallback)
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,

    /// Base backoff delay
    #[serde(
        deserialize_with = "deserialize_duration",
        serialize_with = "serialize_duration"
    )]
    #[serde(default = "default_base_delay")]
    pub base_delay: Duration,

    /// Cap on the calculated retry delay before jitter and registry guidance.
    #[serde(
        deserialize_with = "deserialize_duration",
        serialize_with = "serialize_duration"
    )]
    #[serde(default = "default_max_delay")]
    pub max_delay: Duration,

    /// Strategy type: immediate, exponential, linear, constant
    #[serde(default)]
    pub strategy: RetryStrategyType,

    /// Fractional variation in each retry delay, from 0.0 to 1.0 inclusive.
    #[serde(default = "default_jitter")]
    pub jitter: f64,

    /// Reserved per-error configuration. Nonempty class policies are unsupported
    /// and rejected by validation; omit this field or leave it empty.
    #[serde(default)]
    pub per_error: PerErrorConfig,
}

/// Nested output configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputConfig {
    /// Number of output lines to capture for evidence
    #[serde(default = "default_output_lines")]
    pub lines: usize,
}

/// Nested lock configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockConfig {
    /// Lock timeout duration
    #[serde(
        deserialize_with = "deserialize_duration",
        serialize_with = "serialize_duration"
    )]
    #[serde(default = "default_lock_timeout")]
    pub timeout: Duration,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            policy: RetryPolicy::Default,
            max_attempts: default_max_attempts(),
            base_delay: default_base_delay(),
            max_delay: default_max_delay(),
            strategy: RetryStrategyType::Exponential,
            jitter: 0.5,
            per_error: PerErrorConfig::default(),
        }
    }
}

fn default_jitter() -> f64 {
    0.5
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            lines: default_output_lines(),
        }
    }
}

impl Default for LockConfig {
    fn default() -> Self {
        Self {
            timeout: default_lock_timeout(),
        }
    }
}

/// Nested encryption configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EncryptionConfigInner {
    /// Enable encryption for state files
    #[serde(default)]
    pub enabled: bool,
    /// Passphrase for encryption/decryption (can also be set via SHIPPER_ENCRYPT_KEY env var)
    #[serde(default)]
    pub passphrase: Option<String>,
    /// Environment variable to read passphrase from (default: SHIPPER_ENCRYPT_KEY)
    #[serde(default)]
    pub env_key: Option<String>,
}

/// Nested storage configuration for cloud storage backends
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StorageConfigInner {
    /// Storage type: file, s3, gcs, or azure
    #[serde(default)]
    pub storage_type: StorageType,
    /// Bucket/container name
    #[serde(default)]
    pub bucket: Option<String>,
    /// Region (for S3) or project ID (for GCS)
    #[serde(default)]
    pub region: Option<String>,
    /// Base path within the bucket
    #[serde(default)]
    pub base_path: Option<String>,
    /// Custom endpoint for S3-compatible services (MinIO, DigitalOcean Spaces, etc.)
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Access key ID
    #[serde(default)]
    pub access_key_id: Option<String>,
    /// Secret access key
    #[serde(default)]
    pub secret_access_key: Option<String>,
}

impl StorageConfigInner {
    /// Build CloudStorageConfig from this configuration
    ///
    /// Returns None if storage is not configured (i.e., using local file storage)
    pub fn to_cloud_config(&self) -> Option<CloudStorageConfig> {
        // Only build cloud config if bucket is specified
        let bucket = self.bucket.as_ref()?;

        let mut config = CloudStorageConfig::new(self.storage_type, bucket.clone());

        if let Some(ref region) = self.region {
            config.region = Some(region.clone());
        }
        if let Some(ref base_path) = self.base_path {
            config.base_path = base_path.clone();
        }
        if let Some(ref endpoint) = self.endpoint {
            config.endpoint = Some(endpoint.clone());
        }
        if let Some(ref access_key_id) = self.access_key_id {
            config.access_key_id = Some(access_key_id.clone());
        }
        if let Some(ref secret_access_key) = self.secret_access_key {
            config.secret_access_key = Some(secret_access_key.clone());
        }

        // Check for environment variable overrides
        config.access_key_id = config
            .access_key_id
            .clone()
            .or_else(|| std::env::var("SHIPPER_STORAGE_ACCESS_KEY_ID").ok());
        config.secret_access_key = config
            .secret_access_key
            .clone()
            .or_else(|| std::env::var("SHIPPER_STORAGE_SECRET_ACCESS_KEY").ok());
        config.region = config
            .region
            .clone()
            .or_else(|| std::env::var("SHIPPER_STORAGE_REGION").ok());

        Some(config)
    }

    /// Check if cloud storage is configured
    pub fn is_configured(&self) -> bool {
        self.bucket.is_some() && self.storage_type != StorageType::File
    }
}

/// Nested flags configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FlagsConfig {
    /// Allow publishing from a dirty git working tree
    #[serde(default)]
    pub allow_dirty: bool,

    /// Skip the preflight owners query.
    #[serde(default)]
    pub skip_ownership_check: bool,

    /// Under safe policy, require a token and fail on owners query errors.
    #[serde(default)]
    pub strict_ownership: bool,
}

/// Project-specific configuration loaded from `.shipper.toml`.
///
/// This is the root deserialization target for the config file.  Each
/// field corresponds to a TOML section (e.g. `[retry]` → [`RetryConfig`]).
///
/// Use [`ShipperConfig::load_from_workspace`] to discover and parse the
/// file, then [`ShipperConfig::build_runtime_options`] to merge CLI
/// overrides and produce the final [`RuntimeOptions`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipperConfig {
    /// Schema version for the configuration file (e.g., `shipper.config.v1`)
    #[serde(default = "default_schema_version")]
    pub schema_version: String,

    /// Publish policy configuration
    #[serde(default)]
    pub policy: PolicyConfig,

    /// Verify mode configuration
    #[serde(default)]
    pub verify: VerifyConfig,

    /// Readiness check configuration
    #[serde(default)]
    pub readiness: ReadinessConfig,

    /// Output configuration
    #[serde(default)]
    pub output: OutputConfig,

    /// Lock configuration
    #[serde(default)]
    pub lock: LockConfig,

    /// Retry configuration
    #[serde(default)]
    pub retry: RetryConfig,

    /// Flags configuration
    #[serde(default)]
    pub flags: FlagsConfig,

    /// Parallel publishing configuration
    #[serde(default)]
    pub parallel: ParallelConfig,

    /// Optional custom state directory
    #[serde(default)]
    pub state_dir: Option<PathBuf>,

    /// Optional custom registry configuration (single registry)
    #[serde(default)]
    pub registry: Option<RegistryConfig>,

    /// Multiple registry configuration for multi-registry publishing
    #[serde(default)]
    pub registries: MultiRegistryConfig,

    /// Webhook configuration for publish notifications. An older template's
    /// `enabled = false` clears the file URL before CLI overrides are applied.
    #[serde(default, deserialize_with = "deserialize_webhook")]
    pub webhook: WebhookConfig,

    /// Encryption configuration for state files
    #[serde(default)]
    pub encryption: EncryptionConfigInner,

    /// Storage configuration for cloud storage backends
    #[serde(default)]
    pub storage: StorageConfigInner,

    /// Optional alternate registry and pre-publish rehearsal gate.
    #[serde(default)]
    pub rehearsal: RehearsalConfig,
}

// Older templates advertised a switch that the shared webhook contract
// doesn't have. Normalize it at the configuration boundary only. Serializing
// the result must keep delivery off, even for readers that ignore the switch.
fn deserialize_webhook<'de, D>(deserializer: D) -> Result<WebhookConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    if !deserializer.is_human_readable() {
        return WebhookConfig::deserialize(deserializer);
    }

    // A flattened WebhookConfig would lose the field location in TOML
    // errors. Decode the fields in place and reuse the contract defaults.
    fn default_timeout_secs() -> u64 {
        WebhookConfig::default().timeout_secs
    }

    #[derive(Deserialize)]
    struct Section {
        url: String,
        #[serde(default)]
        webhook_type: shipper_webhook::WebhookType,
        secret: Option<String>,
        #[serde(default = "default_timeout_secs")]
        timeout_secs: u64,
        enabled: Option<bool>,
    }

    let section = Section::deserialize(deserializer)?;
    Ok(WebhookConfig {
        url: if section.enabled == Some(false) {
            String::new()
        } else {
            section.url
        },
        webhook_type: section.webhook_type,
        secret: section.secret,
        timeout_secs: section.timeout_secs,
    })
}

/// Rehearsal registry configuration.
///
/// With a rehearsal registry selected, live publish normally requires a passing
/// receipt for the same plan and rehearsal registry. Run `shipper rehearse`
/// separately to upload to that isolated registry and produce the receipt.
///
/// # Example `.shipper.toml`
///
/// ```toml
/// [rehearsal]
/// enabled = true
/// registry = "kellnr-local"  # name must match an entry in [[registries.registries]]
/// # allow_loopback = true      # local HTTP test posture; does not enable the gate
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RehearsalConfig {
    /// Use the configured registry for the rehearsal gate. Default `false`.
    #[serde(default)]
    pub enabled: bool,

    /// Permit loopback HTTP for an explicitly configured local rehearsal or
    /// test registry without enabling the live-publish rehearsal gate.
    #[serde(default)]
    pub allow_loopback: bool,

    /// Name of the registry (declared under `[[registries.registries]]`) to use for
    /// rehearsal. Must differ from the live target registry.
    #[serde(default)]
    pub registry: Option<String>,
}

/// Registry configuration - supports both single registry and multiple registries
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryConfig {
    /// Cargo registry name (e.g., crates-io)
    pub name: String,

    /// Base URL for registry web API (e.g., <https://crates.io>)
    pub api_base: String,

    /// Base URL for the sparse index. Required for custom registries; crates.io
    /// uses its well-known sparse index when this is omitted.
    #[serde(default)]
    pub index_base: Option<String>,

    /// Retained for configuration compatibility. The CLI looks up Cargo
    /// credentials separately. Keep tokens out of the workspace file.
    #[serde(default)]
    pub token: Option<String>,

    /// Whether this is the default registry (used when publishing to all registries)
    #[serde(default)]
    pub default: bool,

    /// Permit private-network registry destinations after validation.
    #[serde(default)]
    pub allow_private: bool,
}

/// Multiple registry configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MultiRegistryConfig {
    /// List of registries to publish to
    #[serde(default)]
    pub registries: Vec<RegistryConfig>,

    /// Default registries to publish to if none specified (default: ["crates-io"])
    #[serde(default)]
    pub default_registries: Vec<String>,
}

impl MultiRegistryConfig {
    /// Get all registries, with crates-io as default if none configured
    pub fn get_registries(&self) -> Vec<RegistryConfig> {
        if self.registries.is_empty() {
            // Return default crates-io registry
            vec![crates_io_registry_config()]
        } else {
            self.registries.clone()
        }
    }

    /// Get the default registry (first one marked as default, or first one, or crates-io)
    pub fn get_default(&self) -> RegistryConfig {
        self.registries
            .iter()
            .find(|r| r.default)
            .or(self.registries.first())
            .cloned()
            .unwrap_or_else(crates_io_registry_config)
    }

    /// Find a registry by name
    pub fn find_by_name(&self, name: &str) -> Option<RegistryConfig> {
        self.registries.iter().find(|r| r.name == name).cloned()
    }
}

/// CLI flag overrides for merging with config file values.
///
/// Each `Option` field represents a flag the user may or may not have
/// passed.  `None` means "use the config-file / default value".
/// Boolean flags use OR semantics: `true` if either CLI or config enables it.
///
/// Passed to [`ShipperConfig::build_runtime_options`] to produce the
/// final [`RuntimeOptions`].
#[derive(Debug, Default)]
pub struct CliOverrides {
    pub policy: Option<PublishPolicy>,
    pub verify_mode: Option<VerifyMode>,
    pub max_attempts: Option<u32>,
    pub base_delay: Option<Duration>,
    pub max_delay: Option<Duration>,
    pub retry_strategy: Option<RetryStrategyType>,
    pub retry_jitter: Option<f64>,
    pub verify_timeout: Option<Duration>,
    pub verify_poll_interval: Option<Duration>,
    pub output_lines: Option<usize>,
    pub lock_timeout: Option<Duration>,
    pub state_dir: Option<PathBuf>,
    pub readiness_method: Option<ReadinessMethod>,
    pub readiness_timeout: Option<Duration>,
    pub readiness_poll: Option<Duration>,
    pub allow_dirty: bool,
    /// Permit loopback HTTP only for an explicitly configured local test or
    /// rehearsal registry. This never permits private-network destinations.
    pub allow_loopback: bool,
    /// Effective single registry name from the CLI, when `--registry` was set.
    /// Used to attach URL trust posture to a CLI-selected registry without
    /// changing the multi-registry execution path.
    pub registry_name: Option<String>,
    pub skip_ownership_check: bool,
    pub strict_ownership: bool,
    pub no_verify: bool,
    pub no_readiness: bool,
    pub force: bool,
    pub force_resume: bool,
    pub parallel_enabled: bool,
    pub max_concurrent: Option<usize>,
    pub per_package_timeout: Option<Duration>,
    pub webhook_url: Option<String>,
    pub webhook_secret: Option<String>,
    pub encrypt: bool,
    pub encrypt_passphrase: Option<String>,
    /// Target registries for multi-registry publishing (comma-separated list)
    pub registries: Option<Vec<String>>,
    /// Publish to all configured registries
    pub all_registries: bool,
    /// Optional package name to resume from
    pub resume_from: Option<String>,
    /// Rehearsal registry override — CLI flag `--rehearsal-registry <name>`.
    /// Sets [`RehearsalConfig::registry`] and implicitly enables rehearsal.
    /// Consumed in a follow-on PR under [#97](https://github.com/EffortlessMetrics/shipper/issues/97);
    /// this field is parsed now so the CLI/config surface is stable.
    pub rehearsal_registry: Option<String>,
    /// Skip rehearsal even if config/env enables it — CLI flag `--skip-rehearsal`.
    /// Consumed in the same follow-on PR.
    pub skip_rehearsal: bool,
    /// Crate name to smoke-install post-rehearsal (#97 PR 4) — CLI flag
    /// `--smoke-install <CRATE>`. `None` means no smoke install.
    pub rehearsal_smoke_install: Option<String>,
}

impl Default for ShipperConfig {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            policy: PolicyConfig {
                mode: PublishPolicy::default(),
            },
            verify: VerifyConfig {
                mode: VerifyMode::default(),
            },
            readiness: ReadinessConfig::default(),
            output: OutputConfig {
                lines: default_output_lines(),
            },
            lock: LockConfig {
                timeout: default_lock_timeout(),
            },
            retry: RetryConfig {
                policy: RetryPolicy::Default,
                max_attempts: default_max_attempts(),
                base_delay: default_base_delay(),
                max_delay: default_max_delay(),
                strategy: RetryStrategyType::Exponential,
                jitter: 0.5,
                per_error: PerErrorConfig::default(),
            },
            flags: FlagsConfig {
                allow_dirty: false,
                skip_ownership_check: false,
                strict_ownership: false,
            },
            parallel: ParallelConfig::default(),
            state_dir: None,
            registry: None,
            registries: MultiRegistryConfig::default(),
            webhook: WebhookConfig::default(),
            encryption: EncryptionConfigInner::default(),
            storage: StorageConfigInner::default(),
            rehearsal: RehearsalConfig::default(),
        }
    }
}

fn default_output_lines() -> usize {
    50
}

const CONFIG_SCHEMA_VERSION: &str = "shipper.config.v1";

fn default_schema_version() -> String {
    CONFIG_SCHEMA_VERSION.to_string()
}

fn default_lock_timeout() -> Duration {
    Duration::from_hours(1) // 1 hour
}

fn default_max_attempts() -> u32 {
    6
}

fn default_base_delay() -> Duration {
    Duration::from_secs(2)
}

fn default_max_delay() -> Duration {
    Duration::from_mins(2) // 2 minutes
}

impl ShipperConfig {
    /// Load configuration from workspace root by searching for .shipper.toml
    ///
    /// Returns `Ok(None)` only when the entry is absent. A broken link or
    /// unreadable file must not silently select the default registry.
    pub fn load_from_workspace(workspace_root: &Path) -> Result<Option<Self>> {
        Self::load_from_workspace_with_validation(workspace_root, true)
    }

    /// Load a workspace configuration for diagnostic reporting without
    /// applying value or registry-destination validation.
    pub fn load_from_workspace_for_diagnostics(workspace_root: &Path) -> Result<Option<Self>> {
        Self::load_from_workspace_without_value_validation(workspace_root)
    }

    /// Parse a workspace configuration without applying value or registry-
    /// destination validation.
    ///
    /// Callers must apply [`ShipperConfig::validate_with_loopback`] before
    /// using the returned configuration for execution.
    pub fn load_from_workspace_without_value_validation(
        workspace_root: &Path,
    ) -> Result<Option<Self>> {
        Self::load_from_workspace_with_validation(workspace_root, false)
    }

    fn load_from_workspace_with_validation(
        workspace_root: &Path,
        validate_values: bool,
    ) -> Result<Option<Self>> {
        let path = workspace_root.join(".shipper.toml");
        // Inspect the entry itself. The file loader follows a link only after
        // we know a configuration was supplied, so any read failure is fatal.
        match std::fs::symlink_metadata(&path) {
            Ok(_) => Self::load_from_file_with_validation(&path, validate_values).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error)
                .with_context(|| format!("Failed to inspect config file: {}", path.display())),
        }
    }

    /// Load configuration from a specific file path.
    ///
    /// TOML errors include the location when available. The diagnostic omits
    /// the source line and rejected value, which can contain credentials.
    pub fn load_from_file(path: &Path) -> Result<Self> {
        Self::load_from_file_with_validation(path, true)
    }

    /// Load configuration for diagnostic reporting without applying value or
    /// registry-destination validation.
    ///
    /// Diagnostic commands must be able to report an unsafe registry URL
    /// without using it as a trusted destination. Callers must validate the
    /// returned configuration before using it for execution.
    pub fn load_from_file_for_diagnostics(path: &Path) -> Result<Self> {
        Self::load_from_file_without_value_validation(path)
    }

    /// Parse configuration without applying value or registry-destination
    /// validation.
    ///
    /// TOML decoding and schema-version validation remain fail closed. Callers
    /// must apply [`ShipperConfig::validate_with_loopback`] before using the
    /// returned configuration for execution.
    pub fn load_from_file_without_value_validation(path: &Path) -> Result<Self> {
        Self::load_from_file_with_validation(path, false)
    }

    fn load_from_file_with_validation(path: &Path, validate_values: bool) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file: {}", path.display()))?;

        let config: ShipperConfig = toml::from_str(&content)
            .map_err(|error| toml_error::diagnostic(&content, error))
            .with_context(|| format!("Failed to parse config file: {}", path.display()))?;

        // Config decoding is not forward-compatible by default: a future
        // schema may assign different meaning to fields this binary ignores.
        if config.schema_version != CONFIG_SCHEMA_VERSION {
            bail!(
                "unsupported config schema version '{}'; expected {} in file: {}",
                config.schema_version,
                CONFIG_SCHEMA_VERSION,
                path.display()
            );
        }

        // Validate configuration values (output, retry, lock, readiness,
        // parallel, registries). Without this, an invalid config (e.g.
        // output.lines = 0) loads silently and only fails deep in the
        // publish path.
        if validate_values {
            config.validate().with_context(|| {
                format!(
                    "configuration validation failed in file: {}",
                    path.display()
                )
            })?;
        }

        Ok(config)
    }

    /// Validate the configuration
    pub fn validate(&self) -> Result<()> {
        self.validate_with_loopback(false)
    }

    /// Validate the configuration with an explicit CLI/test loopback posture.
    ///
    /// The config-file validator remains secure by default. Callers may pass
    /// `true` only when the operator explicitly supplied the loopback opt-in;
    /// private, link-local, and metadata destinations remain rejected.
    pub fn validate_with_loopback(&self, allow_loopback: bool) -> Result<()> {
        self.validate_with_rehearsal_override(allow_loopback, None)
    }

    /// Validate with the same optional rehearsal name passed to
    /// [`Self::build_runtime_options`]. A command-line name can complete an
    /// enabled policy without changing the configured registry catalog or
    /// granting any extra loopback permissions. The engine checks the
    /// effective targets after selection.
    pub fn validate_with_rehearsal_override(
        &self,
        allow_loopback: bool,
        rehearsal_override: Option<&str>,
    ) -> Result<()> {
        // Validate schema version format
        shipper_types::schema::parse_schema_version(&self.schema_version)
            .context("invalid schema_version format")?;

        validate_per_error_config(&self.retry.per_error)?;

        // Validate output_lines
        if self.output.lines == 0 {
            bail!("output.lines must be greater than 0");
        }

        // Validate max_attempts
        if self.retry.max_attempts == 0 {
            bail!("retry.max_attempts must be greater than 0");
        }

        // Validate delays
        if self.retry.base_delay.is_zero() {
            bail!("retry.base_delay must be greater than 0");
        }

        if self.retry.max_delay < self.retry.base_delay {
            bail!("retry.max_delay must be greater than or equal to retry.base_delay");
        }

        validate_jitter("retry.jitter", self.retry.jitter)?;

        // Validate lock_timeout
        if self.lock.timeout.is_zero() {
            bail!("lock.timeout must be greater than 0");
        }

        // Validate readiness config
        if self.readiness.max_total_wait.is_zero() {
            bail!("readiness.max_total_wait must be greater than 0");
        }

        if self.readiness.poll_interval.is_zero() {
            bail!("readiness.poll_interval must be greater than 0");
        }

        validate_jitter("readiness.jitter_factor", self.readiness.jitter_factor)?;

        // Validate parallel config
        if self.parallel.max_concurrent == 0 {
            bail!("parallel.max_concurrent must be greater than 0");
        }

        if self.parallel.per_package_timeout.is_zero() {
            bail!("parallel.per_package_timeout must be greater than 0");
        }

        if self.rehearsal.enabled
            && self
                .rehearsal
                .registry
                .as_deref()
                .or(rehearsal_override)
                .is_none_or(|s| s.trim().is_empty())
        {
            bail!(
                "rehearsal.registry is required when rehearsal.enabled is true. Name the separate staging registry"
            );
        }
        if let Some(rehearsal_name) = self.rehearsal.registry.as_deref() {
            let conflicts_with_live = if let Some(registry) = self.registry.as_ref() {
                registry.name == rehearsal_name
            } else if !self.registries.default_registries.is_empty() {
                self.registries
                    .default_registries
                    .iter()
                    .any(|name| name == rehearsal_name)
            } else if let Some(registry) = self
                .registries
                .registries
                .iter()
                .find(|registry| registry.default)
                .or_else(|| self.registries.registries.first())
            {
                registry.name == rehearsal_name
            } else {
                rehearsal_name == "crates-io"
            };

            if self.rehearsal.enabled && conflicts_with_live {
                bail!(
                    "rehearsal registry '{rehearsal_name}' must differ from the live target registry"
                );
            }
        }

        // Validate registry if present
        if let Some(ref registry) = self.registry {
            if registry.name.is_empty() {
                bail!("registry.name cannot be empty");
            }
            if registry.api_base.is_empty() {
                bail!("registry.api_base cannot be empty");
            }
            validate_registry_destination(
                registry,
                allow_loopback
                    || ((self.rehearsal.enabled || self.rehearsal.allow_loopback)
                        && self.rehearsal.registry.as_deref() == Some(registry.name.as_str())),
            )?;
        }

        // Validate multiple registries if present
        let mut registry_names = HashSet::new();
        for reg in &self.registries.registries {
            if reg.name.is_empty() {
                bail!("registries[].name cannot be empty");
            }
            if !registry_names.insert(reg.name.as_str()) {
                bail!("duplicate registry name '{}'", reg.name);
            }
            if reg.api_base.is_empty() {
                bail!("registries[].api_base cannot be empty");
            }
            validate_registry_destination(
                reg,
                allow_loopback
                    || ((self.rehearsal.enabled || self.rehearsal.allow_loopback)
                        && self.rehearsal.registry.as_deref() == Some(reg.name.as_str())),
            )?;
        }

        // Ensure only one default registry
        let default_count = self
            .registries
            .registries
            .iter()
            .filter(|r| r.default)
            .count();
        if default_count > 1 {
            bail!("only one registry can be marked as default");
        }

        validate_rehearsal_registry_authorities(self, allow_loopback)?;

        Ok(())
    }

    /// Build `RuntimeOptions` by merging CLI overrides with validated config.
    ///
    /// Call [`Self::validate`] first when constructing or decoding a config
    /// directly. This infallible merge does not check incomplete policies.
    ///
    /// For `Option` fields: CLI value takes precedence; falls back to config.
    /// For `bool` flags: `true` if either CLI or config enables it (OR).
    pub fn build_runtime_options(&self, cli: CliOverrides) -> RuntimeOptions {
        runtime_options::build(self, cli)
    }

    /// Generate a default configuration file content as TOML string
    pub fn default_toml_template() -> String {
        r#"# Shipper configuration file
# Save as .shipper.toml in the workspace root. Check edits with shipper config validate.
schema_version = "shipper.config.v1"
# Set state_dir here, before the first table. Relative paths use the workspace root.
# state_dir = ".shipper"

[policy]
# The safe policy honors the checks below. Set strict ownership separately in [flags].
# The balanced policy skips the owners query. The fast policy also skips dry runs and readiness.
mode = "safe"

[verify]
# Use "workspace" for one preflight dry run, "package" for one per crate or "none" to skip.
mode = "workspace"

[readiness]
# Enable readiness checks (wait for registry visibility after publish)
enabled = true
# With "both", either API or index can confirm a version. Both must confirm absence.
method = "api"
# Initial delay before first poll
initial_delay = "1s"
# Cap on the poll interval before jitter
max_delay = "60s"
# Maximum total time to wait for visibility
max_total_wait = "5m"
# Base poll interval
poll_interval = "2s"
# Choose 0.0 through 1.0. A factor of 0.5 varies the interval by up to 50% either way.
jitter_factor = 0.5

[output]
# Number of output lines to capture for evidence
lines = 50

[lock]
# Minimum age for confirmed abandoned legacy lock recovery
timeout = "1h"

[retry]
# Choose a preset (default, aggressive, conservative) or "custom".
# Set policy = "custom" before editing the five settings below. Presets override them.
policy = "default"
# Total attempts per crate across publish and resume, including the first attempt.
max_attempts = 6
# Base backoff delay
base_delay = "2s"
# Cap on the retry delay before jitter and registry guidance
max_delay = "2m"
# Strategy type: immediate, exponential, linear, constant
strategy = "exponential"
# Choose 0.0 through 1.0. A factor of 0.5 varies the delay by up to 50% either way.
jitter = 0.5

# Per-error retry policies are unsupported. Configure the global policy above.

[flags]
# Allow publishing from a dirty git working tree (not recommended)
allow_dirty = false
# Skip the owners query. A successful query cannot prove permission to publish.
skip_ownership_check = false
# With safe policy, require a token and fail preflight on owners query errors.
strict_ownership = false

[parallel]
# Enable parallel publishing (default: false for sequential)
enabled = false
# Maximum number of concurrent publish operations (default: 4)
max_concurrent = 4
# Cargo publish timeout per package in sequential and parallel mode.
per_package_timeout = "30m"

## Optional live registry. Use Cargo credentials and keep tokens out of this file.
# [registry]
# name = "crates-io"
# api_base = "https://crates.io"
# index_base = "https://index.crates.io"
# allow_private = false  # opt in only for an explicitly trusted private registry

## Optional rehearsal. Uncomment the live [registry] above and both tables below.
## Use an isolated registry also configured in Cargo. Replace the example URLs.
## Set enabled = true to require a passing receipt. Run shipper rehearse separately.
# [[registries.registries]]
# name = "staging"
# api_base = "https://staging.example.org"
# index_base = "https://staging.example.org/index"

# [rehearsal]
# enabled = false
# registry = "staging"

## Optional notifications. A nonblank URL enables delivery. Leave it empty to disable.
## Use Generic, Slack or Discord. Keep private URLs and signing secrets out of Git.
# [webhook]
# url = ""
# webhook_type = "Generic"
# timeout_secs = 30
"#
        .to_string()
    }
}

fn validated_registry_destination(
    registry: &RegistryConfig,
    allow_loopback: bool,
) -> Result<ValidatedRegistry> {
    let identity = Registry {
        name: registry.name.clone(),
        api_base: registry.api_base.clone(),
        index_base: registry.index_base.clone(),
    };
    let policy = RegistryPolicy::secure()
        .with_private(registry.allow_private)
        .with_loopback(allow_loopback);
    ValidatedRegistry::new(identity, policy)
        .with_context(|| format!("invalid registry '{}' destination", registry.name))
}

fn validate_registry_destination(registry: &RegistryConfig, allow_loopback: bool) -> Result<()> {
    validated_registry_destination(registry, allow_loopback).map(|_| ())
}

fn validate_rehearsal_registry_authorities(
    config: &ShipperConfig,
    allow_loopback: bool,
) -> Result<()> {
    if !config.rehearsal.enabled {
        return Ok(());
    }
    let Some(rehearsal_name) = config.rehearsal.registry.as_deref() else {
        return Ok(());
    };
    let Some(rehearsal_config) = configured_registry(config, rehearsal_name) else {
        // Static config validation is opportunistic. The engine resolves the
        // effective CLI/runtime catalog and rejects a missing entry before any
        // rehearsal side effect.
        return Ok(());
    };
    let rehearsal = validated_registry_destination(
        &rehearsal_config,
        allow_loopback || config.rehearsal.enabled || config.rehearsal.allow_loopback,
    )?;

    for live_config in configured_live_registries(config) {
        let live_allow_loopback = allow_loopback
            || ((config.rehearsal.enabled || config.rehearsal.allow_loopback)
                && config.rehearsal.registry.as_deref() == Some(live_config.name.as_str()));
        let live = validated_registry_destination(&live_config, live_allow_loopback)?;
        rehearsal.ensure_rehearsal_isolated_from(&live)?;
    }

    Ok(())
}

fn configured_registry(config: &ShipperConfig, name: &str) -> Option<RegistryConfig> {
    config
        .registry
        .as_ref()
        .filter(|registry| registry.name == name)
        .cloned()
        .or_else(|| config.registries.find_by_name(name))
        .or_else(|| (name == "crates-io").then(crates_io_registry_config))
}

fn configured_live_registries(config: &ShipperConfig) -> Vec<RegistryConfig> {
    if let Some(registry) = config.registry.as_ref() {
        return vec![registry.clone()];
    }
    if !config.registries.default_registries.is_empty() {
        return config
            .registries
            .default_registries
            .iter()
            .filter_map(|name| configured_registry(config, name))
            .collect();
    }
    vec![config.registries.get_default()]
}

fn crates_io_registry_config() -> RegistryConfig {
    RegistryConfig {
        name: "crates-io".to_string(),
        api_base: "https://crates.io".to_string(),
        index_base: Some("https://index.crates.io".to_string()),
        token: None,
        default: true,
        allow_private: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = ShipperConfig::default();
        assert_eq!(config.policy.mode, PublishPolicy::Safe);
        assert_eq!(config.verify.mode, VerifyMode::Workspace);
        assert_eq!(config.output.lines, 50);
        assert_eq!(config.retry.max_attempts, 6);
        assert!(!config.flags.allow_dirty);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn parsed_retry_defaults_to_half_jitter() {
        let config: ShipperConfig =
            toml::from_str("[retry]\nmax_attempts = 6\n").expect("retry table must parse");

        assert_eq!(config.retry.jitter, 0.5);
    }

    #[test]
    fn test_validate_invalid_output_lines() {
        let mut config = ShipperConfig::default();
        config.output.lines = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_validate_invalid_max_attempts() {
        let mut config = ShipperConfig::default();
        config.retry.max_attempts = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_validate_invalid_delays() {
        let mut config = ShipperConfig::default();
        config.retry.base_delay = Duration::ZERO;
        assert!(config.validate().is_err());

        config.retry.base_delay = Duration::from_secs(1);
        config.retry.max_delay = Duration::from_millis(500);
        assert!(config.validate().is_err());
    }

    #[test]
    fn retry_max_delay_may_equal_base_delay() {
        let mut config = ShipperConfig::default();
        config.retry.base_delay = Duration::from_secs(3);
        config.retry.max_delay = config.retry.base_delay;

        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_validate_invalid_jitter_factor() {
        let mut config = ShipperConfig::default();
        config.readiness.jitter_factor = 1.5;
        assert!(config.validate().is_err());

        config.readiness.jitter_factor = -0.1;
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_validate_invalid_registry() {
        let mut config = ShipperConfig {
            schema_version: default_schema_version(),
            registry: Some(RegistryConfig {
                name: String::new(),
                api_base: "https://crates.io".to_string(),
                index_base: None,
                token: None,
                default: false,
                allow_private: false,
            }),
            ..Default::default()
        };
        assert!(config.validate().is_err());

        config.registry = Some(RegistryConfig {
            name: "crates-io".to_string(),
            api_base: String::new(),
            index_base: None,
            token: None,
            default: false,
            allow_private: false,
        });
        assert!(config.validate().is_err());
    }

    #[test]
    fn registry_validation_requires_explicit_private_and_index_policy() {
        let mut config = ShipperConfig {
            registries: MultiRegistryConfig {
                registries: vec![RegistryConfig {
                    name: "private".to_string(),
                    api_base: "https://10.0.0.5".to_string(),
                    index_base: Some("https://10.0.0.5".to_string()),
                    token: None,
                    default: false,
                    allow_private: false,
                }],
                default_registries: vec![],
            },
            ..ShipperConfig::default()
        };
        assert!(config.validate().is_err());

        config.registries.registries[0].allow_private = true;
        assert!(config.validate().is_ok());

        config.registries.registries[0].index_base = None;
        assert!(config.validate().is_err());
    }

    #[test]
    fn loopback_registry_requires_rehearsal_posture() {
        let mut config = ShipperConfig {
            registries: MultiRegistryConfig {
                registries: vec![
                    RegistryConfig {
                        name: "crates-io".to_string(),
                        api_base: "https://crates.io".to_string(),
                        index_base: Some("https://index.crates.io".to_string()),
                        token: None,
                        default: true,
                        allow_private: false,
                    },
                    RegistryConfig {
                        name: "local".to_string(),
                        api_base: "http://127.0.0.1:8080".to_string(),
                        index_base: Some("http://127.0.0.1:8080".to_string()),
                        token: None,
                        default: false,
                        allow_private: false,
                    },
                ],
                default_registries: vec![],
            },
            ..ShipperConfig::default()
        };
        assert!(config.validate().is_err());

        config.rehearsal.allow_loopback = true;
        config.rehearsal.registry = Some("local".to_string());
        assert!(config.validate().is_ok());

        config.rehearsal.allow_loopback = false;
        config.rehearsal.registry = None;
        assert!(config.validate_with_loopback(true).is_ok());
    }

    #[test]
    fn loopback_only_posture_does_not_conflict_with_live_target() {
        let mut config = ShipperConfig {
            registry: Some(RegistryConfig {
                name: "crates-io".to_string(),
                api_base: "https://crates.io".to_string(),
                index_base: Some("https://index.crates.io".to_string()),
                token: None,
                default: true,
                allow_private: false,
            }),
            ..ShipperConfig::default()
        };
        config.rehearsal.allow_loopback = true;
        config.rehearsal.registry = Some("crates-io".to_string());

        assert!(config.validate().is_ok());

        config.rehearsal.enabled = true;
        let err = config
            .validate()
            .expect_err("enabled rehearsal must not target live registry");
        assert!(err.to_string().contains("must differ"));
    }

    #[test]
    fn rehearsal_live_target_conflicts_cover_each_resolution_route() {
        let registry = |name: &str, default: bool| RegistryConfig {
            name: name.to_string(),
            api_base: format!("https://{name}.example/api"),
            index_base: Some(format!("https://{name}.example/index")),
            token: None,
            default,
            allow_private: false,
        };

        let mut legacy = ShipperConfig {
            registry: Some(registry("live", true)),
            ..ShipperConfig::default()
        };
        legacy.rehearsal.enabled = true;
        legacy.rehearsal.registry = Some("live".to_string());
        assert!(legacy.validate().is_err());
        legacy.rehearsal.registry = Some("rehearsal".to_string());
        assert!(legacy.validate().is_ok());

        let mut configured = ShipperConfig {
            registries: MultiRegistryConfig {
                registries: vec![registry("first", false), registry("chosen", true)],
                default_registries: vec!["published".to_string()],
            },
            ..ShipperConfig::default()
        };
        configured.rehearsal.enabled = true;
        configured.rehearsal.registry = Some("published".to_string());
        assert!(configured.validate().is_err());

        configured.registries.default_registries.clear();
        configured.rehearsal.registry = Some("chosen".to_string());
        assert!(configured.validate().is_err());

        configured.registries.registries[1].default = false;
        configured.rehearsal.registry = Some("first".to_string());
        assert!(configured.validate().is_err());

        let mut crates_io = ShipperConfig::default();
        crates_io.rehearsal.enabled = true;
        crates_io.rehearsal.registry = Some("crates-io".to_string());
        assert!(crates_io.validate().is_err());
        crates_io.rehearsal.enabled = false;
        assert!(crates_io.validate().is_ok());
    }

    #[test]
    fn rehearsal_authority_validation_rejects_aliases_and_same_name_different_endpoint() {
        let registry = |name: &str, api: &str, index: &str, default: bool| RegistryConfig {
            name: name.to_string(),
            api_base: api.to_string(),
            index_base: Some(index.to_string()),
            token: None,
            default,
            allow_private: false,
        };
        let live = registry(
            "live",
            "https://registry.example/api",
            "https://index.registry.example/index",
            true,
        );
        let mut config = ShipperConfig {
            registries: MultiRegistryConfig {
                registries: vec![
                    live.clone(),
                    registry(
                        "alias",
                        "https://registry.example/other-path",
                        "https://index.registry.example/other-path",
                        false,
                    ),
                ],
                default_registries: vec![],
            },
            ..ShipperConfig::default()
        };
        config.rehearsal.enabled = true;
        config.rehearsal.registry = Some("alias".to_string());
        let error = config
            .validate()
            .expect_err("different-name authority alias must fail");
        assert!(error.to_string().contains("authority overlaps"));

        let mut same_name = ShipperConfig {
            registry: Some(live),
            registries: MultiRegistryConfig {
                registries: vec![registry(
                    "live",
                    "https://rehearsal.example/api",
                    "https://index.rehearsal.example/index",
                    false,
                )],
                default_registries: vec![],
            },
            ..ShipperConfig::default()
        };
        same_name.rehearsal.enabled = true;
        same_name.rehearsal.registry = Some("live".to_string());
        let error = same_name
            .validate()
            .expect_err("same name must fail even with different endpoints");
        assert!(error.to_string().contains("must differ"));
    }

    #[test]
    fn rehearsal_authority_validation_rejects_crates_io_alias_and_accepts_distinct_loopback() {
        let mut config = ShipperConfig {
            registries: MultiRegistryConfig {
                registries: vec![RegistryConfig {
                    name: "public-alias".to_string(),
                    api_base: "https://rehearsal.crates.io:444/api".to_string(),
                    index_base: Some("https://index.rehearsal.crates.io:444/index".to_string()),
                    token: None,
                    default: false,
                    allow_private: false,
                }],
                default_registries: vec!["crates-io".to_string()],
            },
            ..ShipperConfig::default()
        };
        config.rehearsal.enabled = true;
        config.rehearsal.registry = Some("public-alias".to_string());
        let error = config
            .validate()
            .expect_err("crates.io family alias must fail");
        assert!(error.to_string().contains("crates.io family"));

        config.registries.registries[0] = RegistryConfig {
            name: "rehearsal".to_string(),
            api_base: "http://127.0.0.1:18081/api".to_string(),
            index_base: Some("http://127.0.0.1:18081/index".to_string()),
            token: None,
            default: false,
            allow_private: false,
        };
        config.rehearsal.registry = Some("rehearsal".to_string());
        config.rehearsal.allow_loopback = true;
        let result = config.validate();
        assert!(result.is_ok(), "distinct loopback authority: {result:?}");
    }

    #[test]
    fn rehearsal_authority_validation_does_not_invent_missing_catalog_identity() {
        let mut config = ShipperConfig::default();
        config.rehearsal.enabled = true;
        config.rehearsal.registry = Some("missing".to_string());

        assert!(
            config.validate().is_ok(),
            "effective runtime resolution owns a missing rehearsal catalog entry"
        );
    }

    #[test]
    fn loopback_validation_requires_matching_rehearsal_posture() {
        let local = RegistryConfig {
            name: "local".to_string(),
            api_base: "http://127.0.0.1:8080".to_string(),
            index_base: Some("http://127.0.0.1:8080/index".to_string()),
            token: None,
            default: false,
            allow_private: false,
        };
        let mut single = ShipperConfig {
            registry: Some(local.clone()),
            ..ShipperConfig::default()
        };
        single.rehearsal.allow_loopback = true;
        single.rehearsal.registry = Some("local".to_string());
        assert!(single.validate().is_ok());
        single.rehearsal.registry = Some("other".to_string());
        assert!(single.validate().is_err());

        let mut multiple = ShipperConfig {
            registries: MultiRegistryConfig {
                registries: vec![
                    RegistryConfig {
                        name: "live".to_string(),
                        api_base: "https://live.example/api".to_string(),
                        index_base: Some("https://live.example/index".to_string()),
                        token: None,
                        default: true,
                        allow_private: false,
                    },
                    local,
                ],
                default_registries: vec![],
            },
            ..ShipperConfig::default()
        };
        multiple.rehearsal.enabled = true;
        multiple.rehearsal.registry = Some("local".to_string());
        let result = multiple.validate();
        assert!(result.is_ok(), "{result:?}");
        multiple.rehearsal.registry = Some("other".to_string());
        assert!(multiple.validate().is_err());
    }

    #[test]
    fn registry_index_must_remain_in_the_configured_trust_domain() {
        let mut config = ShipperConfig {
            registry: Some(RegistryConfig {
                name: "crates-io".to_string(),
                api_base: "https://crates.io".to_string(),
                index_base: Some("https://evil.example".to_string()),
                token: None,
                default: true,
                allow_private: false,
            }),
            ..ShipperConfig::default()
        };
        assert!(config.validate().is_err());

        config
            .registry
            .as_mut()
            .expect("registry configured")
            .index_base = Some("https://index.crates.io".to_string());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_parse_toml_config() {
        let toml = r#"
[policy]
mode = "fast"

[verify]
mode = "none"

[readiness]
enabled = false
method = "api"
initial_delay = "1s"
max_delay = "60s"
max_total_wait = "5m"
poll_interval = "2s"
jitter_factor = 0.5

[output]
lines = 100

[lock]
timeout = "30m"

[retry]
max_attempts = 3
base_delay = "1s"
max_delay = "30s"

[flags]
allow_dirty = true
skip_ownership_check = true
"#;

        let config: ShipperConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.policy.mode, PublishPolicy::Fast);
        assert_eq!(config.verify.mode, VerifyMode::None);
        assert!(!config.readiness.enabled);
        assert_eq!(config.output.lines, 100);
        assert_eq!(config.lock.timeout, Duration::from_mins(30));
        assert_eq!(config.retry.max_attempts, 3);
        assert!(config.flags.allow_dirty);
        assert!(config.flags.skip_ownership_check);
    }

    #[test]
    fn test_parse_toml_with_registry() {
        let toml = r#"
[registry]
name = "my-registry"
api_base = "https://my-registry.example.com"
index_base = "https://index.my-registry.example.com"
"#;

        let config: ShipperConfig = toml::from_str(toml).unwrap();
        assert!(config.registry.is_some());
        let registry = config.registry.unwrap();
        assert_eq!(registry.name, "my-registry");
        assert_eq!(registry.api_base, "https://my-registry.example.com");
        assert_eq!(
            registry.index_base.as_deref(),
            Some("https://index.my-registry.example.com")
        );
    }

    // ---- #97 rehearsal registry config plumbing ----

    #[test]
    fn rehearsal_defaults_are_disabled_and_empty() {
        // An empty TOML document should produce a disabled rehearsal config.
        let config: ShipperConfig = toml::from_str("").unwrap();
        assert!(
            !config.rehearsal.enabled,
            "rehearsal should default to disabled (opt-in until phase-2 execution lands)"
        );
        assert!(
            config.rehearsal.registry.is_none(),
            "rehearsal registry default is None"
        );
        assert!(!config.rehearsal.allow_loopback);
    }

    #[test]
    fn rehearsal_section_parses_enabled_with_registry_name() {
        let toml = r#"
[rehearsal]
enabled = true
registry = "kellnr-local"
"#;
        let config: ShipperConfig = toml::from_str(toml).unwrap();
        assert!(config.rehearsal.enabled);
        assert_eq!(
            config.rehearsal.registry.as_deref(),
            Some("kellnr-local"),
            "rehearsal.registry should parse the named registry reference"
        );
    }

    #[test]
    fn rehearsal_section_partial_parses_with_field_defaults() {
        // Partial input can be decoded for diagnostics or a CLI override.
        // It must never validate as an execution policy without a name.
        let toml = r#"
[rehearsal]
enabled = true
"#;
        let mut config: ShipperConfig = toml::from_str(toml).unwrap();
        assert!(config.rehearsal.enabled);
        assert!(config.rehearsal.registry.is_none());
        for name in [None, Some(""), Some("  ")] {
            config.rehearsal.registry = name.map(str::to_owned);
            let error = config.validate().unwrap_err();
            assert!(error.to_string().contains("rehearsal.registry"));
        }
    }

    #[test]
    fn rehearsal_cli_overrides_default_to_empty() {
        // CliOverrides uses Default; rehearsal fields should be None/false by default.
        let overrides = CliOverrides::default();
        assert!(overrides.rehearsal_registry.is_none());
        assert!(!overrides.skip_rehearsal);
    }

    #[test]
    fn test_parse_toml_with_parallel() {
        let toml = r#"
[parallel]
enabled = true
max_concurrent = 8
per_package_timeout = "1h"
"#;

        let config: ShipperConfig = toml::from_str(toml).unwrap();
        assert!(config.parallel.enabled);
        assert_eq!(config.parallel.max_concurrent, 8);
        assert_eq!(config.parallel.per_package_timeout, Duration::from_hours(1));
    }

    #[test]
    fn test_parse_toml_with_partial_readiness_uses_defaults() {
        let toml = r#"
[readiness]
method = "both"
"#;

        let config: ShipperConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.readiness.method, ReadinessMethod::Both);
        assert!(config.readiness.enabled);
        assert_eq!(config.readiness.initial_delay, Duration::from_secs(1));
        assert_eq!(config.readiness.max_delay, Duration::from_mins(1));
        assert_eq!(config.readiness.max_total_wait, Duration::from_mins(5));
        assert_eq!(config.readiness.poll_interval, Duration::from_secs(2));
        assert_eq!(config.readiness.jitter_factor, 0.5);
    }

    #[test]
    fn test_parse_toml_with_partial_parallel_uses_defaults() {
        let toml = r#"
[parallel]
enabled = true
"#;

        let config: ShipperConfig = toml::from_str(toml).unwrap();
        assert!(config.parallel.enabled);
        assert_eq!(config.parallel.max_concurrent, 4);
        assert_eq!(config.parallel.per_package_timeout, Duration::from_mins(30));
    }

    #[test]
    fn test_parse_toml_with_partial_sections_remains_valid() {
        let toml = r#"
[readiness]
method = "both"

[parallel]
enabled = true
"#;

        let config: ShipperConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.output.lines, 50);
        assert_eq!(config.retry.max_attempts, 6);
        assert_eq!(config.lock.timeout, Duration::from_hours(1));
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_build_runtime_options_cli_overrides_config() {
        let config = ShipperConfig {
            schema_version: default_schema_version(),
            retry: RetryConfig {
                policy: RetryPolicy::Custom,
                max_attempts: 10,
                base_delay: Duration::from_secs(5),
                max_delay: Duration::from_mins(5),
                strategy: RetryStrategyType::Exponential,
                jitter: 0.5,
                per_error: PerErrorConfig::default(),
            },
            output: OutputConfig { lines: 100 },
            policy: PolicyConfig {
                mode: PublishPolicy::Balanced,
            },
            ..Default::default()
        };

        let cli = CliOverrides {
            max_attempts: Some(3),
            policy: Some(PublishPolicy::Fast),
            output_lines: Some(25),
            ..Default::default()
        };

        let opts = config.build_runtime_options(cli);
        assert_eq!(opts.max_attempts, 3, "CLI max_attempts should win");
        assert_eq!(opts.policy, PublishPolicy::Fast, "CLI policy should win");
        assert_eq!(opts.output_lines, 25, "CLI output_lines should win");
    }

    #[test]
    fn test_build_runtime_options_config_used_when_cli_none() {
        let config = ShipperConfig {
            schema_version: default_schema_version(),
            retry: RetryConfig {
                policy: RetryPolicy::Custom,
                max_attempts: 10,
                base_delay: Duration::from_secs(5),
                max_delay: Duration::from_mins(5),
                strategy: RetryStrategyType::Exponential,
                jitter: 0.5,
                per_error: PerErrorConfig::default(),
            },
            output: OutputConfig { lines: 100 },
            policy: PolicyConfig {
                mode: PublishPolicy::Balanced,
            },
            verify: VerifyConfig {
                mode: VerifyMode::Package,
            },
            lock: LockConfig {
                timeout: Duration::from_mins(30),
            },
            state_dir: Some(PathBuf::from("custom-state")),
            ..Default::default()
        };

        let cli = CliOverrides::default();

        let opts = config.build_runtime_options(cli);
        assert_eq!(opts.max_attempts, 10, "config max_attempts should apply");
        assert_eq!(opts.base_delay, Duration::from_secs(5));
        assert_eq!(opts.max_delay, Duration::from_mins(5));
        assert_eq!(opts.output_lines, 100);
        assert_eq!(opts.policy, PublishPolicy::Balanced);
        assert_eq!(opts.verify_mode, VerifyMode::Package);
        assert_eq!(opts.lock_timeout, Duration::from_mins(30));
        assert_eq!(opts.state_dir, PathBuf::from("custom-state"));
    }

    #[test]
    fn test_build_runtime_options_booleans_are_ored() {
        // Config sets allow_dirty, CLI doesn't
        let config = ShipperConfig {
            flags: FlagsConfig {
                allow_dirty: true,
                skip_ownership_check: false,
                strict_ownership: true,
            },
            ..Default::default()
        };

        let cli = CliOverrides {
            skip_ownership_check: true,
            ..Default::default()
        };

        let opts = config.build_runtime_options(cli);
        assert!(opts.allow_dirty, "config allow_dirty should apply");
        assert!(opts.skip_ownership_check, "CLI skip_ownership should apply");
        assert!(
            opts.strict_ownership,
            "config strict_ownership should apply"
        );
    }

    #[test]
    fn test_build_runtime_options_defaults_when_no_config() {
        let config = ShipperConfig::default();
        let cli = CliOverrides::default();

        let opts = config.build_runtime_options(cli);
        assert_eq!(opts.max_attempts, 6);
        assert_eq!(opts.base_delay, Duration::from_secs(2));
        assert_eq!(opts.max_delay, Duration::from_mins(2));
        assert_eq!(opts.policy, PublishPolicy::Safe);
        assert_eq!(opts.verify_mode, VerifyMode::Workspace);
        assert_eq!(opts.output_lines, 50);
        assert_eq!(opts.state_dir, PathBuf::from(".shipper"));
        assert!(!opts.allow_dirty);
        assert!(!opts.no_verify);
        assert!(opts.readiness.enabled);
    }

    #[test]
    fn test_build_runtime_options_no_readiness_disables() {
        let config = ShipperConfig::default(); // readiness.enabled = true

        let cli = CliOverrides {
            no_readiness: true,
            ..Default::default()
        };

        let opts = config.build_runtime_options(cli);
        assert!(!opts.readiness.enabled);
    }

    #[test]
    fn test_build_runtime_options_parallel_merge() {
        let config = ShipperConfig {
            parallel: ParallelConfig {
                enabled: true,
                max_concurrent: 8,
                per_package_timeout: Duration::from_hours(2),
            },
            ..Default::default()
        };

        // CLI doesn't set parallel, but config enables it
        let cli = CliOverrides::default();
        let opts = config.build_runtime_options(cli);
        assert!(opts.parallel.enabled);
        assert_eq!(opts.parallel.max_concurrent, 8);
        assert_eq!(opts.parallel.per_package_timeout, Duration::from_hours(2));

        // CLI overrides max_concurrent
        let cli2 = CliOverrides {
            max_concurrent: Some(2),
            ..Default::default()
        };
        let opts2 = config.build_runtime_options(cli2);
        assert!(opts2.parallel.enabled); // from config
        assert_eq!(opts2.parallel.max_concurrent, 2); // from CLI
    }

    mod snapshot_tests {
        use super::*;

        #[test]
        fn snapshot_default_config() {
            let config = ShipperConfig::default();
            insta::assert_yaml_snapshot!("default_config", config);
        }

        #[test]
        fn snapshot_config_all_fields_set() {
            let config = ShipperConfig {
                schema_version: "shipper.config.v1".to_string(),
                policy: PolicyConfig {
                    mode: PublishPolicy::Fast,
                },
                verify: VerifyConfig {
                    mode: VerifyMode::None,
                },
                readiness: ReadinessConfig {
                    enabled: false,
                    method: ReadinessMethod::Both,
                    initial_delay: Duration::from_secs(5),
                    max_delay: Duration::from_mins(2),
                    max_total_wait: Duration::from_mins(10),
                    poll_interval: Duration::from_secs(10),
                    jitter_factor: 0.3,
                    index_path: Some(std::path::PathBuf::from("/tmp/index")),
                    prefer_index: true,
                },
                output: OutputConfig { lines: 200 },
                lock: LockConfig {
                    timeout: Duration::from_hours(2),
                },
                retry: RetryConfig {
                    policy: RetryPolicy::Aggressive,
                    max_attempts: 10,
                    base_delay: Duration::from_millis(500),
                    max_delay: Duration::from_secs(30),
                    strategy: RetryStrategyType::Linear,
                    jitter: 0.1,
                    per_error: PerErrorConfig::default(),
                },
                flags: FlagsConfig {
                    allow_dirty: true,
                    skip_ownership_check: true,
                    strict_ownership: true,
                },
                parallel: ParallelConfig {
                    enabled: true,
                    max_concurrent: 8,
                    per_package_timeout: Duration::from_hours(1),
                },
                state_dir: Some(std::path::PathBuf::from("/custom/state")),
                registry: Some(RegistryConfig {
                    name: "my-registry".to_string(),
                    api_base: "https://my-registry.example.com".to_string(),
                    index_base: Some("https://index.my-registry.example.com".to_string()),
                    token: None,
                    default: true,
                    allow_private: false,
                }),
                registries: MultiRegistryConfig::default(),
                webhook: WebhookConfig::default(),
                encryption: EncryptionConfigInner {
                    enabled: true,
                    passphrase: None,
                    env_key: Some("MY_ENCRYPT_KEY".to_string()),
                },
                storage: StorageConfigInner {
                    storage_type: StorageType::default(),
                    bucket: Some("my-bucket".to_string()),
                    region: Some("us-east-1".to_string()),
                    base_path: Some("releases/".to_string()),
                    endpoint: None,
                    access_key_id: None,
                    secret_access_key: None,
                },
                rehearsal: RehearsalConfig::default(),
            };
            insta::assert_yaml_snapshot!("config_all_fields", config);
        }

        #[test]
        fn snapshot_validation_error_zero_output_lines() {
            let mut config = ShipperConfig::default();
            config.output.lines = 0;
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!("validation_error_zero_output_lines", err.to_string());
        }

        #[test]
        fn snapshot_validation_error_zero_max_attempts() {
            let mut config = ShipperConfig::default();
            config.retry.max_attempts = 0;
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!("validation_error_zero_max_attempts", err.to_string());
        }

        #[test]
        fn snapshot_validation_error_zero_base_delay() {
            let mut config = ShipperConfig::default();
            config.retry.base_delay = Duration::ZERO;
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!("validation_error_zero_base_delay", err.to_string());
        }

        #[test]
        fn snapshot_validation_error_max_delay_less_than_base() {
            let mut config = ShipperConfig::default();
            config.retry.base_delay = Duration::from_secs(10);
            config.retry.max_delay = Duration::from_secs(5);
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!("validation_error_max_delay_lt_base", err.to_string());
        }

        #[test]
        fn snapshot_validation_error_jitter_out_of_range() {
            let mut config = ShipperConfig::default();
            config.retry.jitter = 1.5;
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!("validation_error_jitter_out_of_range", err.to_string());
        }

        #[test]
        fn snapshot_validation_error_empty_registry_name() {
            let config = ShipperConfig {
                registry: Some(RegistryConfig {
                    name: String::new(),
                    api_base: "https://crates.io".to_string(),
                    index_base: None,
                    token: None,
                    default: false,
                    allow_private: false,
                }),
                ..ShipperConfig::default()
            };
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!("validation_error_empty_registry_name", err.to_string());
        }

        #[test]
        fn snapshot_toml_roundtrip() {
            let toml_input = r#"
schema_version = "shipper.config.v1"

[policy]
mode = "balanced"

[verify]
mode = "package"

[readiness]
enabled = true
method = "index"
initial_delay = "2s"
max_delay = "30s"
max_total_wait = "3m"
poll_interval = "5s"
jitter_factor = 0.25

[output]
lines = 75

[lock]
timeout = "45m"

[retry]
policy = "conservative"
max_attempts = 3
base_delay = "5s"
max_delay = "1m"
strategy = "linear"
jitter = 0.2

[flags]
allow_dirty = false
skip_ownership_check = false
strict_ownership = true

[parallel]
enabled = true
max_concurrent = 2
per_package_timeout = "15m"
"#;

            let parsed: ShipperConfig = toml::from_str(toml_input).unwrap();
            let re_serialized = toml::to_string_pretty(&parsed).unwrap();
            let re_parsed: ShipperConfig = toml::from_str(&re_serialized).unwrap();
            insta::assert_yaml_snapshot!("toml_roundtrip_parsed", re_parsed);
        }

        #[test]
        fn snapshot_default_toml_template() {
            let template = ShipperConfig::default_toml_template();
            insta::assert_snapshot!("default_toml_template", template);
        }

        #[test]
        fn snapshot_validation_error_zero_lock_timeout() {
            let mut config = ShipperConfig::default();
            config.lock.timeout = Duration::ZERO;
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!("validation_error_zero_lock_timeout", err.to_string());
        }

        #[test]
        fn snapshot_validation_error_zero_per_package_timeout() {
            let mut config = ShipperConfig::default();
            config.parallel.per_package_timeout = Duration::ZERO;
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!(
                "validation_error_zero_per_package_timeout",
                err.to_string()
            );
        }

        #[test]
        fn snapshot_validation_error_zero_readiness_timeout() {
            let mut config = ShipperConfig::default();
            config.readiness.max_total_wait = Duration::ZERO;
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!(
                "validation_error_zero_readiness_timeout",
                err.to_string()
            );
        }

        #[test]
        fn snapshot_validation_error_zero_readiness_poll_interval() {
            let mut config = ShipperConfig::default();
            config.readiness.poll_interval = Duration::ZERO;
            let err = config.validate().unwrap_err();
            insta::assert_yaml_snapshot!(
                "validation_error_zero_readiness_poll_interval",
                err.to_string()
            );
        }

        #[test]
        fn snapshot_merge_cli_overrides_file_values() {
            let config = ShipperConfig {
                policy: PolicyConfig {
                    mode: PublishPolicy::Safe,
                },
                retry: RetryConfig {
                    policy: RetryPolicy::Custom,
                    max_attempts: 3,
                    base_delay: Duration::from_secs(2),
                    max_delay: Duration::from_mins(1),
                    strategy: RetryStrategyType::Exponential,
                    jitter: 0.1,
                    per_error: PerErrorConfig::default(),
                },
                output: OutputConfig { lines: 50 },
                lock: LockConfig {
                    timeout: Duration::from_mins(30),
                },
                parallel: ParallelConfig {
                    enabled: false,
                    max_concurrent: 4,
                    per_package_timeout: Duration::from_mins(10),
                },
                ..ShipperConfig::default()
            };

            let cli = CliOverrides {
                policy: Some(PublishPolicy::Fast),
                max_attempts: Some(10),
                output_lines: Some(200),
                lock_timeout: Some(Duration::from_hours(2)),
                parallel_enabled: true,
                max_concurrent: Some(8),
                allow_dirty: true,
                ..CliOverrides::default()
            };

            let merged = config.build_runtime_options(cli);
            insta::assert_debug_snapshot!("merge_cli_overrides_file_values", merged);
        }
    }

    // ── error message quality snapshots ──────────────────────────────────

    mod error_message_snapshots {
        use super::*;

        #[test]
        fn snapshot_error_message_empty_registry_api_base() {
            let config = ShipperConfig {
                registry: Some(RegistryConfig {
                    name: "my-registry".to_string(),
                    api_base: String::new(),
                    index_base: None,
                    token: None,
                    default: false,
                    allow_private: false,
                }),
                ..ShipperConfig::default()
            };
            let err = config.validate().unwrap_err();
            insta::assert_snapshot!("error_msg_empty_registry_api_base", err.to_string());
        }

        #[test]
        fn snapshot_error_message_negative_jitter() {
            let mut config = ShipperConfig::default();
            config.retry.jitter = -0.1;
            let err = config.validate().unwrap_err();
            insta::assert_snapshot!("error_msg_negative_jitter", err.to_string());
        }

        #[test]
        fn snapshot_error_message_readiness_jitter_out_of_range() {
            let mut config = ShipperConfig::default();
            config.readiness.jitter_factor = 2.0;
            let err = config.validate().unwrap_err();
            insta::assert_snapshot!("error_msg_readiness_jitter_out_of_range", err.to_string());
        }

        #[test]
        fn snapshot_error_message_zero_max_concurrent() {
            let mut config = ShipperConfig::default();
            config.parallel.max_concurrent = 0;
            let err = config.validate().unwrap_err();
            insta::assert_snapshot!("error_msg_zero_max_concurrent", err.to_string());
        }

        #[test]
        fn snapshot_error_message_registries_empty_name() {
            let config = ShipperConfig {
                registries: MultiRegistryConfig {
                    registries: vec![RegistryConfig {
                        name: String::new(),
                        api_base: "https://example.com".to_string(),
                        index_base: None,
                        token: None,
                        default: false,
                        allow_private: false,
                    }],
                    default_registries: vec![],
                },
                ..ShipperConfig::default()
            };
            let err = config.validate().unwrap_err();
            insta::assert_snapshot!("error_msg_registries_empty_name", err.to_string());
        }

        #[test]
        fn snapshot_error_message_registries_empty_api_base() {
            let config = ShipperConfig {
                registries: MultiRegistryConfig {
                    registries: vec![RegistryConfig {
                        name: "my-reg".to_string(),
                        api_base: String::new(),
                        index_base: None,
                        token: None,
                        default: false,
                        allow_private: false,
                    }],
                    default_registries: vec![],
                },
                ..ShipperConfig::default()
            };
            let err = config.validate().unwrap_err();
            insta::assert_snapshot!("error_msg_registries_empty_api_base", err.to_string());
        }

        #[test]
        fn snapshot_error_message_multiple_default_registries() {
            let config = ShipperConfig {
                registries: MultiRegistryConfig {
                    registries: vec![
                        RegistryConfig {
                            name: "reg-a".to_string(),
                            api_base: "https://a.example.com".to_string(),
                            index_base: Some("https://index.a.example.com".to_string()),
                            token: None,
                            default: true,
                            allow_private: false,
                        },
                        RegistryConfig {
                            name: "reg-b".to_string(),
                            api_base: "https://b.example.com".to_string(),
                            index_base: Some("https://index.b.example.com".to_string()),
                            token: None,
                            default: true,
                            allow_private: false,
                        },
                    ],
                    default_registries: vec![],
                },
                ..ShipperConfig::default()
            };
            let err = config.validate().unwrap_err();
            insta::assert_snapshot!("error_msg_multiple_default_registries", err.to_string());
        }
    }

    #[cfg(test)]
    mod proptests {
        use super::*;
        use proptest::prelude::*;

        fn arb_policy() -> impl Strategy<Value = PublishPolicy> {
            prop_oneof![
                Just(PublishPolicy::Safe),
                Just(PublishPolicy::Balanced),
                Just(PublishPolicy::Fast),
            ]
        }

        fn arb_verify_mode() -> impl Strategy<Value = VerifyMode> {
            prop_oneof![
                Just(VerifyMode::Workspace),
                Just(VerifyMode::Package),
                Just(VerifyMode::None),
            ]
        }

        fn arb_retry_policy() -> impl Strategy<Value = RetryPolicy> {
            prop_oneof![
                Just(RetryPolicy::Default),
                Just(RetryPolicy::Aggressive),
                Just(RetryPolicy::Conservative),
                Just(RetryPolicy::Custom),
            ]
        }

        fn arb_retry_strategy() -> impl Strategy<Value = RetryStrategyType> {
            prop_oneof![
                Just(RetryStrategyType::Immediate),
                Just(RetryStrategyType::Exponential),
                Just(RetryStrategyType::Linear),
                Just(RetryStrategyType::Constant),
            ]
        }

        fn arb_readiness_method() -> impl Strategy<Value = ReadinessMethod> {
            prop_oneof![
                Just(ReadinessMethod::Api),
                Just(ReadinessMethod::Index),
                Just(ReadinessMethod::Both),
            ]
        }

        /// Generate a valid `ShipperConfig` that always passes `validate()`.
        fn arb_valid_config() -> impl Strategy<Value = ShipperConfig> {
            let enums = (
                arb_policy(),
                arb_verify_mode(),
                arb_retry_policy(),
                arb_retry_strategy(),
                arb_readiness_method(),
            );
            let retry_nums = (
                1u32..100,    // max_attempts
                1u64..3600,   // base_delay secs
                0u64..3600,   // extra secs added to base for max_delay
                0.0f64..=1.0, // jitter
            );
            let config_nums = (
                1usize..500, // output lines
                1u64..7200,  // lock_timeout secs
                1usize..32,  // max_concurrent
                1u64..7200,  // per_package_timeout secs
            );
            let booleans = (
                any::<bool>(), // allow_dirty
                any::<bool>(), // skip_ownership
                any::<bool>(), // strict_ownership
                any::<bool>(), // readiness enabled
                any::<bool>(), // parallel enabled
            );
            let readiness_nums = (
                1u64..600,    // initial_delay secs
                1u64..600,    // max_delay secs
                1u64..600,    // max_total_wait secs
                1u64..60,     // poll_interval secs
                0.0f64..=1.0, // jitter_factor
            );

            (enums, retry_nums, config_nums, booleans, readiness_nums).prop_map(
                |(
                    (policy, verify, retry_policy, retry_strategy, readiness_method),
                    (max_attempts, base_delay, extra_delay, jitter),
                    (output_lines, lock_timeout, max_concurrent, per_package_timeout),
                    (
                        allow_dirty,
                        skip_ownership,
                        strict_ownership,
                        readiness_enabled,
                        parallel_enabled,
                    ),
                    (r_initial, r_max_delay, r_max_total, r_poll, r_jitter),
                )| {
                    ShipperConfig {
                        schema_version: default_schema_version(),
                        policy: PolicyConfig { mode: policy },
                        verify: VerifyConfig { mode: verify },
                        readiness: ReadinessConfig {
                            enabled: readiness_enabled,
                            method: readiness_method,
                            initial_delay: Duration::from_secs(r_initial),
                            max_delay: Duration::from_secs(r_max_delay),
                            max_total_wait: Duration::from_secs(r_max_total),
                            poll_interval: Duration::from_secs(r_poll),
                            jitter_factor: r_jitter,
                            index_path: None,
                            prefer_index: false,
                        },
                        output: OutputConfig {
                            lines: output_lines,
                        },
                        lock: LockConfig {
                            timeout: Duration::from_secs(lock_timeout),
                        },
                        retry: RetryConfig {
                            policy: retry_policy,
                            max_attempts,
                            base_delay: Duration::from_secs(base_delay),
                            max_delay: Duration::from_secs(base_delay + extra_delay),
                            strategy: retry_strategy,
                            jitter,
                            per_error: PerErrorConfig::default(),
                        },
                        flags: FlagsConfig {
                            allow_dirty,
                            skip_ownership_check: skip_ownership,
                            strict_ownership,
                        },
                        parallel: ParallelConfig {
                            enabled: parallel_enabled,
                            max_concurrent,
                            per_package_timeout: Duration::from_secs(per_package_timeout),
                        },
                        state_dir: None,
                        registry: None,
                        registries: MultiRegistryConfig::default(),
                        webhook: WebhookConfig::default(),
                        encryption: EncryptionConfigInner::default(),
                        storage: StorageConfigInner::default(),
                        rehearsal: RehearsalConfig::default(),
                    }
                },
            )
        }

        proptest! {
            #[test]
            fn cli_max_attempts_overrides_custom_retry_settings(
                cfg_max_attempts in 1u32..300,
                cli_max_attempts in proptest::option::of(1u32..300),
                max_delay in 1u64..10_000,
                base_delay in 1u64..5_000,
                no_readiness in any::<bool>(),
                allow_dirty in any::<bool>(),
                skip_ownership in any::<bool>(),
                strict_ownership in any::<bool>(),
            ) {
                let config = ShipperConfig {
                    schema_version: default_schema_version(),
                    retry: RetryConfig {
                        policy: RetryPolicy::Custom,
                        max_attempts: cfg_max_attempts,
                        base_delay: Duration::from_millis(base_delay),
                        max_delay: Duration::from_millis(max_delay.max(base_delay)),
                        strategy: RetryStrategyType::Exponential,
                        jitter: 0.5,
                        per_error: PerErrorConfig::default(),
                    },
                    flags: FlagsConfig {
                        allow_dirty,
                        skip_ownership_check: skip_ownership,
                        strict_ownership,
                    },
                    readiness: ReadinessConfig { enabled: !no_readiness, ..Default::default() },
                    parallel: ParallelConfig {
                        enabled: true,
                        max_concurrent: 4,
                        per_package_timeout: Duration::from_mins(10),
                    },
                    ..Default::default()
                };

                let cli = CliOverrides {
                    max_attempts: cli_max_attempts,
                    output_lines: Some(73),
                    no_readiness,
                    allow_dirty,
                    skip_ownership_check: skip_ownership,
                    strict_ownership,
                    ..Default::default()
                };

                let opts = config.build_runtime_options(cli);

                assert_eq!(
                    opts.max_attempts,
                    cli_max_attempts.unwrap_or(cfg_max_attempts)
                );
                assert_eq!(opts.allow_dirty, allow_dirty);
                assert_eq!(opts.skip_ownership_check, skip_ownership);
                assert_eq!(opts.strict_ownership, strict_ownership);
                assert_eq!(opts.readiness.enabled, !no_readiness);
                assert_eq!(opts.parallel.max_concurrent, 4);
            }

            /// Any valid config serializes to TOML and deserializes back identically.
            #[test]
            fn toml_roundtrip_preserves_config(config in arb_valid_config()) {
                let toml1 = toml::to_string_pretty(&config)
                    .expect("first serialize must succeed");
                let parsed: ShipperConfig = toml::from_str(&toml1)
                    .expect("deserialize of serialized config must succeed");
                let toml2 = toml::to_string_pretty(&parsed)
                    .expect("second serialize must succeed");
                prop_assert_eq!(toml1, toml2);
            }

            /// Validation always succeeds for default config, regardless of seed.
            #[test]
            fn default_config_always_validates(_seed in any::<u64>()) {
                let config = ShipperConfig::default();
                prop_assert!(config.validate().is_ok());
            }

            /// Every generated valid config passes validation.
            #[test]
            fn generated_valid_config_passes_validation(config in arb_valid_config()) {
                prop_assert!(config.validate().is_ok());
            }

            /// Any valid config serializes to parseable TOML.
            #[test]
            fn valid_config_serializes_to_valid_toml(config in arb_valid_config()) {
                let toml_str = toml::to_string_pretty(&config)
                    .expect("serialize must succeed");
                let reparsed: Result<ShipperConfig, _> = toml::from_str(&toml_str);
                prop_assert!(reparsed.is_ok(), "re-parse failed: {:?}", reparsed.err());
            }

            /// build_runtime_options with default (empty) CLI overrides preserves
            /// config-sourced values (merge idempotency for the config side).
            #[test]
            fn merge_with_empty_overrides_preserves_config(config in arb_valid_config()) {
                let cli = CliOverrides::default();
                let opts = config.build_runtime_options(cli);

                prop_assert_eq!(opts.allow_dirty, config.flags.allow_dirty);
                prop_assert_eq!(opts.skip_ownership_check, config.flags.skip_ownership_check);
                prop_assert_eq!(opts.strict_ownership, config.flags.strict_ownership);
                prop_assert_eq!(opts.output_lines, config.output.lines);
                prop_assert_eq!(opts.lock_timeout, config.lock.timeout);
                prop_assert_eq!(opts.policy, config.policy.mode);
                prop_assert_eq!(opts.verify_mode, config.verify.mode);
                prop_assert_eq!(opts.readiness.enabled, config.readiness.enabled);
                prop_assert_eq!(opts.readiness.method, config.readiness.method);
                prop_assert_eq!(opts.parallel.enabled, config.parallel.enabled);
                prop_assert_eq!(opts.parallel.max_concurrent, config.parallel.max_concurrent);
                prop_assert_eq!(
                    opts.parallel.per_package_timeout,
                    config.parallel.per_package_timeout
                );
            }
        }
    }

    // ── Edge-case tests ─────────────────────────────────────────────

    mod edge_cases {
        use super::*;

        // 1. Completely empty TOML file
        #[test]
        fn empty_toml_parses_to_defaults() {
            let config: ShipperConfig = toml::from_str("").unwrap();
            assert_eq!(config.policy.mode, PublishPolicy::Safe);
            assert_eq!(config.verify.mode, VerifyMode::Workspace);
            assert_eq!(config.output.lines, 50);
            assert_eq!(config.retry.max_attempts, 6);
            assert!(!config.flags.allow_dirty);
            assert!(config.validate().is_ok());
        }

        // 2. TOML with only unknown sections (silently ignored)
        #[test]
        fn unknown_sections_are_ignored() {
            let toml = r#"
[completely_unknown]
foo = "bar"
baz = 42

[another_unknown]
x = true
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.policy.mode, PublishPolicy::Safe);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn unknown_fields_within_known_sections_are_ignored() {
            let toml = r#"
[policy]
mode = "fast"
nonexistent_field = "hello"

[flags]
allow_dirty = true
unknown_flag = 999
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.policy.mode, PublishPolicy::Fast);
            assert!(config.flags.allow_dirty);
        }

        // 3. Each section individually
        #[test]
        fn only_policy_section() {
            let toml = r#"
[policy]
mode = "balanced"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.policy.mode, PublishPolicy::Balanced);
            // All others stay at defaults
            assert_eq!(config.verify.mode, VerifyMode::Workspace);
            assert_eq!(config.output.lines, 50);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_verify_section() {
            let toml = r#"
[verify]
mode = "none"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.verify.mode, VerifyMode::None);
            assert_eq!(config.policy.mode, PublishPolicy::Safe);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_readiness_section() {
            let toml = r#"
[readiness]
enabled = false
method = "index"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert!(!config.readiness.enabled);
            assert_eq!(config.readiness.method, ReadinessMethod::Index);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_output_section() {
            let toml = r#"
[output]
lines = 999
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.output.lines, 999);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_lock_section() {
            let toml = r#"
[lock]
timeout = "10m"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.lock.timeout, Duration::from_mins(10));
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_retry_section() {
            let toml = r#"
[retry]
policy = "aggressive"
max_attempts = 10
base_delay = "500ms"
max_delay = "30s"
strategy = "linear"
jitter = 0.1
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.retry.policy, RetryPolicy::Aggressive);
            assert_eq!(config.retry.max_attempts, 10);
            assert_eq!(config.retry.strategy, RetryStrategyType::Linear);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_flags_section() {
            let toml = r#"
[flags]
allow_dirty = true
skip_ownership_check = true
strict_ownership = true
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert!(config.flags.allow_dirty);
            assert!(config.flags.skip_ownership_check);
            assert!(config.flags.strict_ownership);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_parallel_section() {
            let toml = r#"
[parallel]
enabled = true
max_concurrent = 16
per_package_timeout = "2h"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert!(config.parallel.enabled);
            assert_eq!(config.parallel.max_concurrent, 16);
            assert_eq!(config.parallel.per_package_timeout, Duration::from_hours(2));
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_registry_section() {
            let toml = r#"
[registry]
name = "my-reg"
api_base = "https://example.com"
index_base = "https://index.example.com"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            let reg = config.registry.as_ref().unwrap();
            assert_eq!(reg.name, "my-reg");
            assert_eq!(reg.api_base, "https://example.com");
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_encryption_section() {
            let toml = r#"
[encryption]
enabled = true
passphrase = "secret123"
env_key = "MY_KEY"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert!(config.encryption.enabled);
            assert_eq!(config.encryption.passphrase.as_deref(), Some("secret123"));
            assert_eq!(config.encryption.env_key.as_deref(), Some("MY_KEY"));
            assert!(config.validate().is_ok());
        }

        #[test]
        fn only_storage_section() {
            let toml = r#"
[storage]
storage_type = "S3"
bucket = "my-bucket"
region = "us-west-2"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.storage.storage_type, StorageType::S3);
            assert_eq!(config.storage.bucket.as_deref(), Some("my-bucket"));
            assert!(config.storage.is_configured());
            assert!(config.validate().is_ok());
        }

        // 4. Conflicting values between sections
        #[test]
        fn retry_base_delay_exceeds_max_delay_fails_validation() {
            let toml = r#"
[retry]
max_attempts = 3
base_delay = "10s"
max_delay = "5s"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("retry.max_delay must be greater than or equal to retry.base_delay"),
                "got: {}",
                err
            );
        }

        #[test]
        fn retry_jitter_above_one_fails_validation() {
            let mut config = ShipperConfig::default();
            config.retry.jitter = 1.01;
            assert!(config.validate().is_err());
        }

        #[test]
        fn retry_jitter_negative_fails_validation() {
            let mut config = ShipperConfig::default();
            config.retry.jitter = -0.001;
            assert!(config.validate().is_err());
        }

        #[test]
        fn readiness_jitter_factor_above_one_fails_validation() {
            let mut config = ShipperConfig::default();
            config.readiness.jitter_factor = 1.001;
            assert!(config.validate().is_err());
        }

        #[test]
        fn multiple_default_registries_fails_validation() {
            let config = ShipperConfig {
                registries: MultiRegistryConfig {
                    registries: vec![
                        RegistryConfig {
                            name: "reg-a".to_string(),
                            api_base: "https://a.example.com".to_string(),
                            index_base: Some("https://index.a.example.com".to_string()),
                            token: None,
                            default: true,
                            allow_private: false,
                        },
                        RegistryConfig {
                            name: "reg-b".to_string(),
                            api_base: "https://b.example.com".to_string(),
                            index_base: Some("https://index.b.example.com".to_string()),
                            token: None,
                            default: true,
                            allow_private: false,
                        },
                    ],
                    default_registries: vec![],
                },
                ..ShipperConfig::default()
            };
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string().contains("only one registry"),
                "got: {}",
                err
            );
        }

        #[test]
        fn duplicate_registry_names_fail_validation() {
            let config = ShipperConfig {
                registries: MultiRegistryConfig {
                    registries: vec![
                        RegistryConfig {
                            name: "same-name".to_string(),
                            api_base: "https://one.example.com".to_string(),
                            index_base: Some("https://index.one.example.com".to_string()),
                            token: None,
                            default: false,
                            allow_private: false,
                        },
                        RegistryConfig {
                            name: "same-name".to_string(),
                            api_base: "https://two.example.com".to_string(),
                            index_base: Some("https://index.two.example.com".to_string()),
                            token: None,
                            default: false,
                            allow_private: false,
                        },
                    ],
                    default_registries: vec![],
                },
                ..ShipperConfig::default()
            };

            let err = config.validate().unwrap_err();
            assert!(err.to_string().contains("duplicate registry name"));
        }

        #[test]
        fn registries_with_empty_name_fails_validation() {
            let config = ShipperConfig {
                registries: MultiRegistryConfig {
                    registries: vec![RegistryConfig {
                        name: String::new(),
                        api_base: "https://example.com".to_string(),
                        index_base: None,
                        token: None,
                        default: false,
                        allow_private: false,
                    }],
                    default_registries: vec![],
                },
                ..ShipperConfig::default()
            };
            assert!(config.validate().is_err());
        }

        #[test]
        fn registries_with_empty_api_base_fails_validation() {
            let config = ShipperConfig {
                registries: MultiRegistryConfig {
                    registries: vec![RegistryConfig {
                        name: "my-reg".to_string(),
                        api_base: String::new(),
                        index_base: None,
                        token: None,
                        default: false,
                        allow_private: false,
                    }],
                    default_registries: vec![],
                },
                ..ShipperConfig::default()
            };
            assert!(config.validate().is_err());
        }

        #[test]
        fn parallel_zero_max_concurrent_fails_validation() {
            let mut config = ShipperConfig::default();
            config.parallel.max_concurrent = 0;
            assert!(config.validate().is_err());
        }

        #[test]
        fn parallel_zero_per_package_timeout_fails_validation() {
            let mut config = ShipperConfig::default();
            config.parallel.per_package_timeout = Duration::ZERO;
            assert!(config.validate().is_err());
        }

        #[test]
        fn readiness_zero_max_total_wait_fails_validation() {
            let mut config = ShipperConfig::default();
            config.readiness.max_total_wait = Duration::ZERO;
            assert!(config.validate().is_err());
        }

        #[test]
        fn readiness_zero_poll_interval_fails_validation() {
            let mut config = ShipperConfig::default();
            config.readiness.poll_interval = Duration::ZERO;
            assert!(config.validate().is_err());
        }

        // 5. Very long string values
        #[test]
        fn very_long_state_dir_path() {
            let long_path = "a".repeat(12_000);
            let toml = format!("state_dir = \"{}\"", long_path);
            let config: ShipperConfig = toml::from_str(&toml).unwrap();
            assert_eq!(
                config.state_dir.as_ref().unwrap().to_str().unwrap().len(),
                12_000
            );
            assert!(config.validate().is_ok());
        }

        #[test]
        fn very_long_registry_name() {
            let long_name = "r".repeat(11_000);
            let toml = format!(
                "[registry]\nname = \"{}\"\napi_base = \"https://example.com\"\nindex_base = \"https://index.example.com\"",
                long_name
            );
            let config: ShipperConfig = toml::from_str(&toml).unwrap();
            assert_eq!(config.registry.as_ref().unwrap().name.len(), 11_000);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn very_long_api_base_url() {
            let long_url = format!("https://example.com/{}", "x".repeat(11_000));
            let toml = format!(
                "[registry]\nname = \"reg\"\napi_base = \"{}\"\nindex_base = \"https://index.example.com\"",
                long_url
            );
            let config: ShipperConfig = toml::from_str(&toml).unwrap();
            assert!(config.validate().is_ok());
        }

        #[test]
        fn very_long_encryption_passphrase() {
            let long_pass = "p".repeat(15_000);
            let toml = format!(
                "[encryption]\nenabled = true\npassphrase = \"{}\"",
                long_pass
            );
            let config: ShipperConfig = toml::from_str(&toml).unwrap();
            assert_eq!(config.encryption.passphrase.as_ref().unwrap().len(), 15_000);
        }

        #[test]
        fn very_long_storage_bucket() {
            let long_bucket = "b".repeat(10_500);
            let toml = format!(
                "[storage]\nstorage_type = \"S3\"\nbucket = \"{}\"",
                long_bucket
            );
            let config: ShipperConfig = toml::from_str(&toml).unwrap();
            assert_eq!(config.storage.bucket.as_ref().unwrap().len(), 10_500);
        }

        // 6. Unicode in config paths and values
        #[test]
        fn unicode_state_dir() {
            let toml = r#"state_dir = "日本語/パス/🚀""#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(
                config.state_dir.as_ref().unwrap(),
                &PathBuf::from("日本語/パス/🚀")
            );
            assert!(config.validate().is_ok());
        }

        #[test]
        fn unicode_registry_name() {
            let toml = r#"
[registry]
name = "登録-ré̀gistry-🦀"
api_base = "https://例え.jp/api"
index_base = "https://index.例え.jp"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            let reg = config.registry.as_ref().unwrap();
            assert_eq!(reg.name, "登録-ré̀gistry-🦀");
            assert_eq!(reg.api_base, "https://例え.jp/api");
            assert!(config.validate().is_ok());
        }

        #[test]
        fn unicode_encryption_passphrase() {
            let toml = r#"
[encryption]
enabled = true
passphrase = "密码🔑пароль"
env_key = "环境变量_KEY"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(
                config.encryption.passphrase.as_deref(),
                Some("密码🔑пароль")
            );
            assert_eq!(config.encryption.env_key.as_deref(), Some("环境变量_KEY"));
        }

        #[test]
        fn unicode_storage_base_path() {
            let toml = r#"
[storage]
storage_type = "Gcs"
bucket = "バケット"
base_path = "リリース/ストレージ/"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.storage.bucket.as_deref(), Some("バケット"));
            assert_eq!(
                config.storage.base_path.as_deref(),
                Some("リリース/ストレージ/")
            );
        }

        // 7. All permutations of policy presets
        #[test]
        fn policy_preset_safe() {
            let toml = r#"
[policy]
mode = "safe"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.policy.mode, PublishPolicy::Safe);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn policy_preset_balanced() {
            let toml = r#"
[policy]
mode = "balanced"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.policy.mode, PublishPolicy::Balanced);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn policy_preset_fast() {
            let toml = r#"
[policy]
mode = "fast"
"#;
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.policy.mode, PublishPolicy::Fast);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn policy_preset_invalid_is_rejected() {
            let toml = r#"
[policy]
mode = "turbo"
"#;
            let result: Result<ShipperConfig, _> = toml::from_str(toml);
            assert!(result.is_err());
        }

        #[test]
        fn policy_presets_runtime_options_safe() {
            let config = ShipperConfig {
                policy: PolicyConfig {
                    mode: PublishPolicy::Safe,
                },
                ..ShipperConfig::default()
            };
            let opts = config.build_runtime_options(CliOverrides::default());
            assert_eq!(opts.policy, PublishPolicy::Safe);
        }

        #[test]
        fn policy_presets_runtime_options_balanced() {
            let config = ShipperConfig {
                policy: PolicyConfig {
                    mode: PublishPolicy::Balanced,
                },
                ..ShipperConfig::default()
            };
            let opts = config.build_runtime_options(CliOverrides::default());
            assert_eq!(opts.policy, PublishPolicy::Balanced);
        }

        #[test]
        fn policy_presets_runtime_options_fast() {
            let config = ShipperConfig {
                policy: PolicyConfig {
                    mode: PublishPolicy::Fast,
                },
                ..ShipperConfig::default()
            };
            let opts = config.build_runtime_options(CliOverrides::default());
            assert_eq!(opts.policy, PublishPolicy::Fast);
        }

        // Additional edge cases: retry policy presets
        #[test]
        fn retry_policy_preset_default() {
            let toml = "[retry]\npolicy = \"default\"";
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.retry.policy, RetryPolicy::Default);
        }

        #[test]
        fn retry_policy_preset_aggressive() {
            let toml = "[retry]\npolicy = \"aggressive\"";
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.retry.policy, RetryPolicy::Aggressive);
        }

        #[test]
        fn retry_policy_preset_conservative() {
            let toml = "[retry]\npolicy = \"conservative\"";
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.retry.policy, RetryPolicy::Conservative);
        }

        #[test]
        fn retry_policy_preset_custom() {
            let toml = "[retry]\npolicy = \"custom\"";
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.retry.policy, RetryPolicy::Custom);
        }

        // Multi-registry edge cases
        #[test]
        fn multi_registry_get_registries_default_when_empty() {
            let cfg = MultiRegistryConfig::default();
            let regs = cfg.get_registries();
            assert_eq!(regs.len(), 1);
            assert_eq!(regs[0].name, "crates-io");
            assert!(regs[0].default);
        }

        #[test]
        fn multi_registry_get_default_uses_first_default() {
            let cfg = MultiRegistryConfig {
                registries: vec![
                    RegistryConfig {
                        name: "first".to_string(),
                        api_base: "https://first.example.com".to_string(),
                        index_base: None,
                        token: None,
                        default: false,
                        allow_private: false,
                    },
                    RegistryConfig {
                        name: "second".to_string(),
                        api_base: "https://second.example.com".to_string(),
                        index_base: None,
                        token: None,
                        default: true,
                        allow_private: false,
                    },
                ],
                default_registries: vec![],
            };
            let default = cfg.get_default();
            assert_eq!(default.name, "second");
        }

        #[test]
        fn multi_registry_find_by_name_returns_none_for_missing() {
            let cfg = MultiRegistryConfig {
                registries: vec![RegistryConfig {
                    name: "exists".to_string(),
                    api_base: "https://exists.example.com".to_string(),
                    index_base: None,
                    token: None,
                    default: false,
                    allow_private: false,
                }],
                default_registries: vec![],
            };
            assert!(cfg.find_by_name("nonexistent").is_none());
            assert!(cfg.find_by_name("exists").is_some());
        }

        // Storage edge cases
        #[test]
        fn storage_not_configured_without_bucket() {
            let storage = StorageConfigInner {
                storage_type: StorageType::S3,
                bucket: None,
                ..Default::default()
            };
            assert!(!storage.is_configured());
            assert!(storage.to_cloud_config().is_none());
        }

        #[test]
        fn storage_not_configured_with_file_type() {
            let storage = StorageConfigInner {
                storage_type: StorageType::File,
                bucket: Some("bucket".to_string()),
                ..Default::default()
            };
            assert!(!storage.is_configured());
        }

        #[test]
        fn storage_configured_with_bucket_and_non_file_type() {
            let storage = StorageConfigInner {
                storage_type: StorageType::S3,
                bucket: Some("bucket".to_string()),
                region: Some("us-east-1".to_string()),
                ..Default::default()
            };
            assert!(storage.is_configured());
            let cloud = storage.to_cloud_config().unwrap();
            assert_eq!(cloud.bucket, "bucket");
            assert_eq!(cloud.region, Some("us-east-1".to_string()));
        }

        // Schema version edge cases
        #[test]
        fn invalid_schema_version_fails_load() {
            let td = tempfile::tempdir().unwrap();
            let path = td.path().join("test.toml");
            std::fs::write(&path, "schema_version = \"not.a.valid.schema\"").unwrap();
            let result = ShipperConfig::load_from_file(&path);
            assert!(result.is_err());
        }

        #[test]
        fn default_schema_version_is_v1() {
            let config = ShipperConfig::default();
            assert_eq!(config.schema_version, "shipper.config.v1");
        }

        // load_from_workspace edge cases
        #[test]
        fn load_from_workspace_returns_none_when_no_config() {
            let td = tempfile::tempdir().unwrap();
            let result = ShipperConfig::load_from_workspace(td.path()).unwrap();
            assert!(result.is_none());
        }

        #[test]
        fn load_from_workspace_finds_config() {
            let td = tempfile::tempdir().unwrap();
            let path = td.path().join(".shipper.toml");
            std::fs::write(&path, "").unwrap();
            let result = ShipperConfig::load_from_workspace(td.path()).unwrap();
            assert!(result.is_some());
        }

        // Boundary values for numeric fields
        #[test]
        fn output_lines_max_value() {
            let toml = "[output]\nlines = 4294967295";
            let config: ShipperConfig = toml::from_str(toml).unwrap();
            assert_eq!(config.output.lines, 4_294_967_295);
            assert!(config.validate().is_ok());
        }

        #[test]
        fn retry_max_attempts_one_is_valid() {
            let mut config = ShipperConfig::default();
            config.retry.max_attempts = 1;
            assert!(config.validate().is_ok());
        }

        #[test]
        fn retry_jitter_boundary_zero() {
            let mut config = ShipperConfig::default();
            config.retry.jitter = 0.0;
            assert!(config.validate().is_ok());
        }

        #[test]
        fn retry_jitter_boundary_one() {
            let mut config = ShipperConfig::default();
            config.retry.jitter = 1.0;
            assert!(config.validate().is_ok());
        }

        #[test]
        fn readiness_jitter_factor_boundary_zero() {
            let mut config = ShipperConfig::default();
            config.readiness.jitter_factor = 0.0;
            assert!(config.validate().is_ok());
        }

        #[test]
        fn readiness_jitter_factor_boundary_one() {
            let mut config = ShipperConfig::default();
            config.readiness.jitter_factor = 1.0;
            assert!(config.validate().is_ok());
        }

        // Encryption -> RuntimeOptions merge
        #[test]
        fn encryption_cli_overrides_config_passphrase() {
            let config = ShipperConfig {
                encryption: EncryptionConfigInner {
                    enabled: true,
                    passphrase: Some("config-pass".to_string()),
                    env_key: None,
                },
                ..ShipperConfig::default()
            };
            let cli = CliOverrides {
                encrypt: true,
                encrypt_passphrase: Some("cli-pass".to_string()),
                ..Default::default()
            };
            let opts = config.build_runtime_options(cli);
            assert!(opts.encryption.enabled);
            assert_eq!(opts.encryption.passphrase.as_deref(), Some("cli-pass"));
        }

        #[test]
        fn encryption_enabled_without_passphrase_uses_default_env_var() {
            let config = ShipperConfig {
                encryption: EncryptionConfigInner {
                    enabled: true,
                    passphrase: None,
                    env_key: None,
                },
                ..ShipperConfig::default()
            };
            let opts = config.build_runtime_options(CliOverrides::default());
            assert!(opts.encryption.enabled);
            assert_eq!(
                opts.encryption.env_var.as_deref(),
                Some("SHIPPER_ENCRYPT_KEY")
            );
        }
    }

    // ── Snapshot tests for defaults and policy presets ───────────────

    mod edge_case_snapshots {
        use super::*;

        #[test]
        fn snapshot_default_shipper_config_debug() {
            let config = ShipperConfig::default();
            insta::assert_debug_snapshot!("edge_default_config_debug", config);
        }

        #[test]
        fn snapshot_policy_preset_safe_config() {
            let config = ShipperConfig {
                policy: PolicyConfig {
                    mode: PublishPolicy::Safe,
                },
                ..ShipperConfig::default()
            };
            let opts = config.build_runtime_options(CliOverrides::default());
            insta::assert_debug_snapshot!("edge_policy_safe_runtime", opts);
        }

        #[test]
        fn snapshot_policy_preset_balanced_config() {
            let config = ShipperConfig {
                policy: PolicyConfig {
                    mode: PublishPolicy::Balanced,
                },
                ..ShipperConfig::default()
            };
            let opts = config.build_runtime_options(CliOverrides::default());
            insta::assert_debug_snapshot!("edge_policy_balanced_runtime", opts);
        }

        #[test]
        fn snapshot_policy_preset_fast_config() {
            let config = ShipperConfig {
                policy: PolicyConfig {
                    mode: PublishPolicy::Fast,
                },
                ..ShipperConfig::default()
            };
            let opts = config.build_runtime_options(CliOverrides::default());
            insta::assert_debug_snapshot!("edge_policy_fast_runtime", opts);
        }

        #[test]
        fn snapshot_empty_toml_parsed() {
            let config: ShipperConfig = toml::from_str("").unwrap();
            insta::assert_debug_snapshot!("edge_empty_toml_parsed", config);
        }
    }

    // ── Property tests for roundtrip ────────────────────────────────

    mod edge_case_proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            /// Serialize then deserialize roundtrip: the re-serialized form is identical.
            #[test]
            fn serialize_then_deserialize_roundtrip(
                policy in prop_oneof![
                    Just(PublishPolicy::Safe),
                    Just(PublishPolicy::Balanced),
                    Just(PublishPolicy::Fast),
                ],
                verify in prop_oneof![
                    Just(VerifyMode::Workspace),
                    Just(VerifyMode::Package),
                    Just(VerifyMode::None),
                ],
                output_lines in 1usize..1000,
                max_attempts in 1u32..100,
                base_delay_secs in 1u64..100,
                extra_delay_secs in 0u64..500,
                jitter in 0.0f64..=1.0,
                allow_dirty in any::<bool>(),
            ) {
                let config = ShipperConfig {
                    schema_version: default_schema_version(),
                    policy: PolicyConfig { mode: policy },
                    verify: VerifyConfig { mode: verify },
                    output: OutputConfig { lines: output_lines },
                    retry: RetryConfig {
                        policy: RetryPolicy::Custom,
                        max_attempts,
                        base_delay: Duration::from_secs(base_delay_secs),
                        max_delay: Duration::from_secs(base_delay_secs + extra_delay_secs),
                        strategy: RetryStrategyType::Exponential,
                        jitter,
                        per_error: PerErrorConfig::default(),
                    },
                    flags: FlagsConfig {
                        allow_dirty,
                        ..Default::default()
                    },
                    ..ShipperConfig::default()
                };

                let serialized = toml::to_string_pretty(&config)
                    .expect("serialize must succeed");
                let deserialized: ShipperConfig = toml::from_str(&serialized)
                    .expect("deserialize must succeed");
                let re_serialized = toml::to_string_pretty(&deserialized)
                    .expect("re-serialize must succeed");

                prop_assert_eq!(&serialized, &re_serialized);
                prop_assert_eq!(deserialized.policy.mode, policy);
                prop_assert_eq!(deserialized.verify.mode, verify);
                prop_assert_eq!(deserialized.output.lines, output_lines);
                prop_assert_eq!(deserialized.retry.max_attempts, max_attempts);
                prop_assert_eq!(deserialized.flags.allow_dirty, allow_dirty);
            }
        }
    }
}

#[cfg(test)]
mod config_parsing_edge_case_tests {
    use super::*;
    use serial_test::serial;
    use std::io::Write;
    use tempfile::tempdir;

    // ── TOML with UTF-8 BOM ─────────────────────────────────────────

    #[test]
    fn load_toml_with_utf8_bom() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join(".shipper.toml");
        let mut f = std::fs::File::create(&config_path).expect("create");
        // Write UTF-8 BOM followed by valid TOML
        f.write_all(b"\xEF\xBB\xBF").expect("write bom");
        f.write_all(b"schema_version = \"shipper.config.v1\"\n")
            .expect("write");
        drop(f);

        // The toml crate may or may not handle BOM; we expect a clear error or success
        let result = ShipperConfig::load_from_file(&config_path);
        // toml crate >= 0.8 rejects BOM, so this should be an error
        // We just verify it doesn't panic
        if let Err(e) = &result {
            assert!(
                e.to_string().contains("parse") || e.to_string().contains("unexpected"),
                "error should mention parsing: {}",
                e
            );
        }
    }

    // ── TOML with trailing whitespace on every line ──────────────────

    #[test]
    fn load_toml_with_trailing_whitespace() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join(".shipper.toml");
        let content = "schema_version = \"shipper.config.v1\"   \n\
                        [policy]   \n\
                        mode = \"safe\"   \n";
        std::fs::write(&config_path, content).expect("write");

        let config = ShipperConfig::load_from_file(&config_path).expect("parse");
        assert_eq!(config.schema_version, "shipper.config.v1");
    }

    #[test]
    fn diagnostic_loader_defers_registry_destination_validation() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join(".shipper.toml");
        std::fs::write(
            &config_path,
            r#"
schema_version = "shipper.config.v1"

[registry]
name = "unsafe-test"
api_base = "http://127.0.0.1:9/api"
"#,
        )
        .expect("write");

        assert!(ShipperConfig::load_from_file(&config_path).is_err());
        let config = ShipperConfig::load_from_file_for_diagnostics(&config_path)
            .expect("diagnostic loader should parse config");
        assert_eq!(
            config
                .registry
                .as_ref()
                .map(|registry| registry.name.as_str()),
            Some("unsafe-test")
        );
        assert!(config.validate().is_err());
    }

    #[test]
    #[serial]
    fn diagnostic_workspace_loader_distinguishes_absent_invalid_and_malformed() {
        let td = tempdir().expect("tempdir");
        assert!(
            ShipperConfig::load_from_workspace_for_diagnostics(td.path())
                .expect("absent config is not an error")
                .is_none()
        );

        let config_path = td.path().join(".shipper.toml");
        std::fs::write(&config_path, "[retry]\njitter = -0.25\n").expect("write invalid config");
        let config = ShipperConfig::load_from_workspace_for_diagnostics(td.path())
            .expect("diagnostic loading defers value validation")
            .expect("present config must be returned");
        assert_eq!(config.retry.jitter, -0.25);
        assert!(config.validate().is_err());

        std::fs::write(&config_path, "[retry\n").expect("write malformed config");
        assert!(ShipperConfig::load_from_workspace_for_diagnostics(td.path()).is_err());
    }

    // ── Empty TOML file uses all defaults ────────────────────────────

    #[test]
    fn load_empty_toml_uses_defaults() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join(".shipper.toml");
        std::fs::write(&config_path, "").expect("write");

        let config = ShipperConfig::load_from_file(&config_path).expect("parse");
        assert_eq!(config.schema_version, "shipper.config.v1");
        assert_eq!(config.output.lines, 50);
    }

    // ── TOML with unknown extra keys doesn't fail ────────────────────

    #[test]
    fn load_toml_with_unknown_keys() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join(".shipper.toml");
        let content = r#"
            schema_version = "shipper.config.v1"
            unknown_top_level_key = "should be ignored or error"
        "#;
        std::fs::write(&config_path, content).expect("write");

        let result = ShipperConfig::load_from_file(&config_path);
        // Either it ignores or rejects unknown keys - just don't panic
        let _ = result;
    }

    // ── load_from_workspace returns None when no config ──────────────

    #[test]
    fn load_from_workspace_returns_none_without_config() {
        let td = tempdir().expect("tempdir");
        let result = ShipperConfig::load_from_workspace(td.path()).expect("load");
        assert!(result.is_none());
    }

    // ── TOML with only whitespace ────────────────────────────────────

    #[test]
    fn load_toml_whitespace_only() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join(".shipper.toml");
        std::fs::write(&config_path, "   \n  \n\t\n").expect("write");

        let config = ShipperConfig::load_from_file(&config_path).expect("parse");
        assert_eq!(config.schema_version, "shipper.config.v1");
    }

    // ── TOML with Windows-style line endings (CRLF) ──────────────────

    #[test]
    fn load_toml_with_crlf_line_endings() {
        let td = tempdir().expect("tempdir");
        let config_path = td.path().join(".shipper.toml");
        let content = "schema_version = \"shipper.config.v1\"\r\n[policy]\r\nmode = \"fast\"\r\n";
        std::fs::write(&config_path, content).expect("write");

        let config = ShipperConfig::load_from_file(&config_path).expect("parse");
        assert_eq!(config.schema_version, "shipper.config.v1");
    }
}

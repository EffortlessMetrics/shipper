//! Cargo metadata loading + `cargo publish` invocation.
//!
//! Absorbed from the former `shipper-cargo` microcrate. See
//! `docs/decrating-plan.md` §6 for the overall plan.

use std::collections::{HashMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use cargo_metadata::{DependencyKind, Metadata, MetadataCommand, Package};
use serde::{Deserialize, Serialize};
pub use shipper_output_sanitizer::redact_sensitive;
use shipper_output_sanitizer::tail_lines as sanitize_tail_lines;

use crate::ops::process;

#[derive(Debug, Clone)]
pub struct CargoOutput {
    pub exit_code: i32,
    pub stdout_tail: String, // Last N lines (configurable, default 50)
    pub stderr_tail: String,
    pub duration: Duration,
    pub timed_out: bool,
}

/// Typed completeness stays internal so public CargoOutput struct literals remain
/// compatible. Engine decisions must not parse the human omission summary.
pub(crate) struct CapturedCargoPublish {
    pub(crate) output: CargoOutput,
    pub(crate) capture: process::CaptureStatus,
    pub(crate) cleanup_failure: Option<process::CleanupFailure>,
    pub(crate) interrupted: bool,
    pub(crate) _interruption_lease: Option<process::interruption::InterruptionLease>,
}

pub(crate) const PUBLISH_CAPTURE_OMITTED: &str =
    "[shipper: Cargo diagnostics omitted after capture loss]";

fn tail_lines(s: &str, n: usize) -> String {
    sanitize_tail_lines(s, n)
}

/// Cargo otherwise honors registry.default, which may differ from the
/// registry Shipper checked and recorded, even for a crates.io plan.
fn registry_args<'a>(operation: &str, registry_name: &'a str) -> Result<[&'a str; 2]> {
    anyhow::ensure!(
        !registry_name.trim().is_empty(),
        "cargo {operation} requires an explicit registry name"
    );
    Ok(["--registry", registry_name])
}

/// Invoke `cargo yank` against the configured registry.
///
/// Yanks a specific `<crate>@<version>` so the registry refuses to resolve
/// it for new dependency resolves. **This is containment, not undo**:
/// existing lockfiles and already-downloaded copies are unaffected.
/// See [`cargo yank` docs](https://doc.rust-lang.org/cargo/commands/cargo-yank.html).
///
/// Output is captured (stdout/stderr tails, exit code, elapsed). The
/// caller is responsible for:
/// - classifying the result via existing [`crate::runtime::execution::classify_cargo_failure`]
/// - emitting a `PackageYanked` event if a state-dir is present
/// - retrying on transient failures (network, 5xx, 429)
///
/// Used by `shipper yank` and (in follow-on PRs under #98) by
/// `shipper plan-yank` / `shipper fix-forward` when executing a yank plan.
pub fn cargo_yank(
    workspace_root: &Path,
    package_name: &str,
    version: &str,
    registry_name: &str,
    output_lines: usize,
    timeout: Option<Duration>,
) -> Result<CargoOutput> {
    let start = Instant::now();
    let version_arg = format!("--version={version}");
    let mut args: Vec<&str> = vec!["yank", package_name, &version_arg];

    args.extend(registry_args("yank", registry_name)?);

    let output =
        process::run_command_with_timeout(&cargo_program(), &args, workspace_root, timeout)
            .context("failed to execute cargo yank; is Cargo installed?")?;

    Ok(CargoOutput {
        exit_code: output.exit_code,
        stdout_tail: tail_lines(&output.stdout, output_lines),
        stderr_tail: tail_lines(&output.stderr, output_lines),
        duration: start.elapsed(),
        timed_out: output.timed_out,
    })
}

// The process wrapper takes string arguments. A lossy conversion here
// would install into a different path than the one reserved for cleanup.
pub(crate) fn smoke_install_root_arg(root: &Path) -> Result<&str> {
    root.to_str()
        .context("smoke-install root must be valid UTF-8")
}

/// Invoke `cargo install --registry <name> <crate> --version <v>` as a
/// rehearsal smoke check (#97 PR 4).
///
/// Used by `shipper rehearse --smoke-install <crate>` to prove that, after
/// a rehearsal publish, the crate actually **resolves and installs** via
/// the registry's index — the end-to-end scenario that workspace-path
/// dependencies defeat.
///
/// Installs to `install_root` (typically a tempdir) with `--force` so an
/// already-installed version of the same crate doesn't shortcut the
/// check. Output is captured and tailed like other cargo wrappers.
pub fn cargo_install_smoke(
    workspace_root: &Path,
    package_name: &str,
    version: &str,
    registry_name: &str,
    install_root: &Path,
    output_lines: usize,
    timeout: Option<Duration>,
) -> Result<CargoOutput> {
    let start = Instant::now();
    let version_arg = format!("--version={version}");
    let root_arg = smoke_install_root_arg(install_root)?;
    let mut args: Vec<&str> = vec![
        "install",
        package_name,
        &version_arg,
        "--root",
        root_arg,
        "--force",
        "--locked",
    ];

    args.extend(registry_args("install", registry_name)?);

    let output =
        process::run_command_with_timeout(&cargo_program(), &args, workspace_root, timeout)
            .context("failed to execute cargo install; is Cargo installed?")?;

    Ok(CargoOutput {
        exit_code: output.exit_code,
        stdout_tail: tail_lines(&output.stdout, output_lines),
        stderr_tail: tail_lines(&output.stderr, output_lines),
        duration: start.elapsed(),
        timed_out: output.timed_out,
    })
}

/// Publish to the explicit, nonblank registry with bounded diagnostic tails.
/// If either stream exceeds a capture limit or cannot be read, both tails are
/// omitted and stderr contains a fixed summary (unless output_lines is zero).
/// Exit status and timeout stay intact.
pub fn cargo_publish(
    workspace_root: &Path,
    package_name: &str,
    registry_name: &str,
    allow_dirty: bool,
    no_verify: bool,
    output_lines: usize,
    timeout: Option<Duration>,
) -> Result<CargoOutput> {
    let captured = cargo_publish_with_capture(
        workspace_root,
        package_name,
        registry_name,
        allow_dirty,
        no_verify,
        output_lines,
        timeout,
    )?;
    if let Some(failure) = captured.cleanup_failure {
        bail!(
            "cargo publish cleanup incomplete: {}; upload outcome remains unknown; stop before retrying",
            failure.description()
        );
    }
    if captured.interrupted || process::interruption::requested() {
        return Err(process::interruption::Interrupted.into());
    }
    Ok(captured.output)
}

pub(crate) fn cargo_publish_with_capture(
    workspace_root: &Path,
    package_name: &str,
    registry_name: &str,
    allow_dirty: bool,
    no_verify: bool,
    output_lines: usize,
    timeout: Option<Duration>,
) -> Result<CapturedCargoPublish> {
    let start = Instant::now();
    let mut args = vec!["publish", "-p", package_name];
    args.extend(registry_args("publish", registry_name)?);

    if allow_dirty {
        args.push("--allow-dirty");
    }
    if no_verify {
        args.push("--no-verify");
    }

    let captured = process::run_command_with_publish_capture(
        &cargo_program(),
        &args,
        workspace_root,
        timeout,
        output_lines,
    )
    .context("failed to execute cargo publish; is Cargo installed?")?;

    Ok(finish_publish_capture(
        captured,
        output_lines,
        start.elapsed(),
    ))
}

fn finish_publish_capture(
    captured: process::CapturedCommandOutput,
    output_lines: usize,
    duration: Duration,
) -> CapturedCargoPublish {
    let mut capture = captured.capture;
    let output = captured.output;

    let exit_code = output.exit_code;
    let stdout = output.stdout;
    let stderr = output.stderr;
    let timed_out = output.timed_out;

    let mut stdout_tail = tail_lines(&stdout, output_lines);
    let mut stderr_tail = tail_lines(&stderr, output_lines);
    // Redaction may expand short values into longer placeholders. Its bounded
    // input bounds temporary allocation; also cap the final persisted payload.
    if stdout_tail.len() > process::PUBLISH_TAIL_BYTES {
        capture
            .stdout
            .get_or_insert(process::CaptureLoss::TailBytes);
    }
    if stderr_tail.len() > process::PUBLISH_TAIL_BYTES {
        capture
            .stderr
            .get_or_insert(process::CaptureLoss::TailBytes);
    }
    if !capture.is_complete() {
        // Do not expose a surviving suffix/continuation from either stream.
        stdout_tail.clear();
        stderr_tail = if output_lines == 0 {
            String::new()
        } else {
            PUBLISH_CAPTURE_OMITTED.into()
        };
    }
    CapturedCargoPublish {
        cleanup_failure: captured.cleanup_failure,
        interrupted: captured.interrupted,
        _interruption_lease: captured.interruption_lease,
        output: CargoOutput {
            exit_code,
            stdout_tail,
            stderr_tail,
            duration,
            timed_out,
        },
        capture,
    }
}

#[cfg(test)]
mod bounded_capture_tests;

/// Verify the current workspace archives with a fresh Cargo build directory.
pub fn cargo_publish_dry_run_workspace(
    workspace_root: &Path,
    registry_name: &str,
    allow_dirty: bool,
    output_lines: usize,
) -> Result<CargoOutput> {
    let start = Instant::now();
    let mut args: Vec<&str> = vec!["publish", "--workspace", "--dry-run"];

    args.extend(registry_args("publish", registry_name)?);

    if allow_dirty {
        args.push("--allow-dirty");
    }

    // Cargo caches unpacked siblings by temporary registry path and version
    // in CARGO_HOME. Even deleting a previous build at the same path can
    // leave a stale sibling. A separate build-dir can override target-dir.
    let mut scratch = tempfile::Builder::new();
    // The build contains unpublished sources. TempDir defaults to 0777
    // minus the umask on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        scratch.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let build = scratch
        .prefix("shipper-preflight-")
        .tempdir()
        .context("failed to create a temporary build directory for workspace verification")?;
    let path = build.path().as_os_str();
    let output = process::run_command_in_dir_with_env(
        &cargo_program(),
        &args,
        workspace_root,
        &[("CARGO_TARGET_DIR", path), ("CARGO_BUILD_BUILD_DIR", path)],
    )
    .context("failed to execute cargo publish --dry-run --workspace; is Cargo installed?")?;

    Ok(CargoOutput {
        exit_code: output.exit_code.unwrap_or(-1),
        stdout_tail: tail_lines(&output.stdout, output_lines),
        stderr_tail: tail_lines(&output.stderr, output_lines),
        duration: start.elapsed(),
        timed_out: false,
    })
}

pub fn cargo_publish_dry_run_package(
    workspace_root: &Path,
    package_name: &str,
    registry_name: &str,
    allow_dirty: bool,
    output_lines: usize,
) -> Result<CargoOutput> {
    let start = Instant::now();
    let mut args: Vec<&str> = vec!["publish", "-p", package_name, "--dry-run"];

    args.extend(registry_args("publish", registry_name)?);

    if allow_dirty {
        args.push("--allow-dirty");
    }

    let output = process::run_command_with_timeout(&cargo_program(), &args, workspace_root, None)
        .with_context(|| {
        format!("failed to execute cargo publish --dry-run -p {package_name}; is Cargo installed?")
    })?;

    let duration = start.elapsed();
    let exit_code = output.exit_code;
    let stdout = output.stdout;
    let stderr = output.stderr;
    let timed_out = output.timed_out;

    Ok(CargoOutput {
        exit_code,
        stdout_tail: tail_lines(&stdout, output_lines),
        stderr_tail: tail_lines(&stderr, output_lines),
        duration,
        timed_out,
    })
}

fn cargo_program() -> String {
    env::var("SHIPPER_CARGO_BIN").unwrap_or_else(|_| "cargo".to_string())
}

// ──────────────────────────────────────────────────────────────────────────
// Workspace metadata (absorbed from shipper-cargo)
// ──────────────────────────────────────────────────────────────────────────

/// Resolve the workspace root without dependency resolution or network access.
pub(crate) fn discover_workspace_root(manifest_path: &Path) -> Result<PathBuf> {
    // Match cargo_metadata's executable and working-directory selection, not
    // the separate SHIPPER_CARGO_BIN override for publishing workers.
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let manifest = manifest_path
        .to_str()
        .context("non-UTF-8 workspace manifest path")?;
    let output = process::run_command(
        &cargo,
        &[
            "locate-project",
            "--workspace",
            "--offline",
            "--message-format",
            "plain",
            "--manifest-path",
            manifest,
        ],
    )
    .context("failed to invoke cargo locate-project before cargo metadata")?;
    anyhow::ensure!(
        output.success,
        "cargo workspace discovery failed before cargo metadata: {}",
        output.stderr.trim_end()
    );
    let path = Path::new(output.stdout.trim_end_matches(['\r', '\n']));
    anyhow::ensure!(
        path.is_absolute(),
        "cargo locate-project did not return an absolute workspace manifest path"
    );
    Ok(path
        .parent()
        .context("workspace manifest has no parent")?
        .to_path_buf())
}

/// Load workspace metadata using `cargo metadata`.
///
/// Centralized here so plan-building (and any other consumer) share the
/// same invocation and error-wrapping behavior.
pub fn load_metadata(manifest_path: &Path) -> Result<Metadata> {
    MetadataCommand::new()
        .manifest_path(manifest_path)
        .exec()
        .context("failed to execute cargo metadata")
}

/// Declared path edges relevant to publishing, including renamed and
/// optional dependencies even when their features are inactive.
pub(crate) fn publish_dependency_paths(package: &Package) -> impl Iterator<Item = &Path> {
    package
        .dependencies
        .iter()
        .filter(|dep| matches!(dep.kind, DependencyKind::Normal | DependencyKind::Build))
        .filter_map(|dep| dep.path.as_ref().map(|path| path.as_std_path()))
}

/// Workspace metadata wrapper.
#[derive(Debug, Clone)]
pub struct WorkspaceMetadata {
    /// The underlying cargo metadata
    metadata: Metadata,
    /// Root directory of the workspace
    workspace_root: PathBuf,
}

impl WorkspaceMetadata {
    /// Load workspace metadata from a manifest path.
    pub fn load(manifest_path: &Path) -> Result<Self> {
        let metadata = MetadataCommand::new()
            .manifest_path(manifest_path)
            .exec()
            .context("failed to load cargo metadata")?;

        let workspace_root = metadata.workspace_root.clone().into_std_path_buf();

        Ok(Self {
            metadata,
            workspace_root,
        })
    }

    /// Load metadata from the current directory.
    pub fn load_from_current_dir() -> Result<Self> {
        let manifest_path = std::env::current_dir()
            .context("failed to get current directory")?
            .join("Cargo.toml");

        Self::load(&manifest_path)
    }

    /// Workspace root directory.
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// All resolved packages, including dependencies outside the workspace.
    pub fn all_packages(&self) -> Vec<&Package> {
        self.metadata.packages.iter().collect()
    }

    /// Workspace members with publishing enabled and a non-placeholder version.
    /// Use the release planner to check a specific registry and its dependencies.
    pub fn publishable_packages(&self) -> Vec<&Package> {
        self.metadata
            .packages
            .iter()
            .filter(|p| self.is_publishable(p))
            .collect()
    }

    /// Check workspace membership, the publish flag and the placeholder version.
    pub fn is_publishable(&self, package: &Package) -> bool {
        self.metadata.workspace_members.contains(&package.id)
            && !package.publish.as_ref().is_some_and(Vec::is_empty)
            && package.version != cargo_metadata::semver::Version::new(0, 0, 0)
    }

    /// Look up a package by name, preferring the workspace member when a
    /// resolved dependency also has that name.
    pub fn get_package(&self, name: &str) -> Option<&Package> {
        self.metadata
            .packages
            .iter()
            .filter(|p| p.name.as_str() == name)
            .min_by_key(|p| !self.metadata.workspace_members.contains(&p.id))
    }

    /// Workspace members.
    pub fn workspace_members(&self) -> Vec<&Package> {
        self.metadata
            .workspace_members
            .iter()
            .filter_map(|id| self.metadata.packages.iter().find(|p| &p.id == id))
            .collect()
    }

    /// Root package (if any).
    pub fn root_package(&self) -> Option<&Package> {
        self.metadata.root_package()
    }

    /// Workspace name (from the root package or directory name).
    pub fn workspace_name(&self) -> &str {
        self.root_package()
            .map(|p| p.name.as_str())
            .unwrap_or_else(|| {
                self.workspace_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("workspace")
            })
    }

    /// Publishable workspace members in dependency order. This diagnostic
    /// view omits dev-only edges and packages outside the publishable set.
    pub fn topological_order(&self) -> Result<Vec<String>> {
        let packages = self.publishable_packages();
        let by_dir = packages
            .iter()
            .filter_map(|&pkg| Some((pkg.manifest_path.parent()?.as_std_path(), pkg)))
            .collect::<HashMap<_, _>>();
        let mut order = Vec::with_capacity(packages.len());
        let mut visited = HashSet::new();
        let mut visiting = HashSet::new();

        for package in packages {
            Self::visit_package(package, &by_dir, &mut visited, &mut visiting, &mut order)?;
        }
        Ok(order)
    }

    fn visit_package<'a>(
        package: &'a Package,
        by_dir: &HashMap<&Path, &'a Package>,
        visited: &mut HashSet<&'a str>,
        visiting: &mut HashSet<&'a str>,
        order: &mut Vec<String>,
    ) -> Result<()> {
        let name = package.name.as_str();
        if visited.contains(name) {
            return Ok(());
        }
        if !visiting.insert(name) {
            bail!("circular dependency detected involving {name}");
        }

        for path in publish_dependency_paths(package) {
            if let Some(dep) = by_dir.get(path) {
                Self::visit_package(dep, by_dir, visited, visiting, order)?;
            }
        }

        visiting.remove(name);
        visited.insert(name);
        order.push(name.to_owned());
        Ok(())
    }
}

/// Simplified package information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageInfo {
    /// Package name
    pub name: String,
    /// Package version
    pub version: String,
    /// Path to package manifest
    pub manifest_path: String,
    /// Whether this is a workspace member
    pub is_workspace_member: bool,
    /// List of registry names this package can be published to (empty = all)
    pub publish: Vec<String>,
}

impl From<&Package> for PackageInfo {
    fn from(pkg: &Package) -> Self {
        Self {
            name: pkg.name.to_string(),
            version: pkg.version.to_string(),
            manifest_path: pkg.manifest_path.to_string(),
            is_workspace_member: true, // Simplified
            publish: pkg.publish.clone().unwrap_or_default(),
        }
    }
}

/// Get the version from a `Cargo.toml` file.
pub fn get_version(manifest_path: &Path) -> Result<String> {
    let metadata = WorkspaceMetadata::load(manifest_path)?;

    if let Some(pkg) = metadata.root_package() {
        return Ok(pkg.version.to_string());
    }

    Err(anyhow::anyhow!("no root package found"))
}

/// Get the package name from a `Cargo.toml` file.
pub fn get_package_name(manifest_path: &Path) -> Result<String> {
    let metadata = WorkspaceMetadata::load(manifest_path)?;

    if let Some(pkg) = metadata.root_package() {
        return Ok(pkg.name.to_string());
    }

    Err(anyhow::anyhow!("no root package found"))
}

/// Check if a package name is valid for crates.io.
///
/// Rules:
/// - Non-empty
/// - Cannot start with a digit or hyphen
/// - Only ASCII lowercase letters, digits, hyphens, and underscores
pub fn is_valid_package_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first.is_ascii_digit() || first == '-' {
        return false;
    }
    let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    valid(first) && chars.all(valid)
}

/// All workspace member package names.
pub fn workspace_member_names(metadata: &WorkspaceMetadata) -> Vec<String> {
    metadata
        .workspace_members()
        .iter()
        .map(|p| p.name.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use serial_test::serial;
    use tempfile::tempdir;

    use super::*;

    fn write_fake_cargo(bin_dir: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            let path = bin_dir.join("cargo.cmd");
            fs::write(
                &path,
                "@echo off\r\necho %*>\"%SHIPPER_ARGS_LOG%\"\r\necho %CD%>\"%SHIPPER_CWD_LOG%\"\r\necho fake-stdout\r\necho fake-stderr 1>&2\r\nexit /b %SHIPPER_EXIT_CODE%\r\n",
            )
            .expect("write fake cargo");
            path
        }

        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;

            let path = bin_dir.join("cargo");
            fs::write(
                &path,
                "#!/usr/bin/env sh\nprintf '%s' \"$*\" >\"$SHIPPER_ARGS_LOG\"\npwd >\"$SHIPPER_CWD_LOG\"\necho fake-stdout\necho fake-stderr >&2\nexit \"${SHIPPER_EXIT_CODE:-0}\"\n",
            )
            .expect("write fake cargo");
            let mut perms = fs::metadata(&path).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).expect("chmod");
            path
        }
    }

    #[test]
    #[serial]
    fn cargo_publish_passes_flags_and_captures_output() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);

        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [
                (
                    "SHIPPER_CARGO_BIN",
                    Some(fake_cargo.to_str().expect("fake cargo utf8")),
                ),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().expect("utf8"))),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().expect("utf8"))),
                ("SHIPPER_EXIT_CODE", Some("7")),
            ],
            || {
                let out = cargo_publish(&ws, "my-crate", "private-reg", true, true, 50, None)
                    .expect("publish");

                assert_eq!(out.exit_code, 7);
                assert!(out.stdout_tail.contains("fake-stdout"));
                assert!(out.stderr_tail.contains("fake-stderr"));

                let args = fs::read_to_string(&args_log).expect("args");
                assert!(args.contains("publish"));
                assert!(args.contains("-p my-crate"));
                assert!(args.contains("--registry private-reg"));
                assert!(args.contains("--allow-dirty"));
                assert!(args.contains("--no-verify"));

                let cwd = fs::read_to_string(&cwd_log).expect("cwd");
                assert!(cwd.trim_end().ends_with("workspace"));
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_commands_pin_the_selected_registry_even_with_an_ambient_default() {
        let td = tempdir().expect("tempdir");
        let ws = td.path();
        let fake_cargo = write_fake_cargo(ws);
        let args_log = ws.join("args.txt");
        let cwd_log = ws.join("cwd.txt");

        temp_env::with_vars(
            [
                ("SHIPPER_CARGO_BIN", Some(fake_cargo.to_str().unwrap())),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().unwrap())),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().unwrap())),
                ("SHIPPER_EXIT_CODE", Some("0")),
                ("CARGO_REGISTRY_DEFAULT", Some("other-registry")),
            ],
            || {
                let args = || fs::read_to_string(&args_log).expect("cargo arguments");
                for registry in ["crates-io", "private-reg"] {
                    cargo_publish(ws, "demo", registry, false, false, 50, None).expect("publish");
                    assert_eq!(
                        args().trim(),
                        format!("publish -p demo --registry {registry}")
                    );

                    cargo_publish_dry_run_workspace(ws, registry, false, 50).expect("workspace");
                    assert_eq!(
                        args().trim(),
                        format!("publish --workspace --dry-run --registry {registry}")
                    );

                    cargo_publish_dry_run_package(ws, "demo", registry, false, 50)
                        .expect("package");
                    assert_eq!(
                        args().trim(),
                        format!("publish -p demo --dry-run --registry {registry}")
                    );

                    cargo_install_smoke(ws, "demo", "1.2.3", registry, ws, 50, None)
                        .expect("install");
                    let install = args();
                    assert!(install.starts_with("install demo --version=1.2.3 --root "));
                    assert!(
                        install
                            .trim_end()
                            .ends_with(&format!("--force --locked --registry {registry}"))
                    );
                    assert_eq!(install.matches("--registry").count(), 1);
                }
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_publish_errors_when_command_missing() {
        let td = tempdir().expect("tempdir");
        let missing = td.path().join("does-not-exist-cargo");

        temp_env::with_var(
            "SHIPPER_CARGO_BIN",
            Some(missing.to_str().expect("utf8")),
            || {
                let err = cargo_publish(td.path(), "x", "crates-io", false, false, 50, None)
                    .expect_err("must fail");
                assert!(format!("{err:#}").contains("failed to execute cargo publish"));
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_yank_passes_flags_and_captures_output() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);

        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [
                (
                    "SHIPPER_CARGO_BIN",
                    Some(fake_cargo.to_str().expect("fake cargo utf8")),
                ),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().expect("utf8"))),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().expect("utf8"))),
                ("SHIPPER_EXIT_CODE", Some("0")),
            ],
            || {
                let out =
                    cargo_yank(&ws, "my-crate", "1.2.3", "private-reg", 50, None).expect("yank");

                assert_eq!(out.exit_code, 0);
                assert!(out.stdout_tail.contains("fake-stdout"));

                let args = fs::read_to_string(&args_log).expect("args");
                assert!(args.contains("yank"));
                assert!(args.contains("my-crate"));
                assert!(args.contains("--version=1.2.3"));
                assert!(args.contains("--registry private-reg"));

                let cwd = fs::read_to_string(&cwd_log).expect("cwd");
                assert!(cwd.trim_end().ends_with("workspace"));
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_yank_pins_crates_io_registry() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);

        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [
                (
                    "SHIPPER_CARGO_BIN",
                    Some(fake_cargo.to_str().expect("fake cargo utf8")),
                ),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().expect("utf8"))),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().expect("utf8"))),
                ("SHIPPER_EXIT_CODE", Some("0")),
            ],
            || {
                let _ = cargo_yank(&ws, "my-crate", "0.1.0", "crates-io", 50, None).expect("yank");

                let args = fs::read_to_string(&args_log).expect("args");
                assert!(args.contains("--registry"));
                assert!(args.contains("crates-io"));
                assert!(args.contains("yank"));
                assert!(args.contains("--version=0.1.0"));
            },
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn smoke_install_never_converts_an_invalid_root_to_a_different_path() {
        use std::os::unix::ffi::OsStrExt;

        let td = tempdir().unwrap();
        let fake = write_fake_cargo(td.path());
        let args = td.path().join("args.txt");
        let root = td.path().join(std::ffi::OsStr::from_bytes(b"install-\xff"));
        temp_env::with_vars(
            [
                ("SHIPPER_CARGO_BIN", Some(fake.as_os_str())),
                ("SHIPPER_ARGS_LOG", Some(args.as_os_str())),
            ],
            || {
                let result =
                    cargo_install_smoke(td.path(), "demo", "0.1.0", "private", &root, 50, None);
                assert!(!args.exists(), "Cargo must not receive a lossy root");
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("smoke-install root must be valid UTF-8")
                );
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_commands_reject_empty_registry_before_spawning() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);
        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");
        temp_env::with_vars(
            [
                ("SHIPPER_CARGO_BIN", Some(fake_cargo.to_str().unwrap())),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().unwrap())),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().unwrap())),
                ("SHIPPER_EXIT_CODE", Some("0")),
            ],
            || {
                for registry in ["", " ", "\n"] {
                    let ws = td.path();
                    for result in [
                        cargo_yank(ws, "demo", "0.1.0", registry, 50, None),
                        cargo_publish(ws, "demo", registry, true, true, 50, None),
                        cargo_publish_dry_run_workspace(ws, registry, true, 50),
                        cargo_publish_dry_run_package(ws, "demo", registry, true, 50),
                        cargo_install_smoke(ws, "demo", "0.1.0", registry, ws, 50, None),
                    ] {
                        let error = result.expect_err("empty registry must be refused");
                        assert!(error.to_string().contains("explicit registry name"));
                    }
                    assert!(!args_log.exists(), "refusal must not start Cargo");
                }
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_yank_propagates_nonzero_exit_code() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);

        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [
                (
                    "SHIPPER_CARGO_BIN",
                    Some(fake_cargo.to_str().expect("fake cargo utf8")),
                ),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().expect("utf8"))),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().expect("utf8"))),
                ("SHIPPER_EXIT_CODE", Some("101")),
            ],
            || {
                let out =
                    cargo_yank(&ws, "my-crate", "1.2.3", "crates-io", 50, None).expect("spawn");
                assert_eq!(out.exit_code, 101);
                assert!(out.stderr_tail.contains("fake-stderr"));
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_publish_dry_run_package_passes_flags() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);

        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [
                (
                    "SHIPPER_CARGO_BIN",
                    Some(fake_cargo.to_str().expect("fake cargo utf8")),
                ),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().expect("utf8"))),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().expect("utf8"))),
                ("SHIPPER_EXIT_CODE", Some("0")),
            ],
            || {
                let out = cargo_publish_dry_run_package(&ws, "my-crate", "private-reg", true, 50)
                    .expect("dry-run");

                assert_eq!(out.exit_code, 0);
                let args = fs::read_to_string(&args_log).expect("args");
                assert!(args.contains("publish"));
                assert!(args.contains("-p my-crate"));
                assert!(args.contains("--dry-run"));
                assert!(args.contains("--registry private-reg"));
                assert!(args.contains("--allow-dirty"));
            },
        );
    }

    // ── redact_sensitive tests ──

    #[test]
    fn redact_authorization_bearer_header() {
        let input = "Authorization: Bearer cio_abc123secret";
        let out = redact_sensitive(input);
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
    fn redact_handles_empty_input() {
        assert_eq!(redact_sensitive(""), "");
    }

    #[test]
    fn redact_multiple_sensitive_patterns() {
        let input = "Authorization: Bearer tok123\nCARGO_REGISTRY_TOKEN=secret";
        let out = redact_sensitive(input);
        assert!(out.contains("Authorization: [REDACTED]"));
        assert!(out.contains("CARGO_REGISTRY_TOKEN=[REDACTED]"));
        assert!(!out.contains("tok123"));
        assert!(!out.contains("secret"));
    }

    #[test]
    fn tail_lines_redacts_sensitive_output() {
        let input = "line1\nline2\nAuthorization: Bearer secret_token\nline4";
        let result = tail_lines(input, 50);
        assert!(result.contains("Authorization: [REDACTED]"));
        assert!(!result.contains("secret_token"));
    }

    #[test]
    fn redact_mixed_case_authorization() {
        let input = "AUTHORIZATION: Bearer supersecret";
        let out = redact_sensitive(input);
        assert_eq!(out, "AUTHORIZATION: [REDACTED]");
        assert!(!out.contains("supersecret"));
    }

    #[test]
    fn redact_mixed_case_token() {
        let input = r#"Token = "mysecret""#;
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("mysecret"));
    }

    #[test]
    fn redact_non_ascii_near_sensitive_pattern_no_panic() {
        // Non-ASCII characters near the pattern should not cause a panic
        let input = "some data \u{00e9}\u{00f1} Authorization: Bearer secret123";
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("secret123"));
    }

    #[test]
    fn redaction_matches_output_sanitizer_contract() {
        let input = [
            "line one",
            "Authorization: Bearer secret_value",
            "CARGO_REGISTRIES_PRIVATE_REG_TOKEN=secret_value",
        ]
        .join("\n");

        assert_eq!(
            redact_sensitive(&input),
            shipper_output_sanitizer::redact_sensitive(&input)
        );
        assert_eq!(
            tail_lines(&input, 2),
            shipper_output_sanitizer::tail_lines(&input, 2)
        );
    }

    // ── Token redaction: position variants ──

    #[test]
    fn redact_token_at_start_of_output() {
        let input = "CARGO_REGISTRY_TOKEN=start_secret\nnormal line after";
        let out = redact_sensitive(input);
        assert!(out.starts_with("CARGO_REGISTRY_TOKEN=[REDACTED]"));
        assert!(!out.contains("start_secret"));
    }

    #[test]
    fn redact_token_at_end_of_output() {
        let input = "normal line\nCARGO_REGISTRY_TOKEN=end_secret";
        let out = redact_sensitive(input);
        assert!(out.ends_with("CARGO_REGISTRY_TOKEN=[REDACTED]"));
        assert!(!out.contains("end_secret"));
    }

    #[test]
    fn redact_bearer_at_start_of_output() {
        let input = "Authorization: Bearer first_tok\nother stuff";
        let out = redact_sensitive(input);
        assert!(out.starts_with("Authorization: [REDACTED]"));
        assert!(!out.contains("first_tok"));
    }

    #[test]
    fn redact_bearer_at_end_of_output() {
        let input = "stuff before\nAuthorization: Bearer last_tok";
        let out = redact_sensitive(input);
        assert!(out.ends_with("Authorization: [REDACTED]"));
        assert!(!out.contains("last_tok"));
    }

    #[test]
    fn redact_token_as_only_line() {
        let out = redact_sensitive("CARGO_REGISTRY_TOKEN=only");
        assert_eq!(out, "CARGO_REGISTRY_TOKEN=[REDACTED]");
    }

    // ── Multiple tokens in same output ──

    #[test]
    fn redact_three_different_token_types_multiline() {
        let input = "Authorization: Bearer bearer_secret\n\
                      CARGO_REGISTRY_TOKEN=env_secret\n\
                      CARGO_REGISTRIES_STAGING_TOKEN=staging_secret";
        let out = redact_sensitive(input);
        assert!(!out.contains("bearer_secret"));
        assert!(!out.contains("env_secret"));
        assert!(!out.contains("staging_secret"));
        assert_eq!(out.matches("[REDACTED]").count(), 3);
    }

    #[test]
    fn redact_same_token_type_repeated() {
        let input = "CARGO_REGISTRY_TOKEN=aaa\nsome stuff\nCARGO_REGISTRY_TOKEN=bbb";
        let out = redact_sensitive(input);
        assert!(!out.contains("aaa"));
        assert!(!out.contains("bbb"));
        assert_eq!(
            out,
            "CARGO_REGISTRY_TOKEN=[REDACTED]\nsome stuff\nCARGO_REGISTRY_TOKEN=[REDACTED]"
        );
    }

    #[test]
    fn redact_multiple_named_registries() {
        let input = "CARGO_REGISTRIES_ALPHA_TOKEN=tok_a\n\
                      CARGO_REGISTRIES_BETA_TOKEN=tok_b\n\
                      CARGO_REGISTRIES_GAMMA_TOKEN=tok_c";
        let out = redact_sensitive(input);
        assert!(!out.contains("tok_a"));
        assert!(!out.contains("tok_b"));
        assert!(!out.contains("tok_c"));
        assert_eq!(out.matches("[REDACTED]").count(), 3);
    }

    // ── Unicode in cargo output ──

    #[test]
    fn redact_preserves_cjk_characters() {
        let input = "コンパイル中: mycrate v1.0.0\n完了";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn redact_preserves_emoji_in_output() {
        let input = "🚀 Publishing crate 📦\n✅ Done!";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn redact_unicode_surrounding_bearer_token() {
        let input = "日本語テスト Authorization: Bearer abc_secret 中文テスト";
        let out = redact_sensitive(input);
        assert!(!out.contains("abc_secret"));
        assert!(out.contains("日本語テスト"));
        // Bearer redaction truncates after token, so 中文テスト is part of the token value
        assert!(out.contains("[REDACTED]"));
    }

    #[test]
    fn redact_accented_characters_preserved() {
        let input = "Résultat: réussi\nDéploiement terminé";
        let out = redact_sensitive(input);
        assert_eq!(out, input);
    }

    #[test]
    fn tail_lines_with_unicode_content() {
        let input = "first 日本語\nsecond émoji 🎉\nthird 中文";
        let out = tail_lines(input, 2);
        assert_eq!(out, "second émoji 🎉\nthird 中文");
    }

    // ── Very long output lines ──

    #[test]
    fn redact_very_long_line_no_token() {
        let long_line = "x".repeat(500_000);
        let out = redact_sensitive(&long_line);
        assert_eq!(out.len(), 500_000);
        assert_eq!(out, long_line);
    }

    #[test]
    fn redact_token_embedded_in_very_long_line() {
        let prefix = "a".repeat(200_000);
        let suffix = "b".repeat(200_000);
        let input = format!("{prefix} CARGO_REGISTRY_TOKEN=hidden {suffix}");
        let out = redact_sensitive(&input);
        assert!(!out.contains("hidden"));
        assert!(out.contains("[REDACTED]"));
    }

    #[test]
    fn tail_lines_with_very_long_lines() {
        let long = "y".repeat(100_000);
        let input = format!("short\n{long}\nlast");
        let out = tail_lines(&input, 2);
        assert!(out.contains(&long));
        assert!(out.contains("last"));
        assert!(!out.contains("short"));
    }

    // ── Empty output handling ──

    #[test]
    fn tail_lines_empty_string() {
        assert_eq!(tail_lines("", 10), "");
    }

    #[test]
    fn tail_lines_only_newlines() {
        let input = "\n\n\n";
        let out = tail_lines(input, 2);
        // .lines() yields three empty strings for "\n\n\n"
        assert!(out.lines().all(|l| l.is_empty()));
    }

    #[test]
    fn tail_lines_single_newline() {
        let out = tail_lines("\n", 5);
        // "\n".lines() yields one empty string
        assert_eq!(out, "\n");
    }

    #[test]
    fn redact_whitespace_only_input() {
        let input = "   \t  ";
        assert_eq!(redact_sensitive(input), input);
    }

    #[test]
    fn tail_lines_whitespace_only_lines() {
        let input = "  \n\t\n   ";
        let out = tail_lines(input, 2);
        assert_eq!(out, "\t\n   ");
    }

    // ── Timeout behavior ──

    #[test]
    #[serial]
    fn cargo_publish_with_timeout_captures_timed_out_flag() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");

        // Write a fake cargo that sleeps, ensuring it exceeds the timeout
        #[cfg(windows)]
        {
            let path = bin.join("cargo.cmd");
            fs::write(
                &path,
                "@echo off\r\nping -n 5 127.0.0.1 >nul\r\necho should-not-see\r\n",
            )
            .expect("write slow fake cargo");
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = bin.join("cargo");
            fs::write(&path, "#!/usr/bin/env sh\nsleep 10\necho should-not-see\n")
                .expect("write slow fake cargo");
            let mut perms = fs::metadata(&path).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).expect("chmod");
        }

        let fake_cargo_path = if cfg!(windows) {
            bin.join("cargo.cmd")
        } else {
            bin.join("cargo")
        };

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [(
                "SHIPPER_CARGO_BIN",
                Some(fake_cargo_path.to_str().expect("utf8")),
            )],
            || {
                let out = cargo_publish(
                    &ws,
                    "test-crate",
                    "crates-io",
                    false,
                    false,
                    50,
                    Some(Duration::from_secs(1)),
                )
                .expect("publish with timeout");

                assert!(out.timed_out, "expected timed_out flag to be set");
                assert_eq!(out.exit_code, -1);
                assert!(out.stderr_tail.contains("timed out"));
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_publish_no_timeout_completes_normally() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);

        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [
                (
                    "SHIPPER_CARGO_BIN",
                    Some(fake_cargo.to_str().expect("utf8")),
                ),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().expect("utf8"))),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().expect("utf8"))),
                ("SHIPPER_EXIT_CODE", Some("0")),
            ],
            || {
                let out = cargo_publish(&ws, "crate-x", "crates-io", false, false, 50, None)
                    .expect("publish");
                assert!(!out.timed_out, "should not time out");
                assert_eq!(out.exit_code, 0);
            },
        );
    }

    // ── Environment variable resolution / cargo_program ──

    #[test]
    #[serial]
    fn cargo_program_uses_env_override() {
        temp_env::with_var("SHIPPER_CARGO_BIN", Some("/custom/cargo"), || {
            assert_eq!(cargo_program(), "/custom/cargo");
        });
    }

    #[test]
    #[serial]
    fn cargo_program_defaults_to_cargo() {
        temp_env::with_var("SHIPPER_CARGO_BIN", None::<&str>, || {
            assert_eq!(cargo_program(), "cargo");
        });
    }

    #[test]
    #[serial]
    fn cargo_program_with_empty_env_uses_empty_string() {
        // Empty string is a valid env value; cargo_program returns it as-is
        temp_env::with_var("SHIPPER_CARGO_BIN", Some(""), || {
            assert_eq!(cargo_program(), "");
        });
    }

    // ── Dry-run workspace variant ──

    #[test]
    #[serial]
    fn cargo_publish_dry_run_workspace_passes_flags() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);

        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [
                (
                    "SHIPPER_CARGO_BIN",
                    Some(fake_cargo.to_str().expect("utf8")),
                ),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().expect("utf8"))),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().expect("utf8"))),
                ("SHIPPER_EXIT_CODE", Some("0")),
            ],
            || {
                let out =
                    cargo_publish_dry_run_workspace(&ws, "my-reg", true, 50).expect("dry-run ws");

                assert_eq!(out.exit_code, 0);
                let args = fs::read_to_string(&args_log).expect("args");
                assert!(args.contains("publish"));
                assert!(args.contains("--workspace"));
                assert!(args.contains("--dry-run"));
                assert!(args.contains("--registry my-reg"));
                assert!(args.contains("--allow-dirty"));
            },
        );
    }

    #[test]
    #[serial]
    fn cargo_publish_dry_run_workspace_errors_when_command_missing() {
        let td = tempdir().expect("tempdir");
        let missing = td.path().join("nonexistent-cargo");

        temp_env::with_var(
            "SHIPPER_CARGO_BIN",
            Some(missing.to_str().expect("utf8")),
            || {
                let err = cargo_publish_dry_run_workspace(td.path(), "crates-io", false, 50)
                    .expect_err("must fail");
                assert!(format!("{err:#}").contains("failed to execute cargo publish"));
            },
        );
    }

    // ── Dry-run package variant additional tests ──

    #[test]
    #[serial]
    fn cargo_publish_dry_run_package_errors_when_command_missing() {
        let td = tempdir().expect("tempdir");
        let missing = td.path().join("nonexistent-cargo");

        temp_env::with_var(
            "SHIPPER_CARGO_BIN",
            Some(missing.to_str().expect("utf8")),
            || {
                let err = cargo_publish_dry_run_package(td.path(), "pkg", "crates-io", false, 50)
                    .expect_err("must fail");
                let msg = format!("{err:#}");
                assert!(msg.contains("failed to execute cargo publish --dry-run -p pkg"));
            },
        );
    }

    // ── Output line truncation via tail_lines ──

    #[test]
    fn tail_lines_truncates_to_requested_count() {
        let lines: Vec<String> = (0..100).map(|i| format!("line {i}")).collect();
        let input = lines.join("\n");
        let out = tail_lines(&input, 5);
        assert_eq!(out.lines().count(), 5);
        assert!(out.contains("line 95"));
        assert!(out.contains("line 99"));
        assert!(!out.contains("line 94"));
    }

    #[test]
    fn tail_lines_one_line_requested() {
        let input = "first\nsecond\nthird";
        let out = tail_lines(input, 1);
        assert_eq!(out, "third");
    }

    #[test]
    fn tail_lines_redacts_token_in_last_line() {
        let input = "safe1\nsafe2\nCARGO_REGISTRY_TOKEN=leaked";
        let out = tail_lines(input, 2);
        assert!(!out.contains("leaked"));
        assert!(out.contains("CARGO_REGISTRY_TOKEN=[REDACTED]"));
    }

    #[test]
    fn tail_lines_token_outside_window_not_visible() {
        let input = "CARGO_REGISTRY_TOKEN=secret\nsafe1\nsafe2";
        let out = tail_lines(input, 2);
        assert!(!out.contains("secret"));
        assert!(!out.contains("CARGO_REGISTRY_TOKEN"));
        assert_eq!(out, "safe1\nsafe2");
    }

    // ── Error message patterns ──

    #[test]
    fn redact_token_in_error_message_context() {
        let input =
            "error: failed to publish: token = \"cio_leakedsecret\" was rejected by registry";
        let out = redact_sensitive(input);
        assert!(!out.contains("cio_leakedsecret"));
        assert!(out.contains("[REDACTED]"));
    }

    #[test]
    fn redact_bearer_in_http_error() {
        let input =
            "error: HTTP 403 Forbidden\nAuthorization: Bearer expired_tok_abc\nBody: access denied";
        let out = redact_sensitive(input);
        assert!(!out.contains("expired_tok_abc"));
        assert!(out.contains("error: HTTP 403 Forbidden"));
        assert!(out.contains("Body: access denied"));
    }

    #[test]
    fn redact_registry_token_in_debug_output() {
        let input = "debug: env CARGO_REGISTRY_TOKEN=cio_debug_tok resolved from environment";
        let out = redact_sensitive(input);
        assert!(!out.contains("cio_debug_tok"));
        assert!(out.contains("[REDACTED]"));
    }

    // ── CargoOutput struct behavior ──

    #[test]
    fn cargo_output_default_fields() {
        let out = CargoOutput {
            exit_code: 0,
            stdout_tail: String::new(),
            stderr_tail: String::new(),
            duration: Duration::from_secs(0),
            timed_out: false,
        };
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout_tail.is_empty());
        assert!(out.stderr_tail.is_empty());
        assert!(!out.timed_out);
    }

    #[test]
    fn cargo_output_clone_is_independent() {
        let out = CargoOutput {
            exit_code: 42,
            stdout_tail: "hello".to_string(),
            stderr_tail: "world".to_string(),
            duration: Duration::from_millis(500),
            timed_out: true,
        };
        let cloned = out.clone();
        assert_eq!(cloned.exit_code, out.exit_code);
        assert_eq!(cloned.stdout_tail, out.stdout_tail);
        assert_eq!(cloned.stderr_tail, out.stderr_tail);
        assert_eq!(cloned.timed_out, out.timed_out);
    }

    #[test]
    fn cargo_output_debug_format() {
        let out = CargoOutput {
            exit_code: 1,
            stdout_tail: "out".to_string(),
            stderr_tail: "err".to_string(),
            duration: Duration::from_secs(1),
            timed_out: false,
        };
        let debug = format!("{out:?}");
        assert!(debug.contains("CargoOutput"));
        assert!(debug.contains("exit_code: 1"));
    }

    // ── Redaction idempotency ──

    #[test]
    fn redact_is_idempotent_bearer() {
        let input = "Authorization: Bearer secret_value";
        let once = redact_sensitive(input);
        let twice = redact_sensitive(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn redact_is_idempotent_env_token() {
        let input = "CARGO_REGISTRY_TOKEN=secret";
        let once = redact_sensitive(input);
        let twice = redact_sensitive(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn redact_is_idempotent_token_assignment() {
        let input = r#"token = "secret_value""#;
        let once = redact_sensitive(input);
        let twice = redact_sensitive(&once);
        assert_eq!(once, twice);
    }

    // ── Non-default exit codes ──

    #[test]
    #[serial]
    fn cargo_publish_captures_nonzero_exit_code() {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let fake_cargo = write_fake_cargo(&bin);

        let args_log = td.path().join("args.txt");
        let cwd_log = td.path().join("cwd.txt");

        let ws = td.path().join("workspace");
        fs::create_dir_all(&ws).expect("mkdir ws");

        temp_env::with_vars(
            [
                (
                    "SHIPPER_CARGO_BIN",
                    Some(fake_cargo.to_str().expect("utf8")),
                ),
                ("SHIPPER_ARGS_LOG", Some(args_log.to_str().expect("utf8"))),
                ("SHIPPER_CWD_LOG", Some(cwd_log.to_str().expect("utf8"))),
                ("SHIPPER_EXIT_CODE", Some("101")),
            ],
            || {
                let out = cargo_publish(&ws, "crate-a", "crates-io", false, false, 50, None)
                    .expect("publish");
                assert_eq!(out.exit_code, 101);
                assert!(!out.timed_out);
            },
        );
    }

    // ── tail_lines with output_lines = 0 (edge case for output truncation) ──

    #[test]
    fn tail_lines_zero_returns_empty() {
        let input = "line1\nline2\nline3";
        assert_eq!(tail_lines(input, 0), "");
    }

    // ── Redaction with special characters in token values ──

    #[test]
    fn redact_token_with_special_chars() {
        let input = "CARGO_REGISTRY_TOKEN=abc!@#$%^&*()_+-=[]{}|;:',.<>?/";
        let out = redact_sensitive(input);
        assert_eq!(out, "CARGO_REGISTRY_TOKEN=[REDACTED]");
    }

    #[test]
    fn redact_bearer_with_base64_padding() {
        let input = "Authorization: Bearer eyJhbGciOiJSUzI1NiJ9.payload.sig==";
        let out = redact_sensitive(input);
        assert_eq!(out, "Authorization: [REDACTED]");
    }

    #[test]
    fn redact_token_value_with_newline_escapes() {
        // Token value should not contain literal newlines, but escaped ones may appear
        let input = r#"token = "secret\nwith\nescapes""#;
        let out = redact_sensitive(input);
        assert!(out.contains("[REDACTED]"));
        assert!(!out.contains("secret\\nwith"));
    }

    // ── Absorbed from shipper-cargo: is_valid_package_name ──

    #[test]
    fn is_valid_package_name_valid() {
        assert!(is_valid_package_name("my-crate"));
        assert!(is_valid_package_name("my_crate"));
        assert!(is_valid_package_name("mycrate"));
        assert!(is_valid_package_name("my-crate-123"));
        assert!(is_valid_package_name("a"));
    }

    #[test]
    fn is_valid_package_name_invalid() {
        assert!(!is_valid_package_name(""));
        assert!(!is_valid_package_name("123-crate")); // starts with digit
        assert!(!is_valid_package_name("-crate")); // starts with hyphen
        assert!(!is_valid_package_name("MyCrate")); // uppercase
        assert!(!is_valid_package_name("my.crate")); // dot not allowed
        assert!(!is_valid_package_name("my crate")); // space not allowed
    }

    #[test]
    fn is_valid_package_name_underscore_start() {
        assert!(is_valid_package_name("_"));
        assert!(is_valid_package_name("__"));
        assert!(is_valid_package_name("_my_crate"));
    }

    #[test]
    fn is_valid_package_name_mixed_separators() {
        assert!(is_valid_package_name("my-cool_crate"));
        assert!(is_valid_package_name("a-b_c"));
    }

    #[test]
    fn is_valid_package_name_numbers_after_first() {
        assert!(is_valid_package_name("a123"));
        assert!(is_valid_package_name("crate99"));
        assert!(is_valid_package_name("my-123-crate"));
    }

    #[test]
    fn is_valid_package_name_trailing_hyphen() {
        assert!(is_valid_package_name("crate-"));
    }

    #[test]
    fn is_valid_package_name_trailing_underscore() {
        assert!(is_valid_package_name("crate_"));
    }

    #[test]
    fn is_valid_package_name_rejects_uppercase_variants() {
        assert!(!is_valid_package_name("MyPackage"));
        assert!(!is_valid_package_name("ALLCAPS"));
        assert!(!is_valid_package_name("camelCase"));
    }

    #[test]
    fn is_valid_package_name_rejects_special_characters() {
        assert!(!is_valid_package_name("my@crate"));
        assert!(!is_valid_package_name("my!crate"));
        assert!(!is_valid_package_name("my#crate"));
        assert!(!is_valid_package_name("my$crate"));
        assert!(!is_valid_package_name("my/crate"));
        assert!(!is_valid_package_name("my\\crate"));
        assert!(!is_valid_package_name("my+crate"));
        assert!(!is_valid_package_name("my crate"));
    }

    #[test]
    fn is_valid_package_name_single_underscore() {
        assert!(is_valid_package_name("_"));
    }

    #[test]
    fn is_valid_package_name_rejects_unicode() {
        assert!(!is_valid_package_name("my-crête"));
        assert!(!is_valid_package_name("日本語"));
        assert!(!is_valid_package_name("café"));
    }

    #[test]
    fn is_valid_package_name_max_length_valid() {
        let name = "a".repeat(100);
        assert!(is_valid_package_name(&name));
    }

    #[test]
    fn is_valid_package_name_consecutive_hyphens() {
        assert!(is_valid_package_name("my--crate"));
    }

    #[test]
    fn is_valid_package_name_consecutive_underscores() {
        assert!(is_valid_package_name("my__crate"));
    }

    // ── Absorbed from shipper-cargo: PackageInfo ──

    #[test]
    fn package_info_from_package() {
        let info = PackageInfo {
            name: "test".to_string(),
            version: "1.0.0".to_string(),
            manifest_path: "Cargo.toml".to_string(),
            is_workspace_member: true,
            publish: vec![],
        };

        assert_eq!(info.name, "test");
        assert_eq!(info.version, "1.0.0");
    }

    #[test]
    fn package_info_serialization() {
        let info = PackageInfo {
            name: "my-crate".to_string(),
            version: "2.0.0".to_string(),
            manifest_path: "/path/to/Cargo.toml".to_string(),
            is_workspace_member: true,
            publish: vec!["crates-io".to_string()],
        };

        let json = serde_json::to_string(&info).expect("serialize");
        assert!(json.contains("\"name\":\"my-crate\""));
        assert!(json.contains("\"version\":\"2.0.0\""));
    }

    #[test]
    fn package_info_deserialization_roundtrip() {
        let info = PackageInfo {
            name: "my-crate".to_string(),
            version: "2.0.0".to_string(),
            manifest_path: "/path/to/Cargo.toml".to_string(),
            is_workspace_member: true,
            publish: vec!["crates-io".to_string()],
        };

        let json = serde_json::to_string(&info).expect("serialize");
        let deserialized: PackageInfo = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(deserialized.name, info.name);
        assert_eq!(deserialized.version, info.version);
        assert_eq!(deserialized.manifest_path, info.manifest_path);
        assert_eq!(deserialized.is_workspace_member, info.is_workspace_member);
        assert_eq!(deserialized.publish, info.publish);
    }

    #[test]
    fn package_info_empty_publish_means_all_registries() {
        let info = PackageInfo {
            name: "my-crate".to_string(),
            version: "1.0.0".to_string(),
            manifest_path: "Cargo.toml".to_string(),
            is_workspace_member: true,
            publish: vec![],
        };
        assert!(info.publish.is_empty());
    }

    #[test]
    fn package_info_multiple_registries() {
        let info = PackageInfo {
            name: "my-crate".to_string(),
            version: "1.0.0".to_string(),
            manifest_path: "Cargo.toml".to_string(),
            is_workspace_member: false,
            publish: vec!["crates-io".to_string(), "my-registry".to_string()],
        };
        assert_eq!(info.publish.len(), 2);
        assert!(!info.is_workspace_member);
    }

    #[test]
    fn package_info_pretty_json_roundtrip() {
        let info = PackageInfo {
            name: "complex-name_123".to_string(),
            version: "0.1.0-beta.1".to_string(),
            manifest_path: "crates/foo/Cargo.toml".to_string(),
            is_workspace_member: true,
            publish: vec![],
        };
        let pretty = serde_json::to_string_pretty(&info).expect("pretty serialize");
        let back: PackageInfo = serde_json::from_str(&pretty).expect("deserialize");
        assert_eq!(back.name, info.name);
        assert_eq!(back.version, info.version);
    }

    #[test]
    fn package_info_with_empty_fields() {
        let info = PackageInfo {
            name: String::new(),
            version: String::new(),
            manifest_path: String::new(),
            is_workspace_member: false,
            publish: vec![],
        };
        let json = serde_json::to_string(&info).expect("serialize");
        let back: PackageInfo = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.name, "");
        assert_eq!(back.version, "");
    }

    #[test]
    fn package_info_json_contains_all_fields() {
        let info = PackageInfo {
            name: "test-pkg".to_string(),
            version: "1.0.0".to_string(),
            manifest_path: "/some/path/Cargo.toml".to_string(),
            is_workspace_member: false,
            publish: vec!["custom-registry".to_string()],
        };
        let json = serde_json::to_string(&info).expect("serialize");
        assert!(json.contains("\"is_workspace_member\":false"));
        assert!(json.contains("\"publish\":[\"custom-registry\"]"));
    }

    // Cargo runs this test from the package directory in both the checkout
    // and the standalone .crate. Only the checkout includes the CLI facade.
    // Serialize with fixtures that temporarily replace Cargo's home or PATH.
    #[test]
    #[serial]
    fn workspace_metadata_loads_current_workspace() {
        let metadata = WorkspaceMetadata::load_from_current_dir().expect("load metadata");
        let current = metadata
            .workspace_members()
            .into_iter()
            .find(|package| package.name.as_str() == env!("CARGO_PKG_NAME"))
            .expect("the tested crate must be a workspace member");
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert_eq!(
            current.manifest_path.as_std_path().canonicalize().unwrap(),
            manifest.canonicalize().unwrap()
        );
        assert!(metadata.workspace_root().join("Cargo.toml").is_file());
    }

    fn write_manifest(dir: &Path, name: &str, version: &str, extra: &str) {
        fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n{extra}\n"
            ),
        )
        .unwrap();
    }

    // This workspace uses only local dependencies. It exercises real Cargo
    // metadata even with an empty, offline CARGO_HOME.
    fn metadata_fixture() -> tempfile::TempDir {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            r#"[workspace]
members = ["app", "middle", "core", "private", "placeholder"]
exclude = ["external"]
resolver = "3"
"#,
        )
        .unwrap();
        for (name, version, extra) in [
            (
                "app",
                "0.1.0",
                r#"
[dependencies]
middle = { path = "../middle" }
external = { path = "../external" }
[dev-dependencies]
private = { path = "../private" }
"#,
            ),
            (
                "middle",
                "0.1.0",
                r#"
[build-dependencies]
renamed = { package = "core", path = "../core" }
"#,
            ),
            (
                "core",
                "0.1.0",
                r#"
[dev-dependencies]
app = { path = "../app" }
"#,
            ),
            ("external", "0.1.0", ""),
            ("private", "0.1.0", "publish = false"),
            ("placeholder", "0.0.0", ""),
        ] {
            let package = dir.path().join(name);
            fs::create_dir_all(package.join("src")).unwrap();
            fs::write(package.join("src/lib.rs"), "").unwrap();
            write_manifest(&package, name, version, extra);
        }
        dir
    }

    #[test]
    #[serial]
    fn load_metadata_returns_valid_metadata() {
        let dir = metadata_fixture();
        let metadata = load_metadata(&dir.path().join("Cargo.toml")).unwrap();
        assert_eq!(metadata.workspace_members.len(), 5);
        assert_eq!(metadata.packages.len(), 6);
        assert!(metadata.resolve.is_some());
    }

    #[test]
    #[serial]
    fn workspace_metadata_distinguishes_members_from_resolved_dependencies() {
        let dir = metadata_fixture();
        let metadata = WorkspaceMetadata::load(&dir.path().join("Cargo.toml")).unwrap();
        assert_eq!(
            metadata.workspace_root().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        assert_eq!(
            metadata.workspace_name(),
            dir.path().file_name().unwrap().to_str().unwrap()
        );
        assert!(metadata.root_package().is_none());
        assert!(metadata.get_package("missing").is_none());
        assert_eq!(metadata.all_packages().len(), 6);
        let mut members = workspace_member_names(&metadata);
        members.sort();
        assert_eq!(members, ["app", "core", "middle", "placeholder", "private"]);
        let external = metadata.get_package("external").unwrap();
        assert!(!metadata.is_publishable(external));
        let mut publishable = metadata
            .publishable_packages()
            .into_iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>();
        publishable.sort();
        assert_eq!(publishable, ["app", "core", "middle"]);
    }

    #[test]
    #[serial]
    fn workspace_metadata_topological_order() {
        let dir = metadata_fixture();
        let metadata = WorkspaceMetadata::load(&dir.path().join("Cargo.toml")).unwrap();
        // The renamed build dependency orders core first. Its dev dependency
        // on app must not create a cycle or pull in a private dependency.
        assert_eq!(
            metadata.topological_order().unwrap(),
            ["core", "middle", "app"]
        );
    }

    #[test]
    #[serial]
    fn workspace_metadata_resolves_namesakes_by_path_and_keeps_optional_edges() {
        let dir = metadata_fixture();
        // The external app is older. Resolving the alias by name would
        // create a false cycle back to the workspace app.
        write_manifest(&dir.path().join("external"), "app", "0.0.1", "");
        write_manifest(
            &dir.path().join("core"),
            "core",
            "0.1.0",
            r#"[dependencies]
older = { package = "app", path = "../external" }
"#,
        );
        write_manifest(
            &dir.path().join("app"),
            "app",
            "0.1.0",
            r#"[dependencies]
middle = { path = "../middle", optional = true }
"#,
        );
        let mut metadata = WorkspaceMetadata::load(&dir.path().join("Cargo.toml")).unwrap();
        // Cargo does not guarantee which namesake appears first.
        metadata
            .metadata
            .packages
            .sort_by_key(|p| (p.version.clone(), p.name.clone()));
        let app = metadata.get_package("app").unwrap();
        assert!(metadata.is_publishable(app));
        assert_eq!(app.version.to_string(), "0.1.0");
        assert_eq!(
            metadata.topological_order().unwrap(),
            ["core", "middle", "app"]
        );
    }

    #[test]
    #[serial]
    fn load_metadata_fails_for_nonexistent_path() {
        let dir = tempdir().unwrap();
        let error = load_metadata(&dir.path().join("Cargo.toml")).unwrap_err();
        assert_eq!(error.to_string(), "failed to execute cargo metadata");
    }

    // ── Absorbed proptests ──

    mod proptests_absorbed {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn valid_package_name_only_has_valid_chars(
                name in "[a-z_][a-z0-9_-]{0,30}",
            ) {
                prop_assert!(is_valid_package_name(&name));
            }

            #[test]
            fn package_name_starting_with_digit_is_invalid(
                rest in "[a-z0-9_-]{0,20}",
                digit in proptest::char::range('0', '9'),
            ) {
                let name = format!("{digit}{rest}");
                prop_assert!(!is_valid_package_name(&name));
            }

            #[test]
            fn package_name_starting_with_hyphen_is_invalid(
                rest in "[a-z0-9_-]{0,20}",
            ) {
                let name = format!("-{rest}");
                prop_assert!(!is_valid_package_name(&name));
            }

            #[test]
            fn package_name_with_uppercase_is_invalid(
                prefix in "[a-z_][a-z0-9_-]{0,10}",
                upper in "[A-Z]",
                suffix in "[a-z0-9_-]{0,10}",
            ) {
                let name = format!("{prefix}{upper}{suffix}");
                prop_assert!(!is_valid_package_name(&name));
            }

            #[test]
            fn package_info_serde_roundtrip(
                name in "[a-z][a-z0-9_-]{0,20}",
                version in "[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}",
                manifest in "\\PC{1,50}",
                is_member in any::<bool>(),
            ) {
                let info = PackageInfo {
                    name: name.clone(),
                    version: version.clone(),
                    manifest_path: manifest.clone(),
                    is_workspace_member: is_member,
                    publish: vec![],
                };
                let json = serde_json::to_string(&info).unwrap();
                let back: PackageInfo = serde_json::from_str(&json).unwrap();
                prop_assert_eq!(&back.name, &name);
                prop_assert_eq!(&back.version, &version);
                prop_assert_eq!(&back.manifest_path, &manifest);
                prop_assert_eq!(back.is_workspace_member, is_member);
                prop_assert!(back.publish.is_empty());
            }

            #[test]
            fn package_info_with_registries_roundtrip(
                reg_count in 0usize..5,
                name in "[a-z][a-z0-9-]{0,10}",
            ) {
                let registries: Vec<String> = (0..reg_count)
                    .map(|i| format!("registry-{i}"))
                    .collect();
                let info = PackageInfo {
                    name,
                    version: "1.0.0".to_string(),
                    manifest_path: "Cargo.toml".to_string(),
                    is_workspace_member: true,
                    publish: registries.clone(),
                };
                let json = serde_json::to_string(&info).unwrap();
                let back: PackageInfo = serde_json::from_str(&json).unwrap();
                prop_assert_eq!(back.publish.len(), registries.len());
                prop_assert_eq!(&back.publish, &registries);
            }

            #[test]
            fn is_valid_package_name_rejects_any_non_ascii(
                prefix in "[a-z_][a-z0-9_-]{0,5}",
                ch in proptest::char::range('\u{0080}', '\u{FFFF}'),
                suffix in "[a-z0-9_-]{0,5}",
            ) {
                let name = format!("{prefix}{ch}{suffix}");
                prop_assert!(!is_valid_package_name(&name));
            }

            #[test]
            fn package_info_json_always_contains_name(
                name in "[a-z][a-z0-9-]{0,15}",
            ) {
                let info = PackageInfo {
                    name: name.clone(),
                    version: "1.0.0".to_string(),
                    manifest_path: "Cargo.toml".to_string(),
                    is_workspace_member: true,
                    publish: vec![],
                };
                let json = serde_json::to_string(&info).unwrap();
                prop_assert!(json.contains(&name));
            }
        }
    }

    // ── Absorbed snapshot tests ──

    mod snapshot_tests_absorbed {
        use super::*;
        use insta::{assert_debug_snapshot, assert_yaml_snapshot};

        #[test]
        fn snapshot_package_info_simple() {
            let info = PackageInfo {
                name: "shipper-cargo".to_string(),
                version: "0.3.0".to_string(),
                manifest_path: "crates/shipper-cargo/Cargo.toml".to_string(),
                is_workspace_member: true,
                publish: vec![],
            };
            assert_yaml_snapshot!(info);
        }

        #[test]
        fn snapshot_package_info_with_registries() {
            let info = PackageInfo {
                name: "my-private-crate".to_string(),
                version: "1.2.3-beta.1".to_string(),
                manifest_path: "crates/my-private-crate/Cargo.toml".to_string(),
                is_workspace_member: false,
                publish: vec!["crates-io".to_string(), "my-private-registry".to_string()],
            };
            assert_yaml_snapshot!(info);
        }

        #[test]
        fn snapshot_valid_package_names() {
            let names = vec!["my-crate", "my_crate", "a", "_private", "crate-with-123"];
            let results: Vec<(&str, bool)> = names
                .into_iter()
                .map(|n| (n, is_valid_package_name(n)))
                .collect();
            assert_debug_snapshot!(results);
        }

        #[test]
        fn snapshot_invalid_package_names() {
            let names = vec![
                "",
                "123-start",
                "-hyphen-start",
                "MyCrate",
                "my.crate",
                "my crate",
                "my@crate",
            ];
            let results: Vec<(&str, bool)> = names
                .into_iter()
                .map(|n| (n, is_valid_package_name(n)))
                .collect();
            assert_debug_snapshot!(results);
        }

        #[test]
        fn snapshot_package_info_prerelease_version() {
            let info = PackageInfo {
                name: "my-alpha-crate".to_string(),
                version: "0.0.1-alpha.0+build.123".to_string(),
                manifest_path: "crates/my-alpha-crate/Cargo.toml".to_string(),
                is_workspace_member: true,
                publish: vec![],
            };
            assert_yaml_snapshot!(info);
        }
    }
}

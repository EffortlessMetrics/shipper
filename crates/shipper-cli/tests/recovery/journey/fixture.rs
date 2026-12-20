//! All Cargo publishing is intercepted outside the source and recovery trees.
//! The registry derives visibility from that external ledger.
use super::*;
use std::env;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, atomic::AtomicBool, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tiny_http::{Method, Request, Response, Server};

const TIMEOUT: Duration = Duration::from_secs(20);
const SENTINEL: &str = "fixture-journey-token-unused-outside-loopback";

fn isolated(program: &str, root: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd).env_clear();
    for key in [
        "PATH",
        "HOME",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
        "LD_LIBRARY_PATH",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("CARGO_HOME", root.join("home"))
        .env("CARGO_NET_OFFLINE", "true")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("NO_COLOR", "1");
    cmd
}

fn bounded(cmd: Command, success: bool) -> Result<Output> {
    let out = assert_cmd::Command::from_std(cmd)
        .timeout(TIMEOUT)
        .output()?;
    for stream in [&out.stdout, &out.stderr] {
        ensure!(
            !String::from_utf8_lossy(stream).contains(SENTINEL),
            "credential in output"
        );
    }
    ensure!(
        out.status.code() == Some(if success { 0 } else { 1 }),
        "{out:?}"
    );
    Ok(out)
}

pub(super) fn setup(root: &Path) -> Result<String> {
    let source = root.join("source");
    fs::create_dir(&source)?;
    fs::write(
        source.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"a-app\", \"mid\", \"z-base\"]\n",
    )?;
    fs::write(source.join(".gitignore"), "/target/\n/.shipper/\n")?;
    for (index, name) in PACKAGES.iter().enumerate() {
        let dir = source.join(name);
        fs::create_dir_all(dir.join("src"))?;
        fs::write(dir.join("src/lib.rs"), "pub fn label() {}\n")?;
        let mut manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\nlicense = \"MIT\"\ndescription = \"Journey fixture\"\n"
        );
        if index > 0 {
            let dep = PACKAGES[index - 1];
            manifest.push_str(&format!(
                "[dependencies]\n{dep} = {{ version = \"0.1.0\", path = \"../{dep}\" }}\n"
            ));
        }
        fs::write(dir.join("Cargo.toml"), manifest)?;
    }
    let run = |program: &str, args: &[&str]| {
        let mut cmd = isolated(program, root, &source);
        cmd.args(args);
        bounded(cmd, true)
    };
    run(env!("CARGO"), &["generate-lockfile", "--offline"])?;
    run("git", &["init", "-q", "--initial-branch=main"])?;
    run("git", &["add", "."])?;
    run(
        "git",
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "release source",
        ],
    )?;
    run(
        env!("CARGO"),
        &[
            "package",
            "--workspace",
            "--locked",
            "--offline",
            "--no-verify",
        ],
    )?;
    for name in PACKAGES {
        ensure!(
            source
                .join(format!("target/package/{name}-0.1.0.crate"))
                .is_file()
        );
    }
    let bin = root.join("bin");
    fs::create_dir(&bin)?;
    let proxy = bin.join("cargo");
    fs::write(
        &proxy,
        r#"#!/bin/sh
set -eu
case "$1" in
    publish)
        case " $* " in
            *" --dry-run "*)
                printf '%s\n' "$*" >> "$AUDITS"
                echo 'workspace dry run'
                exit "${AUDIT_EXIT:-0}" ;;
            *) printf '%s\n' "$*" >> "$LEDGER" ;;
        esac ;;
    metadata|locate-project|-V|--version) exec "$REAL_CARGO" "$@" ;;
    *) echo "unexpected Cargo command: $1" >&2; exit 31 ;;
esac
"#,
    )?;
    fs::set_permissions(proxy, fs::Permissions::from_mode(0o755))?;
    Ok(
        String::from_utf8(run("git", &["rev-parse", "HEAD"])?.stdout)?
            .trim()
            .into(),
    )
}

pub(super) fn checkout(root: &Path, name: &str, commit: &str) -> Result<PathBuf> {
    let mut clone = isolated("git", root, root);
    clone.args(["clone", "--no-local", "-q", "source", name]);
    bounded(clone, true)?;
    let dest = root.join(name);
    let mut current = isolated("git", root, &dest);
    current.args(["rev-parse", "HEAD"]);
    ensure!(String::from_utf8(bounded(current, true)?.stdout)?.trim() == commit);
    ensure!(!dest.join(".shipper").exists());
    super::super::transfer_release_artifact(&root.join("source/.shipper"), &dest.join(".shipper"));
    Ok(dest)
}

pub(super) fn evidence(dir: &Path) -> Result<std::collections::BTreeMap<PathBuf, Vec<u8>>> {
    let mut files = std::collections::BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_file(),
            "unexpected evidence entry {entry:?}"
        );
        let bytes = fs::read(entry.path())?;
        ensure!(
            !String::from_utf8_lossy(&bytes).contains(SENTINEL),
            "credential in {:?}",
            entry.file_name()
        );
        files.insert(PathBuf::from(entry.file_name()), bytes);
    }
    Ok(files)
}

pub(super) struct Registry {
    server: Arc<Server>,
    worker: Option<JoinHandle<Result<()>>>,
    held: mpsc::Receiver<Request>,
    pub(super) url: String,
    pub(super) offline: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<(String, u16)>>>,
    root: PathBuf,
}

impl Registry {
    pub(super) fn new(root: &Path) -> Result<Self> {
        let server = Arc::new(Server::http("127.0.0.1:0").map_err(|err| anyhow::anyhow!(err))?);
        let url = format!("http://{}", server.server_addr());
        let (sender, held) = mpsc::channel();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let offline = Arc::new(AtomicBool::new(false));
        let ledger = root.join("uploads");
        fs::write(&ledger, "")?;
        let listener = server.clone();
        let log = requests.clone();
        let unavailable = offline.clone();
        let worker = thread::spawn(move || -> Result<()> {
            let mut first = Some(sender);
            for request in listener.incoming_requests() {
                ensure!(
                    request.method() == &Method::Get && request.body_length().unwrap_or(0) == 0
                );
                let path = request.url().to_owned();
                let lookup = path
                    .strip_prefix("/api/v1/crates/")
                    .context("unexpected registry path")?;
                let name = lookup.strip_suffix("/0.1.0").unwrap_or(lookup);
                ensure!(
                    PACKAGES.contains(&name) || lookup == "serde",
                    "unexpected lookup {path}"
                );
                let accepted = format!("publish -p {name} --registry journey");
                let present = fs::read_to_string(&ledger)?
                    .lines()
                    .any(|line| line == accepted);
                // Transfer the pending visibility request itself to the test.
                // The publisher cannot advance, but the listener can serve diagnostics.
                if present && let Some(sender) = first.take() {
                    ensure!(
                        lookup == "z-base/0.1.0",
                        "wrong interruption boundary {lookup}"
                    );
                    sender
                        .send(request)
                        .map_err(|_| anyhow::anyhow!("lost visibility barrier"))?;
                    continue;
                }
                let status = if unavailable.load(Ordering::SeqCst) {
                    503
                } else if present {
                    200
                } else {
                    404
                };
                log.lock().expect("requests").push((path, status));
                request.respond(Response::from_string("{}").with_status_code(status))?;
            }
            Ok(())
        });
        Ok(Self {
            server,
            worker: Some(worker),
            held,
            url,
            offline,
            requests,
            root: root.to_owned(),
        })
    }

    pub(super) fn observations(&self) -> Vec<(String, u16)> {
        self.requests.lock().expect("requests").clone()
    }

    pub(super) fn uploads(&self) -> Result<Vec<String>> {
        Ok(fs::read_to_string(self.root.join("uploads"))?
            .lines()
            .map(str::to_owned)
            .collect())
    }

    pub(super) fn finish(&mut self) -> Result<()> {
        self.server.unblock();
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("registry worker panicked"))??;
        }
        Ok(())
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

impl Registry {
    fn command(&self, cwd: &Path, args: &[&str], json: bool) -> Result<Command> {
        let mut cmd = isolated(
            assert_cmd::cargo::cargo_bin!("shipper-cli")
                .to_str()
                .context("binary path")?,
            &self.root,
            cwd,
        );
        let bin = self.root.join("bin");
        let path = env::var_os("PATH").context("PATH")?;
        let path = env::join_paths(std::iter::once(bin.clone()).chain(env::split_paths(&path)))?;
        // Without an explicit destination, instrumented children leave default
        // profiles in the checkout and preflight correctly reports a dirty tree.
        let profile = env::var_os("LLVM_PROFILE_FILE")
            .filter(|path| !path.is_empty())
            .map(std::path::absolute)
            .transpose()?
            .unwrap_or_else(|| self.root.join("journey-%m-%p.profraw"));
        cmd.env("LLVM_PROFILE_FILE", profile)
            .env("PATH", path)
            .env("CARGO", bin.join("cargo"))
            .env("SHIPPER_CARGO_BIN", bin.join("cargo"))
            .env("REAL_CARGO", env!("CARGO"))
            .env("LEDGER", self.root.join("uploads"))
            .env("AUDITS", self.root.join("audits"))
            .env("CARGO_REGISTRIES_JOURNEY_TOKEN", SENTINEL)
            .args([
                "--registry",
                "journey",
                "--api-base",
                &self.url,
                "--allow-loopback",
                "--max-attempts",
                "1",
                "--readiness-method",
                "api",
                "--readiness-timeout",
                if self.offline.load(Ordering::SeqCst) {
                    "0ms"
                } else {
                    "60s"
                },
            ]);
        if !args.contains(&"--policy") {
            cmd.args(["--policy", "safe"]);
        }
        if json {
            cmd.args(["--format", "json"]);
        }
        cmd.args(args);
        Ok(cmd)
    }

    fn output(&self, cwd: &Path, args: &[&str], json: bool) -> Result<Output> {
        bounded(self.command(cwd, args, json)?, true)
    }

    pub(super) fn assess(&self, cwd: &Path, json: bool, exit: u8) -> Result<String> {
        let mut cmd = self.command(cwd, &["preflight", "--preflight-only"], json)?;
        cmd.env("AUDIT_EXIT", exit.to_string());
        let result = bounded(cmd, true)?;
        Ok(String::from_utf8(result.stdout)?)
    }

    pub(super) fn json(&self, cwd: &Path, args: &[&str]) -> Result<Value> {
        let out = self.output(cwd, args, true)?;
        serde_json::from_slice(&out.stdout).with_context(|| format!("parse {args:?} response"))
    }

    pub(super) fn text(&self, cwd: &Path, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8(self.output(cwd, args, false)?.stdout)?)
    }

    pub(super) fn refusal(&self, cwd: &Path, args: &[&str], json: bool) -> Result<String> {
        let output = bounded(self.command(cwd, args, json)?, false)?;
        ensure!(
            output.stdout.is_empty(),
            "{args:?} produced a completion document"
        );
        Ok(String::from_utf8(output.stderr)?)
    }

    pub(super) fn inspect(&self, cwd: &Path, action: &str) -> Result<Vec<u8>> {
        let mut cmd = self.command(&self.root, &[action], true)?;
        cmd.arg("--state-dir").arg(cwd.join(".shipper"));
        // No workspace exists here. Discovery would fail if the absolute
        // retained-evidence path lost its workspace-free contract.
        let output = bounded(cmd, true)?;
        ensure!(String::from_utf8(output.stderr)?.contains("Workspace correlation unavailable"));
        Ok(output.stdout)
    }

    pub(super) fn interrupt(
        &self,
        source: &Path,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        struct Publisher(Child);
        impl Drop for Publisher {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let stdout = self.root.join("publisher.stdout");
        let stderr = self.root.join("publisher.stderr");
        let mut publisher = Publisher(
            self.command(source, &["publish"], true)?
                .stdout(Stdio::from(fs::File::create(&stdout)?))
                .stderr(Stdio::from(fs::File::create(&stderr)?))
                .spawn()?,
        );
        let visibility = self.held.recv_timeout(TIMEOUT).with_context(|| {
            format!(
                "no visibility barrier, requests {:?}, publisher status {:?}",
                self.observations(),
                publisher.0.try_wait()
            )
        })?;
        check()?;
        ensure!(
            publisher.0.try_wait()?.is_none(),
            "publisher exited before interruption"
        );
        publisher.0.kill()?;
        use std::os::unix::process::ExitStatusExt;
        ensure!(
            publisher.0.wait()?.signal() == Some(9),
            "publisher was not killed"
        );
        drop(visibility);
        ensure!(
            fs::read(stdout)?.is_empty(),
            "a stopped process reported completion"
        );
        ensure!(!fs::read_to_string(stderr)?.contains(SENTINEL));
        Ok(())
    }
}

//! Keep workspace dry-run assertions independent of the host Cargo index.
use std::path::{Path, PathBuf};

pub fn workspace_cargo(root: &Path) -> PathBuf {
    #[cfg(unix)]
    let (name, script) = (
        "dry-run",
        r#"#!/bin/sh
[ "$*" = "publish --workspace --dry-run --registry crates-io --allow-dirty" ] || exit 98
for line in first second third fourth fifth sixth seventh last; do
    echo "$line"
    echo "$line" >&2
done
"#,
    );
    #[cfg(windows)]
    let (name, script) = (
        "dry-run.cmd",
        r#"@echo off
if not "%*"=="publish --workspace --dry-run --registry crates-io --allow-dirty" exit /b 98
for %%i in (first second third fourth fifth sixth seventh last) do (
  echo %%i
  echo %%i 1>&2
)
exit /b 0
"#,
    );
    let path = root.join(name);
    std::fs::write(&path, script).expect("write workspace Cargo fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    path
}

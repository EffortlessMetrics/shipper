//! Isolate local Git fixtures from the calling checkout and its hooks.

use std::path::Path;
use std::process::Command;

pub const REPOSITORY_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_PREFIX",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_NAMESPACE",
];

/// Use the same repository view for fixture writes and scripts that read them.
pub fn isolated_command(program: &str) -> Command {
    let mut command = Command::new(program);
    for variable in REPOSITORY_ENV {
        command.env_remove(variable);
    }
    // An inherited configuration can redirect writes, require signing or
    // install hooks in a fixture repository.
    command
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_TEMPLATE_DIR")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        );
    command
}

/// Use this form when the observation itself may legitimately fail.
pub fn git_output(root: &Path, args: &[&str]) -> std::process::Output {
    isolated_command("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("run fixture Git command")
}

pub fn git(root: &Path, args: &[&str]) -> String {
    let output = git_output(root, args);
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if args.first() == Some(&"init") {
        assert!(root.join(".git").is_dir(), "missing fixture repository");
    }
    String::from_utf8(output.stdout)
        .expect("Git output is UTF-8")
        .trim()
        .to_owned()
}

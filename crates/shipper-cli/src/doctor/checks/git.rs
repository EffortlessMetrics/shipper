//! Git working-tree context probe.

use shipper_core::plan;

use crate::doctor::findings::{Finding, FindingLevel};

#[derive(Debug, serde::Serialize)]
pub(in crate::doctor) struct GitCheck {
    pub is_repository: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    pub findings: Vec<Finding>,
}

pub(in crate::doctor) fn write_human(
    out: &mut impl std::io::Write,
    check: &GitCheck,
) -> std::io::Result<()> {
    if check.is_repository {
        writeln!(
            out,
            "git_commit: {}",
            check.commit.clone().unwrap_or_else(|| "-".into())
        )?;
        writeln!(
            out,
            "git_branch: {}",
            check.branch.clone().unwrap_or_else(|| "-".into())
        )?;
        match check.dirty {
            Some(dirty) => writeln!(out, "git_dirty: {dirty}")?,
            None => writeln!(out, "git_dirty: unknown")?,
        }
    } else {
        writeln!(out, "git_context: not a git repository")?;
    }
    Ok(())
}

pub(in crate::doctor) fn inspect(ws: &plan::PlannedWorkspace) -> GitCheck {
    let mut findings = Vec::new();

    match shipper_core::git::collect_git_context_at(&ws.workspace_root) {
        Some(git) => {
            if git.dirty == Some(true) {
                findings.push(Finding {
                    id: "git-working-tree-dirty",
                    severity: FindingLevel::Blocked,
                    status: FindingLevel::Blocked,
                    title: "git working tree is dirty",
                    why_it_matters:
                        "release evidence must describe the exact source tree being planned, proven, published, and resumed",
                    evidence: "git_dirty: true".to_string(),
                    try_next: vec![
                        "commit, stash, or revert unrelated changes before release",
                        "rerun `shipper doctor` and `shipper preflight`",
                        "use `--allow-dirty` only for intentional local rehearsal",
                    ],
                    docs: Some("docs/failure-modes.md"),
                });
            }
            GitCheck {
                is_repository: true,
                commit: git.commit,
                branch: git.branch,
                dirty: git.dirty,
                findings,
            }
        }
        None => GitCheck {
            is_repository: false,
            commit: None,
            branch: None,
            dirty: None,
            findings,
        },
    }
}

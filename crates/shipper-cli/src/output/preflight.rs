//! Display factual checks separately from publish authority.
use std::io::{self, Write};

use console::{Alignment, measure_text_width, pad_str};
use shipper_core::types::{AuthType, PreflightCheckStatus, PreflightPackage};

fn check_label(status: PreflightCheckStatus) -> &'static str {
    match status {
        PreflightCheckStatus::Passed => "passed",
        PreflightCheckStatus::Failed => "failed",
        PreflightCheckStatus::Skipped => "skipped",
        PreflightCheckStatus::NotApplicable => "n/a",
        PreflightCheckStatus::Unknown => "unknown",
    }
}

pub(crate) fn write_packages(
    out: &mut impl Write,
    packages: &[PreflightPackage],
) -> io::Result<()> {
    if packages.is_empty() {
        return writeln!(out, "No publishable packages were selected.");
    }
    // Keep the full Cargo identity, including prerelease and build identifiers.
    let width = packages
        .iter()
        .map(|p| measure_text_width(&p.name) + 1 + measure_text_width(&p.version))
        .fold("Package".len(), usize::max);
    let mut row = |id: &str,
                   published: &str,
                   new: &str,
                   auth: &str,
                   owners: &str,
                   authority: &str,
                   dry_run: &str| {
        writeln!(
            out,
            "{}  {published:<9} {new:<3} {auth:<7} {owners:<7} {authority:<10} {dry_run}",
            pad_str(id, width, Alignment::Left, None)
        )
    };
    row(
        "Package",
        "Published",
        "New",
        "Auth",
        "Owners",
        "Authority",
        "Dry-run",
    )?;
    for p in packages {
        let auth = match p.auth_type {
            Some(AuthType::Token) => "Token",
            Some(AuthType::TrustedPublishing) => "Trusted",
            Some(AuthType::Unknown) => "Unknown",
            None => "-",
        };
        row(
            &crate::package_ref(p),
            if p.already_published { "Yes" } else { "No" },
            if p.is_new_crate { "Yes" } else { "No" },
            auth,
            check_label(p.owners_query_status),
            if p.ownership_verified {
                "verified"
            } else {
                "unverified"
            },
            check_label(p.dry_run_status),
        )?;
    }
    Ok(())
}

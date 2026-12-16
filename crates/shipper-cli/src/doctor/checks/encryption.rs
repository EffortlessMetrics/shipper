//! State-encryption configuration check.

use shipper_core::types::RuntimeOptions;

use crate::doctor::findings::{Finding, FindingLevel};

#[derive(Debug, serde::Serialize)]
pub(in crate::doctor) struct EncryptionCheck {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_present: Option<bool>,
    pub findings: Vec<Finding>,
}

pub(in crate::doctor) fn write_human(
    out: &mut impl std::io::Write,
    check: &EncryptionCheck,
) -> std::io::Result<()> {
    if check.enabled {
        writeln!(out)?;
        writeln!(
            out,
            "encryption: requested; unsupported for execution evidence"
        )?;
        if let Some(key_source) = &check.key_source {
            match key_source.as_str() {
                "config" => writeln!(out, "encryption_key_source: config")?,
                "env" => {
                    if let Some(env_var) = &check.env_var {
                        writeln!(out, "encryption_key_source: env ({})", env_var)?;
                    }
                    if let Some(present) = check.key_present {
                        writeln!(out, "encryption_key_present: {}", present)?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

pub(in crate::doctor) fn inspect(opts: &RuntimeOptions) -> EncryptionCheck {
    let mut findings = Vec::new();
    if !opts.encryption.enabled {
        return EncryptionCheck {
            enabled: false,
            key_source: None,
            env_var: None,
            key_present: None,
            findings,
        };
    }

    findings.push(Finding {
        id: "encryption-execution-unsupported",
        severity: FindingLevel::Blocked,
        status: FindingLevel::Blocked,
        title: "execution evidence cannot be encrypted",
        why_it_matters:
            "commands that would write plaintext execution evidence refuse to run when encryption is enabled",
        evidence: "encryption was requested".to_string(),
        try_next: vec![
            "preserve existing evidence and use a release workflow that meets your encryption requirements",
            "use `shipper status --durable` to inspect existing encrypted state and receipts",
        ],
        docs: Some("docs/configuration.md"),
    });

    if opts.encryption.passphrase.is_some() {
        return EncryptionCheck {
            enabled: true,
            key_source: Some("config".to_string()),
            env_var: None,
            key_present: Some(true),
            findings,
        };
    } else if let Some(ref env_var) = opts.encryption.env_var {
        let present = std::env::var(env_var).is_ok();
        if !present {
            findings.push(Finding {
                id: "encryption-key-missing",
                severity: FindingLevel::Blocked,
                status: FindingLevel::Blocked,
                title: "state encryption key is missing",
                why_it_matters:
                    "durable status requires the configured key to read encrypted state and receipts",
                evidence: format!("encryption_key_present: false ({env_var})"),
                try_next: vec![
                    "set the configured encryption environment variable",

                ],
                docs: Some("docs/configuration.md"),
            });
        }
        return EncryptionCheck {
            enabled: true,
            key_source: Some("env".to_string()),
            env_var: Some(env_var.clone()),
            key_present: Some(present),
            findings,
        };
    }
    EncryptionCheck {
        enabled: true,
        key_source: None,
        env_var: None,
        key_present: None,
        findings,
    }
}

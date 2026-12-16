//! Diagnostic finding records and rendering for `shipper doctor`.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FindingLevel {
    Blocked,
    Warning,
    Unknown,
}

impl FindingLevel {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            FindingLevel::Blocked => "blocked",
            FindingLevel::Warning => "warning",
            FindingLevel::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Finding {
    pub id: &'static str,
    pub severity: FindingLevel,
    pub status: FindingLevel,
    pub title: &'static str,
    pub why_it_matters: &'static str,
    pub evidence: String,
    pub try_next: Vec<&'static str>,
    pub docs: Option<&'static str>,
}

pub(super) fn write_findings(
    out: &mut impl std::io::Write,
    findings: &[Finding],
) -> std::io::Result<()> {
    writeln!(out)?;
    writeln!(out, "Findings:")?;
    writeln!(out, "---------")?;
    if findings.is_empty() {
        writeln!(out, "  none")?;
        return Ok(());
    }

    for finding in findings {
        writeln!(
            out,
            "  [{}] {} ({})",
            finding.status.as_str(),
            finding.title,
            finding.id
        )?;
        writeln!(out, "    status: {}", finding.status.as_str())?;
        writeln!(out, "    severity: {}", finding.severity.as_str())?;
        writeln!(out, "    why: {}", finding.why_it_matters)?;
        writeln!(out, "    evidence: {}", finding.evidence)?;
        writeln!(out, "    try next:")?;
        for step in &finding.try_next {
            writeln!(out, "      - {step}")?;
        }
        if let Some(docs) = finding.docs {
            writeln!(out, "    docs: {docs}")?;
        }
    }
    Ok(())
}

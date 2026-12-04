//! Reserved local-model syntax; configured identity computation lives in
//! `ModelDirectory`, while these policies protect unconfigured Official names.
use crate::Result;

/// Reserved local identity syntax, not a prefix heuristic for official names.
/// An exact configured model still wins, but an unconfigured identity must
/// never go upstream as an official model name.
pub(crate) fn is_local_model_identity(input: &str) -> bool {
    static IDENTITY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            regex::Regex::new(concat!(
                r"(?i)^[0-9a-f]{6}(?:",
                r"-[0-9]+(?:\.[0-9]+)?[km]?(?:-(?:none|off|low|medium|high|xhigh|max))?(?:-fast)?",
                r"|\[context=[0-9]+(?:\.[0-9]+)?[km]?(?:,(?:reasoning|effort)=(?:none|off|low|medium|high|xhigh|max))?(?:,fast=(?:true|false))?\]",
                r")?$"
            ))
            .unwrap()
        })
        .is_match(input.trim())
}

pub(crate) fn reject_unconfigured_local_model(input: &str) -> Result<()> {
    if is_local_model_identity(input) {
        return Err(crate::Error::Config(format!(
            "local model ID '{input}' is not configured; select an advertised model ID"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/model/identity.rs"]
mod tests;

//! Resolved model identity and independent execution parameters.
use serde::{Deserialize, Serialize};

use super::{ModelDirectory, ModelLatency, ModelSpec, ModelVariantParts};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionParameters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

impl From<ModelVariantParts> for SelectionParameters {
    fn from(parts: ModelVariantParts) -> Self {
        Self {
            context: Some(parts.context),
            reasoning: parts.effort,
            fast: Some(parts.fast),
        }
    }
}

impl SelectionParameters {
    pub(crate) fn variant_parts(&self) -> Option<ModelVariantParts> {
        Some(ModelVariantParts {
            context: self.context.clone()?,
            effort: self.reasoning.clone(),
            fast: self.fast == Some(true),
        })
    }

    /// Applies the resolved selection over a model's configured defaults.
    /// Missing or unparsable saved values leave those defaults unchanged.
    pub fn apply_to(&self, model: &mut ModelSpec) {
        if let Some(tokens) = self.context.as_deref().and_then(super::parse_token_count) {
            model.context_window_tokens = Some(tokens);
        }
        if let Some(reasoning) = &self.reasoning {
            model.reasoning.explicitly_disabled = matches!(reasoning.as_str(), "none" | "off");
            model.reasoning.effort =
                (!model.reasoning.explicitly_disabled).then(|| reasoning.clone());
            model.reasoning.enabled = model.reasoning.effort.is_some();
        }
        if let Some(fast) = self.fast {
            model.latency = if fast {
                ModelLatency::Fast
            } else {
                ModelLatency::Standard
            };
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelSelection {
    Local {
        id: String,
        #[serde(default)]
        parameters: SelectionParameters,
    },
    Official {
        model: String,
        #[serde(default)]
        parameters: SelectionParameters,
    },
}

impl ModelSelection {
    /// 已命中条目的选择构造:无变体分量时回填目录默认变体。
    pub fn matched(
        directory: &ModelDirectory,
        id: String,
        parts: Option<ModelVariantParts>,
    ) -> Self {
        let parameters = parts
            .or_else(|| directory.default_parts(&id))
            .map(Into::into)
            .unwrap_or_default();
        Self::Local { id, parameters }
    }

    pub(crate) fn from_submission<'a>(
        directory: &ModelDirectory,
        model_id: &str,
        submitted: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> crate::Result<Self> {
        let mut selection = match directory.resolve_exact(model_id) {
            // An exact variant encodes a complete selection, including fast=false.
            super::Resolution::Matched {
                id,
                parts: Some(parts),
            } => {
                return Ok(Self::Local {
                    id,
                    parameters: parts.into(),
                })
            }
            super::Resolution::Matched { id, parts: None } => Self::matched(directory, id, None),
            super::Resolution::NotFound => {
                super::reject_unconfigured_local_model(model_id)?;
                Self::Official {
                    model: model_id.into(),
                    parameters: Default::default(),
                }
            }
            super::Resolution::Ambiguous { candidates } => {
                return Err(crate::Error::Config(format!(
                    "model '{model_id}' is ambiguous; use one of the model IDs: {}",
                    candidates.join(", ")
                )))
            }
        };
        let parameters = selection.parameters_mut();
        for (id, raw) in submitted {
            let value = raw.trim();
            if value.is_empty() {
                continue;
            }
            match id {
                "context" => parameters.context = Some(value.into()),
                "effort" | "reasoning" => parameters.reasoning = Some(value.to_ascii_lowercase()),
                "thinking" | "fast" => {
                    let enabled = value.to_ascii_lowercase().parse::<bool>().map_err(|_| {
                        crate::Error::Protocol(format!(
                            "invalid Cursor boolean model parameter {id}={raw}"
                        ))
                    })?;
                    if id == "fast" {
                        parameters.fast = Some(enabled);
                    } else if !enabled {
                        parameters.reasoning = Some("none".into());
                    }
                }
                _ => {}
            }
        }
        Ok(selection)
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Local { id, .. } => id,
            Self::Official { model, .. } => model,
        }
    }

    pub fn parameters(&self) -> &SelectionParameters {
        match self {
            Self::Local { parameters, .. } | Self::Official { parameters, .. } => parameters,
        }
    }

    pub fn parameters_mut(&mut self) -> &mut SelectionParameters {
        match self {
            Self::Local { parameters, .. } | Self::Official { parameters, .. } => parameters,
        }
    }
}

/// Resolves the `custom` Commit destination against one model directory.
///
/// The directory already encodes "configured and enabled". Both production
/// entry points (saving settings and generating messages) use this, so a
/// persisted selection cannot become a destination the other side would refuse.
pub fn resolve_commit_model(
    directory: &ModelDirectory,
    key: &str,
) -> crate::Result<ModelSelection> {
    let key = key.trim();
    if key.is_empty() {
        return Err(crate::Error::Config(
            "custom commit mode requires an explicitly selected model".into(),
        ));
    }
    let (id, parts) = match directory.resolve(key) {
        super::Resolution::Matched { id, parts } => (id, parts),
        super::Resolution::Ambiguous { candidates } => {
            return Err(crate::Error::Config(format!(
                "commit model '{key}' is ambiguous; use one of the model IDs: {}",
                candidates.join(", ")
            )))
        }
        super::Resolution::NotFound => {
            return Err(crate::Error::Config(format!(
                "commit model '{key}' is not configured or is disabled"
            )))
        }
    };
    directory.require_available(&id)?;
    Ok(ModelSelection::matched(directory, id, parts))
}

#[cfg(test)]
#[path = "../tests/unit/model/selection.rs"]
mod tests;

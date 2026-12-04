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

#[cfg(test)]
#[path = "../tests/unit/model/selection.rs"]
mod tests;

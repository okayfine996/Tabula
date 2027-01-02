//! Opt-in generation controls. Omit unsupported options rather than imposing defaults
//! on local servers or on models that choose their own sampling parameters.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::endpoint::{Endpoint, Provider};
use crate::i18n::tr;

/// Values in tenths keep settings equality exact and reject non-finite input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub(crate) struct Temperature(u8);

impl TryFrom<f64> for Temperature {
    type Error = &'static str;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        (0..=20)
            .map(Self)
            .find(|v| (f64::from(*v) - value).abs() < f64::EPSILON)
            .ok_or("expected a temperature between 0.0 and 2.0 in steps of 0.1")
    }
}

impl From<Temperature> for f64 {
    fn from(value: Temperature) -> Self {
        Self::from(value.0) / 10.
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u16")]
pub(crate) struct OutputLimit(u16);

impl TryFrom<u16> for OutputLimit {
    type Error = &'static str;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        if (512..=16_000).contains(&value) {
            Ok(Self(value))
        } else {
            Err("expected an output limit between 512 and 16000 tokens")
        }
    }
}

impl From<OutputLimit> for u16 {
    fn from(limit: OutputLimit) -> Self {
        limit.0
    }
}

/// A reasoning model may reject sampling parameters. Choose exactly one mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Generation {
    #[default]
    Default,
    Temperature(Temperature),
    ReasoningEffort(Effort),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Effort {
    Low,
    Medium,
    High,
}

impl Effort {
    pub(crate) const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Low => tr("低"),
            Self::Medium => tr("中"),
            Self::High => tr("高"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ModelParameters {
    pub(crate) generation: Generation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_output_tokens: Option<OutputLimit>,
}

impl ModelParameters {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn validate(self, endpoint: &Endpoint) -> Result<()> {
        ensure!(
            endpoint.supports_temperature()
                || !matches!(self.generation, Generation::Temperature(_)),
            tr("此服务不支持采样温度，请恢复默认参数或选择思考强度")
        );
        Ok(())
    }

    /// Called after building the standard, credential-checked body.
    pub(super) fn apply(self, provider: Provider, request: &mut Value) {
        match (provider, self.generation) {
            (_, Generation::Default) | (Provider::Anthropic, Generation::Temperature(_)) => {}
            (Provider::ChatCompletions, Generation::Temperature(t)) => {
                request["temperature"] = json!(t)
            }
            (Provider::ChatCompletions, Generation::ReasoningEffort(level)) => {
                request["reasoning_effort"] = json!(level)
            }
            (Provider::Anthropic, Generation::ReasoningEffort(level)) => {
                request["output_config"] = json!({"effort": level})
            }
        }
        if let Some(limit) = self.max_output_tokens {
            let field = match provider {
                Provider::ChatCompletions => "max_completion_tokens",
                Provider::Anthropic => "max_tokens",
            };
            request[field] = json!(limit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_round_trip_generation_settings_and_reject_invalid_parameters() -> Result<()> {
        for generation in [
            Generation::Default,
            Generation::Temperature(Temperature::try_from(0.2).map_err(anyhow::Error::msg)?),
            Generation::ReasoningEffort(Effort::High),
        ] {
            let options = ModelParameters {
                generation,
                max_output_tokens: Some(OutputLimit(2048)),
            };
            assert_eq!(
                toml::from_str::<ModelParameters>(&toml::to_string(&options)?)?,
                options
            );
        }
        for config in [
            "maxOutputTokens=0",
            "maxOutputTokens=16001",
            "generation={temperature=2.1}",
            "generation={temperature=0.15}",
            "generation={temperature=nan}",
            "generation={reasoningEffort='extra'}",
        ] {
            assert!(
                toml::from_str::<ModelParameters>(config).is_err(),
                "{config}"
            );
        }
        Ok(())
    }
}

use serde::{Deserialize, Serialize};

/// An exact generic terminal incarnation, never a pane/name alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalReference {
    #[serde(deserialize_with = "reference_text")]
    #[schemars(length(min = 1, max = 128))]
    pub terminal_id: String,
    #[serde(deserialize_with = "reference_text")]
    #[schemars(length(min = 1, max = 128))]
    pub runtime_generation: String,
}

fn reference_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let value = String::deserialize(d)?;
    if value.is_empty()
        || value.len() > 128
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(serde::de::Error::custom("invalid terminal reference text"));
    }
    Ok(value)
}

impl TerminalReference {
    pub(crate) fn valid(&self) -> bool {
        [&self.terminal_id, &self.runtime_generation]
            .into_iter()
            .all(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && !s.chars().any(|c| c.is_control() || c.is_whitespace())
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TerminalNavigationInfo {
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalInspectParams {
    pub terminal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalFocusParams {
    pub terminal_id: String,
    pub expected_runtime_generation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalAvailability {
    Live,
    Exited,
    Unavailable,
    Detached,
}

use std::collections::HashSet;
use std::fmt;
use std::process::ExitStatus;

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Number, Value};

use super::{ControlError, ControlOperation, Endpoint};
use crate::api::schema::{ErrorResponse, RuntimeDescription};

fn invalid(message: impl Into<String>) -> ControlError {
    ControlError::new("remote_invalid_response", message)
}

/// Building Value directly would discard duplicate object keys before validation.
struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrictVisitor;
        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("one JSON value without duplicate keys")
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> Result<StrictValue, E> {
                Ok(StrictValue(Value::Bool(value)))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<StrictValue, E> {
                Ok(StrictValue(Value::Number(value.into())))
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<StrictValue, E> {
                Ok(StrictValue(Value::Number(value.into())))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<StrictValue, E> {
                Number::from_f64(value)
                    .map(|number| StrictValue(Value::Number(number)))
                    .ok_or_else(|| E::custom("non-finite JSON number"))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<StrictValue, E> {
                self.visit_string(value.to_owned())
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<StrictValue, E> {
                if value.len() > 4096 {
                    return Err(E::custom("JSON string exceeds 4096 bytes"));
                }
                Ok(StrictValue(Value::String(value)))
            }

            fn visit_unit<E: de::Error>(self) -> Result<StrictValue, E> {
                Ok(StrictValue(Value::Null))
            }

            fn visit_none<E: de::Error>(self) -> Result<StrictValue, E> {
                self.visit_unit()
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> Result<StrictValue, A::Error> {
                let mut values = Vec::new();
                while let Some(StrictValue(value)) = sequence.next_element()? {
                    values.push(value);
                }
                Ok(StrictValue(Value::Array(values)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut object: A) -> Result<StrictValue, A::Error> {
                let mut values = Map::new();
                while let Some(key) = object.next_key::<String>()? {
                    if key.len() > 4096 || values.contains_key(&key) {
                        return Err(de::Error::custom("oversized or duplicate JSON object key"));
                    }
                    let StrictValue(value) = object.next_value()?;
                    values.insert(key, value);
                }
                Ok(StrictValue(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(StrictVisitor)
    }
}

fn parse(bytes: &[u8]) -> Result<Value, ControlError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let StrictValue(value) = StrictValue::deserialize(&mut deserializer)
        .map_err(|_| invalid("expected one bounded JSON document without duplicate keys"))?;
    deserializer
        .end()
        .map_err(|_| invalid("trailing data after JSON document"))?;
    Ok(value)
}

fn token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

pub(super) fn response(
    endpoint: &Endpoint,
    operation: &ControlOperation,
    status: ExitStatus,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<Value, ControlError> {
    let is_error = match status.code() {
        Some(0) if stderr.is_empty() && !stdout.is_empty() => false,
        Some(1) if stdout.is_empty() && !stderr.is_empty() => true,
        _ => {
            return Err(ControlError::new(
                "remote_execution_failed",
                format!(
                    "SSH control returned an invalid exit/stream pairing ({status}): {}",
                    super::diagnostic(stderr)
                ),
            ));
        }
    };
    let bytes = if is_error { stderr } else { stdout };
    let mut value = parse(bytes).map_err(|error| {
        if is_error {
            ControlError::new(
                error.code,
                format!("{}: {}", error.message, super::diagnostic(bytes)),
            )
        } else {
            error
        }
    })?;
    // Unknown navigation contracts are workspace-only, including future hierarchy shapes.
    if matches!(operation, ControlOperation::Describe) {
        if let Some(runtime) = value
            .get_mut("result")
            .and_then(|result| result.get_mut("runtime"))
        {
            if runtime
                .get("runtime_navigation")
                .and_then(|cap| cap.get("version"))
                .and_then(Value::as_u64)
                != Some(1)
            {
                if let Some(workspaces) =
                    runtime.get_mut("workspaces").and_then(Value::as_array_mut)
                {
                    for workspace in workspaces {
                        if let Some(workspace) = workspace.as_object_mut() {
                            workspace.remove("tabs");
                        }
                    }
                }
            }
        }
    }
    let root = value
        .as_object()
        .ok_or_else(|| invalid("response must be an object"))?;
    if root.get("id").and_then(Value::as_str) != Some(operation.request_id()) {
        return Err(invalid("response request ID does not match"));
    }
    if root.contains_key("result") == root.contains_key("error")
        || root.contains_key("error") != is_error
    {
        return Err(invalid(
            "response must contain exactly the expected result or error",
        ));
    }
    if is_error {
        let response: ErrorResponse = serde_json::from_value(value.clone())
            .map_err(|_| invalid("malformed API error envelope"))?;
        if !token(&response.error.code)
            || response.error.message.is_empty()
            || response.error.message.len() > 4096
        {
            return Err(invalid("API error code or message exceeds contract bounds"));
        }
        return Ok(value);
    }
    let result = root["result"]
        .as_object()
        .ok_or_else(|| invalid("result must be an object"))?;
    match operation {
        ControlOperation::Describe => {
            if result.get("type").and_then(Value::as_str) != Some("runtime_description") {
                return Err(invalid("unexpected describe result kind"));
            }
            let runtime = result
                .get("runtime")
                .ok_or_else(|| invalid("missing runtime description"))?;
            if runtime.get("focused_workspace_id").is_none() {
                return Err(invalid("missing focused workspace ID or explicit null"));
            }
            let description: RuntimeDescription = serde_json::from_value(runtime.clone())
                .map_err(|_| invalid("malformed runtime description"))?;
            if description.runtime_control.version != 1 {
                return Err(ControlError::new(
                    "remote_unsupported_contract",
                    "remote runtime-control contract version 1 is required",
                ));
            }
            if description
                .attachment_input_fence
                .as_ref()
                .is_some_and(|cap| cap.version == 1)
                && (description
                    .attachment_control
                    .as_ref()
                    .is_none_or(|cap| cap.version != 1)
                    || description
                        .attachment_stream
                        .as_ref()
                        .is_none_or(|cap| cap.version != 1)
                    || description
                        .embedded_attachment
                        .as_ref()
                        .is_none_or(|cap| cap.version != 1))
            {
                return Err(invalid(
                    "input fence requires embedded, stream and control contracts",
                ));
            }
            if description.session != endpoint.session
                || !token(&description.incarnation)
                || !token(&description.version)
                || description.workspaces.len() > 1024
            {
                return Err(invalid(
                    "runtime identity, session, or inventory violates contract",
                ));
            }
            // The remote CLI checks its own server wire protocol. Outer build and
            // protocol numbers describe that runtime, not local wire compatibility.
            let mut ids = HashSet::new();
            let navigation = description
                .runtime_navigation
                .as_ref()
                .is_some_and(|cap| cap.version == 1);
            let mut tab_ids = HashSet::new();
            let mut pane_ids = HashSet::new();
            let mut terminal_ids = HashSet::new();
            for workspace in &description.workspaces {
                if !token(&workspace.workspace_id) || !ids.insert(workspace.workspace_id.as_str()) {
                    return Err(invalid(
                        "workspace IDs must be bounded, nonempty, and unique",
                    ));
                }
                if workspace.tokens.len() > 64
                    || workspace
                        .tokens
                        .iter()
                        .any(|(key, value)| !token(key) || value.len() > 4096)
                {
                    return Err(invalid("workspace metadata tokens exceed contract bounds"));
                }
                if navigation {
                    let raw = runtime["workspaces"].as_array().and_then(|workspaces| {
                        workspaces.iter().find(|entry| {
                            entry["workspace_id"].as_str() == Some(workspace.workspace_id.as_str())
                        })
                    });
                    if raw
                        .and_then(|entry| entry.get("tabs"))
                        .and_then(Value::as_array)
                        .is_none()
                    {
                        return Err(invalid("navigation v1 requires explicit tab arrays"));
                    }
                    for tab in &workspace.tabs {
                        if !token(&tab.tab_id)
                            || !tab_ids.insert(tab.tab_id.as_str())
                            || tab_ids.len() > 4096
                        {
                            return Err(invalid("navigation tab IDs must be bounded and globally unique (4096 total)"));
                        }
                        for pane in &tab.panes {
                            if !token(&pane.pane_id)
                                || !pane_ids.insert(pane.pane_id.as_str())
                                || !token(&pane.terminal_id)
                                || !terminal_ids.insert(pane.terminal_id.as_str())
                                || pane
                                    .runtime_generation
                                    .as_ref()
                                    .is_some_and(|generation| !token(generation))
                                || pane_ids.len() > 16384
                            {
                                return Err(invalid("navigation panes/terminals must be bounded and globally unique (16384 total)"));
                            }
                        }
                    }
                }
            }
            if let Some(focused) = &description.focused_workspace_id {
                if !token(focused) || !ids.contains(focused.as_str()) {
                    return Err(invalid("focused workspace ID is not in inventory"));
                }
            }
        }
        ControlOperation::FocusWorkspace {
            workspace_id,
            expected_incarnation,
        } => {
            if result.get("type").and_then(Value::as_str) != Some("runtime_workspace_focused")
                || result.get("workspace_id").and_then(Value::as_str) != Some(workspace_id.as_str())
                || result.get("incarnation").and_then(Value::as_str)
                    != Some(expected_incarnation.as_str())
            {
                return Err(invalid(
                    "focus acknowledgement does not match requested workspace and incarnation",
                ));
            }
        }
        ControlOperation::FocusTarget {
            target,
            expected_incarnation,
        } => {
            if result.len() != 3
                || result.get("type").and_then(Value::as_str) != Some("runtime_focused")
                || result.get("incarnation").and_then(Value::as_str)
                    != Some(expected_incarnation.as_str())
                || result.get("target") != Some(&serde_json::json!(target))
            {
                return Err(invalid(
                    "focus acknowledgement must exactly match requested owner and target",
                ));
            }
        }
    }
    Ok(value)
}

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOpenParams {
    pub source: String,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOwnerParams {
    pub source: String,
    pub lease: String,
    pub epoch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewReplaceParams {
    pub source: String,
    pub lease: String,
    pub epoch: String,
    pub revision: u64,
    pub items: Vec<IntegrationViewItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationViewItem {
    pub id: String,
    pub label: String,
    pub detail: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "IntegrationViewPresentation")]
    pub presentation: Option<IntegrationViewPresentation>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "IntegrationViewInformation")]
    pub information: Option<IntegrationViewInformation>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "super::TerminalReference")]
    pub terminal_target: Option<super::TerminalReference>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationViewInformation {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attention: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activity: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
}

// Missing is neutral; explicit null is malformed, including on legacy leases.
pub(super) fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationViewPresentation {
    pub label: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "IntegrationViewStatus")]
    pub status: Option<IntegrationViewStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationViewStatus {
    Pending,
    Running,
    Attention,
    Error,
    Success,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct IntegrationViewIntent {
    pub epoch: String,
    pub revision: u64,
    pub item_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct IntegrationViewsInfo {
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_versions: Option<Vec<u64>>,
    pub sources: Vec<IntegrationViewSourceInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct IntegrationViewSourceInfo {
    pub id: String,
    pub epoch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ViewOpened {
    pub lease: String,
    pub epoch: String,
    pub revision: u64,
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ViewReplaced {
    pub epoch: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ViewIntents {
    pub epoch: String,
    pub revision: u64,
    pub intents: Vec<IntegrationViewIntent>,
    pub ttl_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_reference_is_closed_bounded_nonnullable_and_duplicate_safe() {
        for invalid in [
            "null",
            "{}",
            r#"{"terminal_id":"t","runtime_generation":null}"#,
            r#"{"terminal_id":"t","runtime_generation":"g","socket":"private"}"#,
            r#"{"terminal_id":"t","terminal_id":"other","runtime_generation":"g"}"#,
            r#"{"terminal_id":"t","runtime_generation":"g","runtime_generation":"other"}"#,
            r#"{"terminal_id":"","runtime_generation":"g"}"#,
            r#"{"terminal_id":"t","runtime_generation":"bad token"}"#,
            r#"{"terminal_id":"t","runtime_generation":"bad\ntext"}"#,
        ]
        .into_iter()
        .map(str::to_owned)
        .chain([
            format!(
                r#"{{"terminal_id":"{}","runtime_generation":"g"}}"#,
                "t".repeat(129)
            ),
            format!(
                r#"{{"terminal_id":"t","runtime_generation":"{}"}}"#,
                "g".repeat(129)
            ),
        ]) {
            for raw in [
                format!(r#"{{"id":"i","label":"l","detail":"d","terminal_target":{invalid}}}"#),
                format!(r#"{{"pane_id":"w1:p1","expected_terminal":{invalid}}}"#),
            ] {
                if raw.contains("pane_id") {
                    assert!(
                        serde_json::from_str::<crate::api::schema::PaneRenameParams>(&raw).is_err(),
                        "{raw}"
                    );
                } else {
                    assert!(
                        serde_json::from_str::<IntegrationViewItem>(&raw).is_err(),
                        "{raw}"
                    );
                }
            }
        }
        let target = r#"{"terminal_id":"t","runtime_generation":"g"}"#;
        for raw in [
            format!(
                r#"{{"id":"i","label":"l","detail":"d","terminal_target":{target},"terminal_target":{target}}}"#
            ),
            format!(
                r#"{{"id":"i","label":"l","detail":"d","terminal_target":null,"terminal_target":{target}}}"#
            ),
        ] {
            assert!(serde_json::from_str::<IntegrationViewItem>(&raw).is_err());
        }
        assert!(
            serde_json::from_str::<crate::api::schema::PaneRenameParams>(&format!(
                r#"{{"pane_id":"p","expected_terminal":{target},"expected_terminal":{target}}}"#
            ))
            .is_err()
        );
        let legacy: crate::api::schema::PaneRenameParams =
            serde_json::from_str(r#"{"pane_id":"p","label":"label"}"#).unwrap();
        assert!(legacy.expected_terminal.is_none());
        assert!(serde_json::to_value(legacy)
            .unwrap()
            .get("expected_terminal")
            .is_none());
        let item: IntegrationViewItem = serde_json::from_str(&format!(
            r#"{{"id":"i","label":"l","detail":"d","terminal_target":{target}}}"#
        ))
        .unwrap();
        assert_eq!(item.terminal_target.unwrap().runtime_generation, "g");
        let boundary =
            serde_json::json!({"terminal_id":"t".repeat(128),"runtime_generation":"g".repeat(128)});
        assert!(serde_json::from_value::<crate::api::schema::TerminalReference>(boundary).is_ok());
        assert!(
            serde_json::from_value::<crate::api::schema::TerminalReference>(
                serde_json::json!({"terminal_id":"\u{e9}".repeat(65),"runtime_generation":"g"})
            )
            .is_err()
        );
    }

    #[test]
    fn integration_information_strict_optional_nonnullable_json() {
        for invalid in [
            "null",
            r#"{"attention":null}"#,
            r#"{"attention":[null]}"#,
            r#"{"activity":[["nested"]]}"#,
            r#"{"context":[{}]}"#,
            r#"{"attention":[],"attention":[]}"#,
            r#"{"diagnostics":[]}"#,
        ] {
            let raw = format!(r#"{{"id":"i","label":"l","detail":"d","information":{invalid}}}"#);
            assert!(
                serde_json::from_str::<IntegrationViewItem>(&raw).is_err(),
                "{raw}"
            );
        }
        assert!(serde_json::from_str::<IntegrationViewItem>(
            r#"{"id":"i","label":"l","detail":"d","information":{},"information":{}}"#
        )
        .is_err());
        let item: IntegrationViewItem =
            serde_json::from_str(r#"{"id":"i","label":"l","detail":"d","information":{}}"#)
                .unwrap();
        assert_eq!(
            item.information,
            Some(IntegrationViewInformation::default())
        );
        assert_eq!(
            serde_json::to_value(item).unwrap()["information"],
            serde_json::json!({})
        );
    }

    #[test]
    fn integration_presentation_strict_optional_nonnullable_json() {
        for invalid in [
            r#"null"#,
            r#"{"label":"Kit","status":null}"#,
            r#"{"label":"Kit","status":"idle"}"#,
            r#"{"label":"Kit","status":"running","status":"error"}"#,
            r#"{"label":"Kit","label":"other"}"#,
            r#"{"label":"Kit","icon":"x"}"#,
        ] {
            let raw = format!(r#"{{"id":"i","label":"l","detail":"d","presentation":{invalid}}}"#);
            assert!(
                serde_json::from_str::<IntegrationViewItem>(&raw).is_err(),
                "{raw}"
            );
        }
        assert!(serde_json::from_str::<IntegrationViewItem>(r#"{"id":"i","label":"l","detail":"d","presentation":{"label":"Kit"},"presentation":{"label":"Kit"}}"#).is_err());
        for status in [
            None,
            Some("pending"),
            Some("running"),
            Some("attention"),
            Some("error"),
            Some("success"),
            Some("unknown"),
        ] {
            let mut p = serde_json::json!({"label":"Kit"});
            if let Some(status) = status {
                p["status"] = status.into();
            }
            let item: IntegrationViewItem = serde_json::from_value(
                serde_json::json!({"id":"i","label":"l","detail":"d","presentation":p}),
            )
            .unwrap();
            assert_eq!(
                item.presentation.unwrap().status.is_some(),
                status.is_some()
            );
        }
        let legacy: IntegrationViewItem =
            serde_json::from_str(r#"{"id":"i","label":"l","detail":"d"}"#).unwrap();
        assert!(legacy.presentation.is_none());
        assert_eq!(
            serde_json::to_value(legacy)
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            3
        );
        let legacy: IntegrationViewsInfo =
            serde_json::from_str(r#"{"version":1,"sources":[]}"#).unwrap();
        assert_eq!(legacy.supported_versions, None);
    }

    #[test]
    fn integration_views_raw_json_duplicate_fields_are_rejected() {
        // Do not round-trip through Value: a map would hide duplicate keys.
        for raw in [
            r#"{"id":"test","method":"integration.view.open","params":{"source":"a","source":"b","version":1}}"#,
            r#"{"id":"test","method":"integration.view.open","params":{"source":"a","version":1,"version":1}}"#,
            r#"{"id":"test","method":"integration.view.poll","params":{"source":"a","lease":"l","lease":"other","epoch":"e"}}"#,
            r#"{"id":"test","method":"integration.view.replace","params":{"source":"a","lease":"l","epoch":"e","revision":1,"items":[{"id":"i","label":"one","label":"two","detail":"d"}]}}"#,
            r#"{"id":"test","method":"integration.view.replace","params":{"source":"a","lease":"l","epoch":"e","revision":1,"items":[{"id":"i","label":"one","detail":"d","information":{},"information":{}}]}}"#,
            r#"{"id":"test","method":"integration.view.replace","params":{"source":"a","lease":"l","epoch":"e","revision":1,"items":[{"id":"i","label":"one","detail":"d","information":{"activity":["first"],"activity":["second"]}}]}}"#,
        ] {
            assert!(serde_json::from_str::<crate::api::schema::Request>(raw).is_err());
        }
    }

    #[test]
    fn integration_views_params_and_items_reject_unknown_fields() {
        assert!(serde_json::from_str::<ViewOpenParams>(
            r#"{"source":"test","version":1,"exec":"no"}"#
        )
        .is_err());
        assert!(serde_json::from_str::<ViewOwnerParams>(
            r#"{"source":"test","lease":"l","epoch":"e","target":"no"}"#
        )
        .is_err());
        assert!(serde_json::from_str::<ViewReplaceParams>(
            r#"{"source":"test","lease":"l","epoch":"e","revision":1,"items":[],"color":"red"}"#
        )
        .is_err());
        assert!(serde_json::from_str::<IntegrationViewItem>(
            r#"{"id":"i","label":"l","detail":"d","exec":"no"}"#
        )
        .is_err());
    }
}

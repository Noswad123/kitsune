use std::collections::HashMap;

use super::*;

fn protocol_schema_entry<T: schemars::JsonSchema>(name: &str) -> serde_json::Value {
    let mut schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
    rewrite_schema_refs(&mut schema, name);
    schema
}

fn rewrite_schema_refs(value: &mut serde_json::Value, schema_name: &str) {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(serde_json::Value::String(reference)) = object.get_mut("$ref") {
                if let Some(path) = reference.strip_prefix("#/") {
                    *reference = format!("#/schemas/{schema_name}/{path}");
                }
            }
            for child in object.values_mut() {
                rewrite_schema_refs(child, schema_name);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                rewrite_schema_refs(item, schema_name);
            }
        }
        _ => {}
    }
}

fn protocol_schema_document() -> serde_json::Value {
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Kitsune API",
        "schema_version": 1,
        "protocol": crate::protocol::PROTOCOL_VERSION,
        "schemas": {
            "request": protocol_schema_entry::<Request>("request"),
            "success_response": protocol_schema_entry::<SuccessResponse>("success_response"),
            "error_response": protocol_schema_entry::<ErrorResponse>("error_response"),
            "event": protocol_schema_entry::<EventEnvelope>("event"),
            "subscription_event": protocol_schema_entry::<SubscriptionEventEnvelope>("subscription_event"),
        },
    })
}

#[test]
fn request_uses_dot_method_names() {
    let request = Request {
        id: "req_1".into(),
        method: Method::WorkspaceCreate(WorkspaceCreateParams {
            cwd: Some("/tmp".into()),
            focus: true,
            label: Some("api".into()),
            env: Default::default(),
        }),
    };

    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["method"], "workspace.create");
}

#[test]
fn historical_integration_install_success_responses_round_trip_all_six_targets() {
    let targets = [
        ("pi", IntegrationTarget::Pi),
        ("claude", IntegrationTarget::Claude),
        ("codex", IntegrationTarget::Codex),
        ("copilot", IntegrationTarget::Copilot),
        ("opencode", IntegrationTarget::Opencode),
        ("djinn", IntegrationTarget::Djinn),
    ];
    assert_eq!(targets.len(), IntegrationTarget::ALL.len());
    for (name, target) in targets {
        let historical = serde_json::json!({
            "id":"historical-install", "result":{
                "type":"integration_install", "target":name,
                "details":{"messages":["legacy install succeeded", "preserve historical output"]}
            }
        });
        let decoded: SuccessResponse = serde_json::from_value(historical.clone()).unwrap();
        assert_eq!(
            decoded,
            SuccessResponse {
                id: "historical-install".into(),
                result: ResponseResult::IntegrationInstall {
                    target,
                    details: IntegrationInstallResult {
                        messages: vec![
                            "legacy install succeeded".into(),
                            "preserve historical output".into()
                        ]
                    }
                }
            }
        );
        assert_eq!(serde_json::to_value(decoded).unwrap(), historical);
    }
}

#[test]
fn integration_views_requests_and_results_round_trip_with_explicit_types() {
    let owner = ViewOwnerParams {
        source: "example".into(),
        lease: "lease".into(),
        epoch: "epoch".into(),
    };
    for (name, method) in [
        (
            "integration.view.open",
            Method::ViewOpen(ViewOpenParams {
                source: owner.source.clone(),
                version: 1,
            }),
        ),
        (
            "integration.view.replace",
            Method::ViewReplace(ViewReplaceParams {
                source: owner.source.clone(),
                lease: owner.lease.clone(),
                epoch: owner.epoch.clone(),
                revision: 1,
                items: Vec::new(),
            }),
        ),
        ("integration.view.poll", Method::ViewPoll(owner.clone())),
        ("integration.view.close", Method::ViewClose(owner.clone())),
    ] {
        let request = Request {
            id: "request".into(),
            method,
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["method"], name);
        assert_eq!(serde_json::from_value::<Request>(json).unwrap(), request);
    }
    for method in ["view.open", "view.replace", "view.poll", "view.close"] {
        assert!(serde_json::from_value::<Request>(serde_json::json!({
            "id": "obsolete", "method": method,
            "params": { "source": "example", "version": 1 }
        }))
        .is_err());
    }
    for (name, result) in [
        (
            "view_opened",
            ResponseResult::ViewOpened {
                lease: owner.lease,
                epoch: owner.epoch.clone(),
                revision: 0,
                ttl_ms: 5000,
            },
        ),
        (
            "view_replaced",
            ResponseResult::ViewReplaced {
                epoch: owner.epoch.clone(),
                revision: 1,
            },
        ),
        (
            "view_intents",
            ResponseResult::ViewIntents {
                epoch: owner.epoch.clone(),
                revision: 1,
                intents: vec![IntegrationViewIntent {
                    epoch: owner.epoch.clone(),
                    revision: 1,
                    item_id: "item".into(),
                }],
                ttl_ms: 5000,
            },
        ),
        ("view_closed", ResponseResult::ViewClosed {}),
    ] {
        let response = SuccessResponse {
            id: "request".into(),
            result,
        };
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["result"]["type"], name);
        assert_eq!(
            serde_json::from_value::<SuccessResponse>(json).unwrap(),
            response
        );
    }
    assert_eq!(
        serde_json::to_value(IntegrationViewsInfo {
            version: 1,
            supported_versions: None,
            sources: vec![IntegrationViewSourceInfo {
                id: "inactive".into(),
                epoch: None
            }],
        })
        .unwrap(),
        serde_json::json!({ "version": 1, "sources": [{ "id": "inactive", "epoch": null }] })
    );
}

#[test]
fn command_submission_requests_are_strict_and_round_trip() {
    let value = serde_json::json!({
        "id": "submit", "method": "pane.submit_command", "params": {
            "pane_id": "w1:p1", "expected_terminal_id": "terminal-1",
            "argv": ["/trusted/program", "literal argument", ""]
        }
    });
    let request: Request = serde_json::from_value(value.clone()).unwrap();
    assert!(matches!(&request.method, Method::PaneSubmitCommand(_)));
    assert_eq!(serde_json::to_value(request).unwrap(), value);
    for field in ["pane_id", "expected_terminal_id", "argv"] {
        let mut absent = value.clone();
        absent["params"].as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<Request>(absent).is_err());
        let mut null = value.clone();
        null["params"][field] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Request>(null).is_err());
    }
    let mut extra = value;
    extra["params"]["agent"] = serde_json::json!("must not be a generic command field");
    assert!(serde_json::from_value::<Request>(extra).is_err());
}

#[test]
fn command_submission_discovery_is_optional_for_old_snapshots() {
    let old = serde_json::json!({
        "version": "test", "protocol": 18, "workspaces": [], "tabs": [],
        "panes": [], "layouts": [], "agents": []
    });
    let snapshot: SessionSnapshot = serde_json::from_value(old.clone()).unwrap();
    assert!(snapshot.command_submission.is_none());
    assert!(serde_json::to_value(snapshot)
        .unwrap()
        .get("command_submission")
        .is_none());
    let mut current = old;
    current["command_submission"] = serde_json::json!({"version": 1});
    assert_eq!(
        serde_json::from_value::<SessionSnapshot>(current.clone())
            .unwrap()
            .command_submission,
        Some(CommandSubmissionInfo { version: 1 })
    );
    for version in [
        serde_json::json!(true),
        serde_json::json!("1"),
        serde_json::Value::Null,
    ] {
        current["command_submission"]["version"] = version;
        assert!(serde_json::from_value::<SessionSnapshot>(current.clone()).is_err());
    }
}

#[test]
fn agent_start_and_prompt_requests_round_trip() {
    let start = Request {
        id: "start".into(),
        method: Method::AgentStart(AgentStartParams {
            name: "reviewer".into(),
            kind: "pi".into(),
            pane_id: "w1:p2".into(),
            args: vec!["--no-session".into()],
            timeout_ms: Some(30_000),
        }),
    };
    let start_json = serde_json::to_value(&start).unwrap();
    assert_eq!(start_json["method"], "agent.start");
    assert_eq!(start_json["params"]["pane_id"], "w1:p2");
    assert_eq!(
        serde_json::from_value::<Request>(start_json).unwrap(),
        start
    );

    let prompt = Request {
        id: "prompt".into(),
        method: Method::AgentPrompt(AgentPromptParams {
            target: "reviewer".into(),
            text: "review this".into(),
            wait: None,
        }),
    };
    let prompt_json = serde_json::to_value(&prompt).unwrap();
    assert_eq!(prompt_json["method"], "agent.prompt");
    assert_eq!(
        serde_json::from_value::<Request>(prompt_json).unwrap(),
        prompt
    );

    let prompt_and_wait = Request {
        id: "prompt-and-wait".into(),
        method: Method::AgentPrompt(AgentPromptParams {
            target: "reviewer".into(),
            text: "review this".into(),
            wait: Some(AgentPromptWaitOptions {
                until: vec![AgentStatus::Idle, AgentStatus::Done],
                timeout_ms: Some(120_000),
            }),
        }),
    };
    let prompt_and_wait_json = serde_json::to_value(&prompt_and_wait).unwrap();
    assert_eq!(
        prompt_and_wait_json["params"]["wait"]["until"],
        serde_json::json!(["idle", "done"])
    );
    assert_eq!(
        prompt_and_wait_json["params"]["wait"]["timeout_ms"],
        120_000
    );
    assert_eq!(
        serde_json::from_value::<Request>(prompt_and_wait_json).unwrap(),
        prompt_and_wait
    );
}

#[test]
fn bundled_protocol_schema_refs_resolve_inside_bundle() {
    fn assert_no_standalone_refs(value: &serde_json::Value) {
        match value {
            serde_json::Value::Object(object) => {
                if let Some(serde_json::Value::String(reference)) = object.get("$ref") {
                    assert!(
                        !reference.starts_with("#/$defs/"),
                        "schema bundle contains standalone ref {reference}"
                    );
                }
                for child in object.values() {
                    assert_no_standalone_refs(child);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    assert_no_standalone_refs(item);
                }
            }
            _ => {}
        }
    }

    assert_no_standalone_refs(&protocol_schema_document());
}

#[test]
fn generated_protocol_schema_artifact_is_current() {
    let actual = format!(
        "{}\n",
        serde_json::to_string_pretty(&protocol_schema_document()).unwrap()
    );
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("docs/next/api/kitsune-api.schema.json");

    if std::env::var_os("KITSUNE_UPDATE_API_SCHEMA").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &actual).unwrap();
        return;
    }

    let expected = std::fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "failed to read {}; run `KITSUNE_UPDATE_API_SCHEMA=1 just test-one generated_protocol_schema_artifact_is_current`: {err}",
            path.display()
        )
    });
    assert_eq!(
        expected,
        actual,
        "generated API schema artifact is stale; run `KITSUNE_UPDATE_API_SCHEMA=1 just test-one generated_protocol_schema_artifact_is_current`"
    );
}

#[test]
fn request_round_trips_for_server_stop() {
    let request = Request {
        id: "req_stop".into(),
        method: Method::ServerStop(EmptyParams::default()),
    };

    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["method"], "server.stop");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, request);
}

#[test]
fn request_round_trips_for_server_reload_config() {
    let request = Request {
        id: "req_reload".into(),
        method: Method::ServerReloadConfig(EmptyParams::default()),
    };

    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["method"], "server.reload_config");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, request);
}

#[test]
fn request_round_trips_for_server_reload_agent_manifests() {
    let request = Request {
        id: "req_reload_agent_manifests".into(),
        method: Method::ServerReloadAgentManifests(EmptyParams::default()),
    };

    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["method"], "server.reload_agent_manifests");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, request);
}

#[test]
fn request_round_trips_for_server_agent_manifests() {
    let request = Request {
        id: "req_agent_manifests".into(),
        method: Method::ServerAgentManifests(EmptyParams::default()),
    };

    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["method"], "server.agent_manifests");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, request);
}

#[test]
fn request_round_trips_for_agent_explain() {
    let request = Request {
        id: "req_agent_explain".into(),
        method: Method::AgentExplain(AgentTarget {
            target: "agent-1".into(),
        }),
    };

    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["method"], "agent.explain");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, request);
}

#[test]
fn notification_show_request_parses() {
    let json = r#"{"id":"req_1","method":"notification.show","params":{"title":"build failed","body":"api workspace","position":"top-left","sound":"request"}}"#;
    let request: Request = serde_json::from_str(json).unwrap();
    let Method::NotificationShow(params) = request.method else {
        panic!("wrong method parsed");
    };
    assert_eq!(params.title, "build failed");
    assert_eq!(params.body.as_deref(), Some("api workspace"));
    assert_eq!(
        params.position,
        Some(crate::config::ToastKitsunePosition::TopLeft)
    );
    assert_eq!(params.sound, NotificationShowSound::Request);
}

#[test]
fn notification_show_sound_defaults_to_none() {
    let json = r#"{"id":"req_1","method":"notification.show","params":{"title":"build failed"}}"#;
    let request: Request = serde_json::from_str(json).unwrap();
    let Method::NotificationShow(params) = request.method else {
        panic!("wrong method parsed");
    };

    assert_eq!(params.sound, NotificationShowSound::None);
}

#[test]
fn client_window_title_requests_round_trip() {
    let set = Request {
        id: "req_title_set".into(),
        method: Method::ClientWindowTitleSet(ClientWindowTitleSetParams {
            title: "kitsune api".into(),
        }),
    };
    let json = serde_json::to_value(&set).unwrap();
    assert_eq!(json["method"], "client.window_title.set");
    assert_eq!(json["params"]["title"], "kitsune api");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, set);

    let clear = Request {
        id: "req_title_clear".into(),
        method: Method::ClientWindowTitleClear(EmptyParams::default()),
    };
    let json = serde_json::to_value(&clear).unwrap();
    assert_eq!(json["method"], "client.window_title.clear");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, clear);
}

#[test]
fn agent_view_requests_round_trip() {
    let set_json = serde_json::json!({
        "id": "view-set",
        "method": "agent.view.set",
        "params": {
            "source": "example.views",
            "label": "current + attention",
            "filter": {
                "op": "any",
                "filters": [
                    {
                        "op": "eq",
                        "field": "workspace_id",
                        "value": {"context": "current_workspace_id"}
                    },
                    {
                        "op": "in",
                        "field": "status",
                        "values": ["blocked", "done"]
                    }
                ]
            },
            "sort": [
                {"field": "attention", "order": "desc"},
                {"field": "state_change_seq", "order": "desc"}
            ]
        }
    });
    let request: Request = serde_json::from_value(set_json.clone()).unwrap();
    assert!(matches!(request.method, Method::AgentViewSet(_)));
    assert_eq!(serde_json::to_value(request).unwrap(), set_json);

    let clear_json = serde_json::json!({
        "id": "view-clear",
        "method": "agent.view.clear",
        "params": {"source": "example.views"}
    });
    let request: Request = serde_json::from_value(clear_json.clone()).unwrap();
    assert!(matches!(request.method, Method::AgentViewClear(_)));
    assert_eq!(serde_json::to_value(request).unwrap(), clear_json);
}

#[test]
fn historical_agent_success_dtos_still_decode_after_retirement() {
    let agent = serde_json::json!({
        "terminal_id":"term_1", "name":"historical", "agent":"pi", "agent_status":"idle",
        "workspace_id":"w1", "tab_id":"w1:t1", "pane_id":"w1:p1", "focused":true,
        "revision":0, "interactive_ready":true, "launch_pending":false,
    });
    for result in [
        serde_json::json!({"type":"agent_info", "agent":agent}),
        serde_json::json!({"type":"agent_started", "agent":agent, "argv":["pi"]}),
        serde_json::json!({"type":"agent_prompted", "agent":agent}),
        serde_json::json!({"type":"agent_list", "agents":[agent]}),
        serde_json::json!({"type":"agent_view", "active":true, "source":"historical"}),
        serde_json::json!({"type":"agent_explain", "explain":{"agent":"pi"}}),
    ] {
        let response: SuccessResponse = serde_json::from_value(serde_json::json!({
            "id":"historical", "result":result,
        }))
        .unwrap();
        assert_eq!(response.id, "historical");
        assert_eq!(
            serde_json::to_value(response).unwrap()["result"]["type"],
            result["type"]
        );
    }
}

#[test]
fn unknown_method_is_rejected() {
    let json = r#"{"id":"req_1","method":"nope","params":{}}"#;
    let err = serde_json::from_str::<Request>(json)
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown variant"));
}

#[test]
fn missing_required_params_are_rejected() {
    let json = r#"{"id":"req_1","method":"pane.send_text","params":{"pane_id":"p_1"}}"#;
    let err = serde_json::from_str::<Request>(json)
        .unwrap_err()
        .to_string();
    assert!(err.contains("text"));
}

#[test]
fn pane_send_input_defaults_to_empty_text_and_keys() {
    let json = r#"
    {
        "id": "req_1",
        "method": "pane.send_input",
        "params": {
            "pane_id": "p_1"
        }
    }
    "#;

    let request: Request = serde_json::from_str(json).unwrap();
    let Method::PaneSendInput(params) = request.method else {
        panic!("wrong method parsed");
    };
    assert_eq!(params.pane_id, "p_1");
    assert!(params.text.is_empty());
    assert!(params.keys.is_empty());
}

#[test]
fn pane_wait_for_output_defaults_strip_ansi_to_true() {
    let json = r#"
    {
        "id": "req_1",
        "method": "pane.wait_for_output",
        "params": {
            "pane_id": "p_1",
            "source": "recent",
            "match": { "type": "substring", "value": "ready" }
        }
    }
    "#;

    let request: Request = serde_json::from_str(json).unwrap();
    let Method::PaneWaitForOutput(params) = request.method else {
        panic!("wrong method parsed");
    };
    assert!(params.strip_ansi);
}

#[test]
fn pane_read_defaults_to_text_format() {
    let json = r#"
    {
        "id": "req_1",
        "method": "pane.read",
        "params": {
            "pane_id": "p_1",
            "source": "visible"
        }
    }
    "#;

    let request: Request = serde_json::from_str(json).unwrap();
    let Method::PaneRead(params) = request.method else {
        panic!("wrong method parsed");
    };
    assert_eq!(params.format, ReadFormat::Text);
}

#[test]
fn pane_current_request_round_trips() {
    let request = Request {
        id: "req_current".into(),
        method: Method::PaneCurrent(PaneCurrentParams {
            caller_pane_id: Some("w1-1".into()),
        }),
    };

    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["method"], "pane.current");
    assert_eq!(json["params"]["caller_pane_id"], "w1-1");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, request);
}

#[test]
fn pane_process_info_request_round_trips() {
    let request = Request {
        id: "req_process_info".into(),
        method: Method::PaneProcessInfo(PaneProcessInfoParams {
            pane_id: Some("w1-1".into()),
        }),
    };

    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["method"], "pane.process_info");
    assert_eq!(json["params"]["pane_id"], "w1-1");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, request);
}

#[test]
fn event_envelope_round_trips() {
    let events = [
        EventEnvelope {
            event: EventKind::PaneOutputChanged,
            data: EventData::PaneOutputChanged {
                pane_id: "p_1".into(),
                workspace_id: "w_1".into(),
                revision: 42,
            },
        },
        EventEnvelope {
            event: EventKind::WorkspaceMoved,
            data: EventData::WorkspaceMoved {
                workspace_id: "w_1".into(),
                insert_index: 2,
                workspaces: vec![],
            },
        },
        EventEnvelope {
            event: EventKind::TabMoved,
            data: EventData::TabMoved {
                tab_id: "w_1:1".into(),
                workspace_id: "w_1".into(),
                insert_index: 1,
                tabs: vec![],
            },
        },
        EventEnvelope {
            event: EventKind::LayoutUpdated,
            data: EventData::LayoutUpdated {
                layout: PaneLayoutSnapshot {
                    workspace_id: "w_1".into(),
                    tab_id: "w_1:1".into(),
                    zoomed: false,
                    area: PaneLayoutRect {
                        x: 0,
                        y: 0,
                        width: 100,
                        height: 24,
                    },
                    focused_pane_id: "w_1-1".into(),
                    panes: vec![PaneLayoutPane {
                        pane_id: "w_1-1".into(),
                        focused: true,
                        rect: PaneLayoutRect {
                            x: 0,
                            y: 0,
                            width: 100,
                            height: 24,
                        },
                    }],
                    splits: vec![],
                },
            },
        },
    ];

    for event in events {
        let json = serde_json::to_string(&event).unwrap();
        let restored: EventEnvelope = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, event);
    }
}

#[test]
fn subscribe_request_parses_parameterized_subscriptions() {
    let json = r#"
    {
        "id": "sub_1",
        "method": "events.subscribe",
        "params": {
            "subscriptions": [
                {
                    "type": "pane.output_matched",
                    "pane_id": "p_1_1",
                    "source": "recent",
                    "lines": 200,
                    "match": { "type": "substring", "value": "auth: received" }
                },
                {
                    "type": "pane.agent_status_changed",
                    "pane_id": "p_1_1",
                    "agent_status": "done"
                },
                {
                    "type": "pane.scroll_changed",
                    "pane_id": "p_1_1"
                }
            ]
        }
    }
    "#;

    let request: Request = serde_json::from_str(json).unwrap();
    let Method::EventsSubscribe(params) = request.method else {
        panic!("wrong method parsed");
    };
    assert_eq!(params.subscriptions.len(), 3);
    assert!(matches!(
        &params.subscriptions[0],
        Subscription::PaneOutputMatched {
            pane_id,
            source: ReadSource::Recent,
            lines: Some(200),
            r#match: OutputMatch::Substring { value },
            strip_ansi: true,
        } if pane_id == "p_1_1" && value == "auth: received"
    ));
    assert!(matches!(
        &params.subscriptions[1],
        Subscription::PaneAgentStatusChanged {
            pane_id,
            agent_status: Some(AgentStatus::Done),
        } if pane_id == "p_1_1"
    ));
    assert!(matches!(
        &params.subscriptions[2],
        Subscription::PaneScrollChanged { pane_id } if pane_id == "p_1_1"
    ));
}

#[test]
fn subscription_event_envelope_round_trips() {
    let event = SubscriptionEventEnvelope {
        event: SubscriptionEventKind::PaneOutputMatched,
        data: SubscriptionEventData::PaneOutputMatched(PaneOutputMatchedEvent {
            pane_id: "p_1_1".into(),
            matched_line: "auth: received".into(),
            read: PaneReadResult {
                pane_id: "p_1_1".into(),
                workspace_id: "w_1".into(),
                tab_id: "t_1_1".into(),
                source: ReadSource::Recent,
                format: ReadFormat::Text,
                text: "auth: received\n".into(),
                revision: 0,
                truncated: false,
            },
        }),
    };

    let json = serde_json::to_string(&event).unwrap();
    assert!(json.contains("\"event\":\"pane.output_matched\""));
    let restored: SubscriptionEventEnvelope = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, event);
}

#[test]
fn scroll_changed_subscription_event_round_trips() {
    let event = SubscriptionEventEnvelope {
        event: SubscriptionEventKind::ScrollChanged,
        data: SubscriptionEventData::ScrollChanged(PaneScrollChangedEvent {
            pane_id: "p_1_1".into(),
            workspace_id: "w_1".into(),
            scroll: PaneScrollInfo {
                offset_from_bottom: 12,
                max_offset_from_bottom: 240,
                viewport_rows: 30,
            },
        }),
    };

    let json = serde_json::to_string(&event).unwrap();
    assert!(json.contains("\"event\":\"pane.scroll_changed\""));
    let restored: SubscriptionEventEnvelope = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, event);
}

#[test]
fn success_response_round_trips() {
    let response = SuccessResponse {
        id: "req_1".into(),
        result: ResponseResult::Pong {
            version: "0.1.2".into(),
            protocol: 6,
            capabilities: Some(ServerCapabilities {
                live_handoff: true,
                detached_server_daemon: true,
                embedded_app: true,
            }),
        },
    };

    let json = serde_json::to_string(&response).unwrap();
    let restored: SuccessResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, response);
}

#[test]
fn server_capabilities_embedded_app_round_trips() {
    for embedded_app in [false, true] {
        let capabilities = ServerCapabilities {
            live_handoff: true,
            detached_server_daemon: true,
            embedded_app,
        };
        let json = serde_json::to_value(&capabilities).unwrap();
        assert_eq!(json["embedded_app"], embedded_app);
        assert_eq!(
            serde_json::from_value::<ServerCapabilities>(json).unwrap(),
            capabilities
        );
    }
}

#[test]
fn server_capabilities_missing_optional_fields_default_false() {
    for json in [
        serde_json::json!({"live_handoff": true}),
        serde_json::json!({"live_handoff": true, "detached_server_daemon": true}),
    ] {
        let capabilities: ServerCapabilities = serde_json::from_value(json.clone()).unwrap();
        assert!(!capabilities.embedded_app);
        assert_eq!(
            capabilities.detached_server_daemon,
            json["detached_server_daemon"].as_bool().unwrap_or(false)
        );
    }

    let response: SuccessResponse = serde_json::from_value(serde_json::json!({
        "id": "req_1",
        "result": {"type": "pong", "version": "0.1.2", "protocol": 6}
    }))
    .unwrap();
    assert!(matches!(
        response.result,
        ResponseResult::Pong {
            capabilities: None,
            ..
        }
    ));
}

#[test]
fn server_capabilities_schema_advertises_optional_embedded_app() {
    let schema = serde_json::to_value(schemars::schema_for!(ServerCapabilities)).unwrap();
    assert_eq!(schema["properties"]["embedded_app"]["type"], "boolean");
    assert_eq!(schema["properties"]["embedded_app"]["default"], false);
    assert!(!schema["required"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("embedded_app")));
}

#[test]
fn pane_annotate_requires_explicit_nullable_text_and_fences() {
    for text in [serde_json::json!("Build: running"), serde_json::Value::Null] {
        let value = serde_json::json!({
            "id": "annotation", "method": "pane.annotate",
            "params": {
                "pane_id": "w1:p1", "expected_terminal_id": "term_1",
                "annotation_epoch": "epoch_1", "source": "build",
                "revision": u64::MAX, "text": text, "ttl_ms": 5000
            }
        });
        let request: Request = serde_json::from_value(value.clone()).unwrap();
        assert!(matches!(&request.method, Method::PaneAnnotate(_)));
        assert_eq!(serde_json::to_value(&request).unwrap(), value);
        assert!(crate::api::request_changes_ui(&request));
        for field in [
            "pane_id",
            "expected_terminal_id",
            "annotation_epoch",
            "source",
            "revision",
            "text",
            "ttl_ms",
        ] {
            let mut missing = value.clone();
            missing["params"].as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<Request>(missing).is_err(),
                "missing {field}"
            );
        }
        for field in [
            "pane_id",
            "expected_terminal_id",
            "annotation_epoch",
            "source",
            "revision",
            "text",
            "ttl_ms",
        ] {
            let mut wrong_type = value.clone();
            wrong_type["params"][field] = serde_json::json!(true);
            assert!(
                serde_json::from_value::<Request>(wrong_type).is_err(),
                "boolean {field}"
            );
        }
        for field in ["revision", "ttl_ms"] {
            for invalid in [
                serde_json::json!(-1),
                serde_json::json!(1.5),
                serde_json::json!("1"),
                serde_json::Value::Null,
            ] {
                let mut wrong_type = value.clone();
                wrong_type["params"][field] = invalid;
                assert!(
                    serde_json::from_value::<Request>(wrong_type).is_err(),
                    "invalid {field}"
                );
            }
            let overflow = serde_json::to_string(&value).unwrap().replace(
                &format!("\"{field}\":{}", value["params"][field]),
                &format!("\"{field}\":18446744073709551616"),
            );
            assert!(
                serde_json::from_str::<Request>(&overflow).is_err(),
                "overflow {field}"
            );
        }
        let mut unknown = value;
        unknown["params"]["agent"] = serde_json::json!("not-allowed");
        assert!(serde_json::from_value::<Request>(unknown).is_err());
    }
    let schema = serde_json::to_value(schemars::schema_for!(PaneAnnotateParams)).unwrap();
    assert!(schema["required"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("text")));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["text"]["type"],
        serde_json::json!(["string", "null"])
    );
}

#[test]
fn annotation_snapshot_descriptor_is_optional_and_advertised() {
    let old = serde_json::json!({
        "version": "old", "protocol": 18, "workspaces": [], "tabs": [],
        "panes": [], "layouts": [], "agents": []
    });
    let mut snapshot: SessionSnapshot = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(snapshot.annotations, None);
    assert_eq!(serde_json::to_value(&snapshot).unwrap(), old);
    for sources in [Vec::new(), vec!["build".to_owned(), "tests".to_owned()]] {
        snapshot.annotations = Some(AnnotationInfo {
            epoch: "epoch_1".into(),
            sources: sources.clone(),
            valid_until_unix_ms: false,
        });
        let value = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(
            value["annotations"],
            serde_json::json!({"epoch": "epoch_1", "sources": sources})
        );
        assert_eq!(
            serde_json::from_value::<SessionSnapshot>(value).unwrap(),
            snapshot
        );
        snapshot.annotations.as_mut().unwrap().valid_until_unix_ms = true;
        let value = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(value["annotations"]["valid_until_unix_ms"], true);
        assert_eq!(
            serde_json::from_value::<SessionSnapshot>(value).unwrap(),
            snapshot
        );
    }
}

#[test]
fn annotation_deadline_is_optional_nonnull_integer_with_bounded_schema() {
    let base = serde_json::json!({
        "id": "annotation", "method": "pane.annotate", "params": {
            "pane_id": "w1:p1", "expected_terminal_id": "term_1",
            "annotation_epoch": "epoch_1", "source": "build",
            "revision": 1, "text": null, "ttl_ms": 5000
        }
    });
    for deadline in [0, 1, crate::annotations::MAX_VALID_UNTIL_UNIX_MS, u64::MAX] {
        let mut value = base.clone();
        value["params"]["valid_until_unix_ms"] = serde_json::json!(deadline);
        let request: Request = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), value);
    }
    // Parsed u64 values above the safe bound are rejected by the handler, not decoding.
    for invalid in [
        serde_json::Value::Null,
        serde_json::json!(true),
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!("1"),
    ] {
        let mut value = base.clone();
        value["params"]["valid_until_unix_ms"] = invalid;
        assert!(serde_json::from_value::<Request>(value).is_err());
    }
    let overflow = serde_json::to_string(&base).unwrap().replace(
        "\"ttl_ms\":5000",
        "\"ttl_ms\":5000,\"valid_until_unix_ms\":18446744073709551616",
    );
    assert!(serde_json::from_str::<Request>(&overflow).is_err());
    let schema = serde_json::to_value(schemars::schema_for!(PaneAnnotateParams)).unwrap();
    assert!(!schema["required"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("valid_until_unix_ms")));
    let deadline = &schema["properties"]["valid_until_unix_ms"];
    assert_eq!(deadline["type"], "integer");
    assert_eq!(deadline["minimum"], 0);
    assert_eq!(
        deadline["maximum"],
        crate::annotations::MAX_VALID_UNTIL_UNIX_MS
    );

    for support in [serde_json::json!(false), serde_json::json!(true)] {
        let descriptor: AnnotationInfo = serde_json::from_value(serde_json::json!({
            "epoch": "epoch_1", "sources": [], "valid_until_unix_ms": support
        }))
        .unwrap();
        assert_eq!(descriptor.valid_until_unix_ms, support.as_bool().unwrap());
    }
    for invalid in [
        serde_json::Value::Null,
        serde_json::json!(1),
        serde_json::json!("true"),
    ] {
        assert!(serde_json::from_value::<AnnotationInfo>(serde_json::json!({
            "epoch": "epoch_1", "sources": [], "valid_until_unix_ms": invalid
        }))
        .is_err());
    }
}

#[test]
fn session_snapshot_request_and_response_round_trip() {
    let request = Request {
        id: "req_snapshot".into(),
        method: Method::SessionSnapshot(EmptyParams::default()),
    };
    let json = serde_json::to_string(&request).unwrap();
    assert!(json.contains("\"method\":\"session.snapshot\""));
    let restored: Request = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, request);

    let response = SuccessResponse {
        id: "req_snapshot".into(),
        result: ResponseResult::SessionSnapshot {
            snapshot: Box::new(SessionSnapshot {
                version: "0.1.2".into(),
                protocol: 16,
                annotations: None,
                command_submission: None,
                process_observation: None,
                integration_views: None,
                terminal_navigation: None,
                focused_workspace_id: None,
                focused_tab_id: None,
                focused_pane_id: None,
                workspaces: Vec::new(),
                tabs: Vec::new(),
                panes: Vec::new(),
                layouts: Vec::new(),
                agents: Vec::new(),
            }),
        },
    };
    let json = serde_json::to_string(&response).unwrap();
    assert!(json.contains("\"type\":\"session_snapshot\""));
    let restored: SuccessResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, response);
}

#[test]
fn session_snapshot_process_observation_is_optional_and_round_trips() {
    let old = serde_json::json!({
        "version": "0.1.2", "protocol": 16,
        "workspaces": [], "tabs": [], "panes": [], "layouts": [], "agents": []
    });
    let snapshot: SessionSnapshot = serde_json::from_value(old).unwrap();
    assert!(snapshot.process_observation.is_none());
    assert!(serde_json::to_value(&snapshot)
        .unwrap()
        .get("process_observation")
        .is_none());

    // Check every advertised contract even when testing on Linux. Windows must
    // never be described as neutral while its candidate selection is agent-aware.
    for (version, platform, scope, selection, argument_policy, source) in [
        (
            1,
            "linux",
            "pane_foreground_cohort",
            "unclassified",
            None,
            include_str!("../../platform/linux.rs"),
        ),
        (
            2,
            "macos",
            "pane_foreground_cohort",
            "unclassified",
            Some(crate::platform::macos_observation::ARGUMENT_POLICY),
            include_str!("../../platform/macos.rs"),
        ),
        (
            1,
            "windows",
            "selected_process",
            "legacy_agent_aware",
            None,
            include_str!("../../platform/windows.rs"),
        ),
    ] {
        for (key, value) in [
            ("platform", platform),
            ("scope", scope),
            ("selection", selection),
        ] {
            assert!(source.contains(&format!("{key}: \"{value}\"")));
        }
        assert!(source.contains(&format!("version: {version},")));
        if argument_policy.is_some() {
            assert!(
                source.contains("argument_policy: Some(super::macos_observation::ARGUMENT_POLICY)")
            );
        } else {
            assert!(source.contains("argument_policy: None"));
        }
        let mut descriptor = serde_json::json!({
            "version": version, "platform": platform, "scope": scope, "selection": selection
        });
        if let Some(policy) = argument_policy {
            assert_eq!(policy, "darwin_procargs2_lp64_v1");
            descriptor["argument_policy"] = policy.into();
        }
        let mut snapshot = snapshot.clone();
        snapshot.process_observation = Some(serde_json::from_value(descriptor.clone()).unwrap());
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["process_observation"], descriptor);
        assert_eq!(
            serde_json::from_value::<SessionSnapshot>(json).unwrap(),
            snapshot
        );
    }
    // Old descriptors remain readable, without acquiring the v2 guarantee.
    let old: ProcessObservationInfo = serde_json::from_value(serde_json::json!({
        "version": 1, "platform": "macos", "scope": "pane_foreground_cohort",
        "selection": "unclassified"
    }))
    .unwrap();
    assert_eq!(old.argument_policy, None);
    assert_eq!(old.version, 1);
}

#[test]
fn worktree_request_and_response_round_trip() {
    let request = Request {
        id: "req_worktree".into(),
        method: Method::WorktreeCreate(WorktreeCreateParams {
            workspace_id: Some("1".into()),
            branch: Some("worktree/api".into()),
            base: Some("HEAD".into()),
            focus: true,
            ..WorktreeCreateParams::default()
        }),
    };
    let json = serde_json::to_string(&request).unwrap();
    let restored: Request = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, request);

    let response = SuccessResponse {
        id: "req_worktree".into(),
        result: ResponseResult::WorktreeCreated {
            workspace: WorkspaceInfo {
                git_branch: Some("worktree/api".into()),
                workspace_id: "w_1".into(),
                number: 2,
                label: "kitsune".into(),
                focused: true,
                pane_count: 1,
                tab_count: 1,
                active_tab_id: "w_1:1".into(),
                agent_status: AgentStatus::Unknown,
                tokens: HashMap::new(),
                worktree: Some(WorkspaceWorktreeInfo {
                    repo_key: "/repo/kitsune/.git".into(),
                    repo_name: "kitsune".into(),
                    repo_root: "/repo/kitsune".into(),
                    checkout_path: "/worktrees/kitsune/worktree-api".into(),
                    is_linked_worktree: true,
                }),
            },
            tab: TabInfo {
                tab_id: "w_1:1".into(),
                workspace_id: "w_1".into(),
                number: 1,
                label: "kitsune".into(),
                focused: true,
                pane_count: 1,
                agent_status: AgentStatus::Unknown,
            },
            root_pane: PaneInfo {
                pane_id: "w_1-1".into(),
                terminal_id: "term_1".into(),
                workspace_id: "w_1".into(),
                tab_id: "w_1:1".into(),
                focused: true,
                cwd: Some("/worktrees/kitsune/worktree-api".into()),
                foreground_cwd: None,
                label: None,
                agent: None,
                title: None,
                terminal_title: None,
                terminal_title_stripped: None,
                display_agent: None,
                agent_status: AgentStatus::Unknown,
                state_labels: HashMap::new(),
                tokens: HashMap::new(),
                agent_session: None,
                scroll: None,
                revision: 0,
            },
            worktree: WorktreeInfo {
                path: "/worktrees/kitsune/worktree-api".into(),
                branch: Some("worktree/api".into()),
                is_bare: false,
                is_detached: false,
                is_prunable: false,
                is_linked_worktree: true,
                open_workspace_id: Some("w_1".into()),
                label: "kitsune".into(),
            },
        },
    };
    let json = serde_json::to_string(&response).unwrap();
    assert!(json.contains("\"type\":\"worktree_created\""));
    assert!(json.contains("\"worktree\""));
    let restored: SuccessResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, response);
}

#[test]
fn worktree_lifecycle_events_round_trip() {
    let subscription = Request {
        id: "sub_worktrees".into(),
        method: Method::EventsSubscribe(EventsSubscribeParams {
            subscriptions: vec![
                Subscription::WorktreeCreated {},
                Subscription::WorktreeOpened {},
                Subscription::WorktreeRemoved {},
            ],
        }),
    };
    let json = serde_json::to_string(&subscription).unwrap();
    assert!(json.contains("\"type\":\"worktree.created\""));
    assert!(json.contains("\"type\":\"worktree.opened\""));
    assert!(json.contains("\"type\":\"worktree.removed\""));
    let restored: Request = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, subscription);

    let workspace = WorkspaceInfo {
        git_branch: Some("worktree/api".into()),
        workspace_id: "w_2".into(),
        number: 2,
        label: "kitsune".into(),
        focused: true,
        pane_count: 1,
        tab_count: 1,
        active_tab_id: "w_2:1".into(),
        agent_status: AgentStatus::Unknown,
        tokens: HashMap::new(),
        worktree: Some(WorkspaceWorktreeInfo {
            repo_key: "/repo/kitsune/.git".into(),
            repo_name: "kitsune".into(),
            repo_root: "/repo/kitsune".into(),
            checkout_path: "/worktrees/kitsune/worktree-api".into(),
            is_linked_worktree: true,
        }),
    };
    let worktree = WorktreeInfo {
        path: "/worktrees/kitsune/worktree-api".into(),
        branch: Some("worktree/api".into()),
        is_bare: false,
        is_detached: false,
        is_prunable: false,
        is_linked_worktree: true,
        open_workspace_id: Some("w_2".into()),
        label: "kitsune".into(),
    };

    for event in [
        EventEnvelope {
            event: EventKind::WorktreeCreated,
            data: EventData::WorktreeCreated {
                workspace: workspace.clone(),
                worktree: worktree.clone(),
            },
        },
        EventEnvelope {
            event: EventKind::WorktreeOpened,
            data: EventData::WorktreeOpened {
                workspace: workspace.clone(),
                worktree: worktree.clone(),
                already_open: false,
            },
        },
        EventEnvelope {
            event: EventKind::WorktreeRemoved,
            data: EventData::WorktreeRemoved {
                workspace_id: "w_2".into(),
                workspace: Some(workspace.clone()),
                worktree: WorktreeInfo {
                    open_workspace_id: None,
                    ..worktree.clone()
                },
                forced: false,
            },
        },
        EventEnvelope {
            event: EventKind::WorkspaceClosed,
            data: EventData::WorkspaceClosed {
                workspace_id: "w_2".into(),
                workspace: Some(workspace.clone()),
            },
        },
    ] {
        let json = serde_json::to_string(&event).unwrap();
        let restored: EventEnvelope = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, event);
    }
}

#[test]
fn layout_export_apply_round_trip() {
    let root = LayoutNode::Split {
        direction: SplitDirection::Right,
        ratio: 0.6,
        first: Box::new(LayoutNode::Pane {
            pane: LayoutPane {
                label: Some("editor".into()),
                cwd: Some("/repo".into()),
                ..Default::default()
            },
        }),
        second: Box::new(LayoutNode::Pane {
            pane: LayoutPane {
                label: Some("tests".into()),
                command: Some(vec!["sh".into(), "-c".into(), "just test".into()]),
                env: HashMap::from([("KITSUNE_ROLE".into(), "tests".into())]),
                ..Default::default()
            },
        }),
    };

    let export = Request {
        id: "layout_export".into(),
        method: Method::LayoutExport(LayoutExportParams {
            tab_id: Some("w1:1".into()),
            pane_id: None,
        }),
    };
    let json = serde_json::to_string(&export).unwrap();
    assert!(json.contains("\"method\":\"layout.export\""));
    let restored: Request = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, export);

    let apply = Request {
        id: "layout_apply".into(),
        method: Method::LayoutApply(LayoutApplyParams {
            workspace_id: Some("w1".into()),
            tab_id: None,
            tab_label: Some("dev".into()),
            focus: true,
            root: root.clone(),
        }),
    };
    let json = serde_json::to_string(&apply).unwrap();
    assert!(json.contains("\"method\":\"layout.apply\""));
    let restored: Request = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, apply);

    let response = SuccessResponse {
        id: "layout_export".into(),
        result: ResponseResult::LayoutExport {
            layout: LayoutDescription {
                workspace_id: "w1".into(),
                tab_id: "w1:1".into(),
                zoomed: false,
                focused_pane_id: "w1-1".into(),
                root,
            },
        },
    };
    let json = serde_json::to_string(&response).unwrap();
    let restored: SuccessResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, response);

    let response = SuccessResponse {
        id: "layout_ratio".into(),
        result: ResponseResult::LayoutSplitRatioSet {
            layout: LayoutDescription {
                workspace_id: "w1".into(),
                tab_id: "w1:1".into(),
                zoomed: false,
                focused_pane_id: "w1-1".into(),
                root: LayoutNode::Pane {
                    pane: LayoutPane {
                        pane_id: Some("w1-1".into()),
                        ..Default::default()
                    },
                },
            },
        },
    };
    let json = serde_json::to_string(&response).unwrap();
    assert!(json.contains("\"type\":\"layout_split_ratio_set\""));
    let restored: SuccessResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, response);
}

#[test]
fn authority_mutation_requests_round_trip() {
    let workspace_move = Request {
        id: "move_ws".into(),
        method: Method::WorkspaceMove(WorkspaceMoveParams {
            workspace_id: "w1".into(),
            insert_index: 2,
        }),
    };
    let json = serde_json::to_value(&workspace_move).unwrap();
    assert_eq!(json["method"], "workspace.move");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, workspace_move);

    let tab_move = Request {
        id: "move_tab".into(),
        method: Method::TabMove(TabMoveParams {
            tab_id: "w1:1".into(),
            insert_index: 1,
        }),
    };
    let json = serde_json::to_value(&tab_move).unwrap();
    assert_eq!(json["method"], "tab.move");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, tab_move);

    let pane_focus = Request {
        id: "focus_pane".into(),
        method: Method::PaneFocus(PaneTarget {
            pane_id: "w1:1".into(),
        }),
    };
    let json = serde_json::to_value(&pane_focus).unwrap();
    assert_eq!(json["method"], "pane.focus");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, pane_focus);

    let split_ratio = Request {
        id: "set_ratio".into(),
        method: Method::LayoutSetSplitRatio(LayoutSetSplitRatioParams {
            tab_id: Some("w1:1".into()),
            pane_id: None,
            path: vec![false, true],
            ratio: 0.6,
        }),
    };
    let json = serde_json::to_value(&split_ratio).unwrap();
    assert_eq!(json["method"], "layout.set_split_ratio");
    let restored: Request = serde_json::from_value(json).unwrap();
    assert_eq!(restored, split_ratio);

    let subscription = Request {
        id: "sub_moves".into(),
        method: Method::EventsSubscribe(EventsSubscribeParams {
            subscriptions: vec![
                Subscription::WorkspaceMoved {},
                Subscription::TabMoved {},
                Subscription::LayoutUpdated {},
            ],
        }),
    };
    let json = serde_json::to_string(&subscription).unwrap();
    assert!(json.contains("\"type\":\"workspace.moved\""));
    assert!(json.contains("\"type\":\"tab.moved\""));
    assert!(json.contains("\"type\":\"layout.updated\""));
    let restored: Request = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, subscription);
}

#[test]
fn create_response_round_trips_with_root_pane() {
    let response = SuccessResponse {
        id: "req_2".into(),
        result: ResponseResult::TabCreated {
            tab: TabInfo {
                tab_id: "w_1:2".into(),
                workspace_id: "w_1".into(),
                number: 2,
                label: "review".into(),
                focused: false,
                pane_count: 1,
                agent_status: AgentStatus::Unknown,
            },
            root_pane: PaneInfo {
                pane_id: "w_1-3".into(),
                terminal_id: "term_example".into(),
                workspace_id: "w_1".into(),
                tab_id: "w_1:2".into(),
                focused: false,
                cwd: Some("/tmp/review".into()),
                foreground_cwd: None,
                label: None,
                agent: None,
                title: None,
                terminal_title: None,
                terminal_title_stripped: None,
                display_agent: None,
                agent_status: AgentStatus::Unknown,
                state_labels: HashMap::new(),
                tokens: HashMap::new(),
                agent_session: None,
                scroll: None,
                revision: 0,
            },
        },
    };

    let json = serde_json::to_string(&response).unwrap();
    assert!(json.contains("\"type\":\"tab_created\""));
    assert!(json.contains("\"root_pane\""));
    let restored: SuccessResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, response);
}

#[test]
fn error_response_round_trips() {
    let response = ErrorResponse {
        id: "req_1".into(),
        error: ErrorBody {
            code: "pane_not_found".into(),
            message: "pane p_1 not found".into(),
        },
    };

    let json = serde_json::to_string(&response).unwrap();
    let restored: ErrorResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, response);
}

#[test]
fn event_wait_parses_typed_match() {
    let json = r#"
    {
        "id": "req_9",
        "method": "events.wait",
        "params": {
            "match_event": {
                "event": "pane_agent_status_changed",
                "pane_id": "p_1",
                "agent_status": "done"
            },
            "timeout_ms": 30000
        }
    }
    "#;

    let request: Request = serde_json::from_str(json).unwrap();
    let Method::EventsWait(params) = request.method else {
        panic!("wrong method parsed");
    };
    assert_eq!(
        params.match_event,
        EventMatch::PaneAgentStatusChanged {
            pane_id: "p_1".into(),
            agent_status: AgentStatus::Done,
        }
    );
}

#[test]
fn popup_close_request_round_trips() {
    let request = Request {
        id: "popup-close".into(),
        method: Method::PopupClose(EmptyParams::default()),
    };

    let json = serde_json::to_value(request).unwrap();

    assert_eq!(json["method"], "popup.close");
    assert_eq!(json["params"], serde_json::json!({}));
}

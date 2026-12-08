use std::ffi::OsString;
use std::path::PathBuf;

use crate::api::schema::{Method, Request};
use crate::app::App;
use crate::config::Config;
use serde_json::Value;

// These process-environment tests must run serially. The runner supplies a disk-backed TMPDIR.
struct EnvGuard {
    root: PathBuf,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "kitsune-runtime-constructors-{}",
            uuid::Uuid::new_v4()
        ));
        let saved = [
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            crate::config::CONFIG_PATH_ENV_VAR,
            crate::session::SESSION_ENV_VAR,
            "KITSUNE_FAKE_PRODUCT_ANNOUNCEMENT_BODY",
            "KITSUNE_FAKE_PRODUCT_ANNOUNCEMENT_BODY_FILE",
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        std::fs::create_dir(&root).expect("create unique constructor fixture");
        let guard = Self { root, saved };
        std::env::set_var("XDG_CONFIG_HOME", guard.root.join("config"));
        std::env::set_var("XDG_STATE_HOME", guard.root.join("state"));
        std::env::set_var(
            crate::config::CONFIG_PATH_ENV_VAR,
            guard.root.join("config.toml"),
        );
        std::env::remove_var("KITSUNE_FAKE_PRODUCT_ANNOUNCEMENT_BODY");
        std::env::remove_var("KITSUNE_FAKE_PRODUCT_ANNOUNCEMENT_BODY_FILE");
        guard
    }

    fn session(&self, name: Option<&str>) {
        match name {
            Some(name) => std::env::set_var(crate::session::SESSION_ENV_VAR, name),
            None => std::env::remove_var(crate::session::SESSION_ENV_VAR),
        }
        assert!(crate::config::config_dir().starts_with(&self.root));
        assert!(crate::config::state_dir().starts_with(&self.root));
        assert!(crate::config::config_path().starts_with(&self.root));
        assert!(crate::session::data_dir().starts_with(&self.root));
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, original) in &self.saved {
            match original {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        if let Err(error) = std::fs::remove_dir_all(&self.root) {
            if std::thread::panicking() {
                eprintln!(
                    "constructor fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            } else {
                panic!(
                    "constructor fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            }
        }
    }
}

fn construct(config: &Config, no_session: bool) -> App {
    let (_, api_rx) = tokio::sync::mpsc::unbounded_channel();
    App::new(config, no_session, None, api_rx, Default::default())
}

fn describe(app: &mut App) -> Value {
    // Constructor and request-dispatch coverage only, not interactive-loop bootstrap policy.
    let response: Value = serde_json::from_str(&app.handle_api_request(Request {
        id: "constructor".into(),
        method: Method::RuntimeDescribe(Default::default()),
    }))
    .unwrap();
    let runtime = response["result"]["runtime"].clone();
    let incarnation = uuid::Uuid::parse_str(runtime["incarnation"].as_str().unwrap()).unwrap();
    assert_eq!(incarnation.get_version_num(), 4);
    assert_eq!(
        runtime.get("embedded_attachment").is_some(),
        app.state.embedded_attachment_available
    );
    assert!(app.state.workspaces.is_empty());
    assert!(app.state.terminals.is_empty());
    assert_eq!(app.terminal_runtimes.len(), 0);
    app.state.assert_invariants_for_test();
    runtime
}

fn capture(app: &App) -> crate::persist::SessionSnapshot {
    crate::persist::capture(
        &app.state.workspaces,
        &app.state.terminals,
        &app.terminal_runtimes,
        app.state.active,
        app.state.selected,
        app.state.sidebar_width,
        app.state.collapsed_sidebar_sections.clone(),
        app.state.collapsed_space_keys.clone(),
    )
}

fn assert_payload_omits_identity(payload: &[u8], runtime: &Value) {
    let text = std::str::from_utf8(payload).unwrap();
    for forbidden in [
        runtime["incarnation"].as_str().unwrap(),
        "runtime_incarnation",
        "runtime_session",
        "runtime_control",
        "embedded_attachment_available",
        "embedded_attachment",
        "\"incarnation\"",
        "\"session\"",
    ] {
        assert!(
            !text.contains(forbidden),
            "unexpected payload field/value: {forbidden}"
        );
    }
}

#[tokio::test]
async fn runtime_app_constructor_captures_session_and_empty_persisted_restore_gets_fresh_uuid() {
    let env = EnvGuard::new();
    let config = Config::default();
    for session in [None, Some("constructor-named")] {
        env.session(session);
        let mut source = construct(&config, true);
        let runtime = describe(&mut source);
        assert!(!source.state.embedded_attachment_available);
        assert!(runtime.get("embedded_attachment").is_none());
        // Model an advertised source so omission is checked with the flag enabled.
        source.state.embedded_attachment_available = true;
        let runtime = describe(&mut source);
        assert_eq!(runtime["session"], session.unwrap_or("default"));
        assert_eq!(describe(&mut source), runtime);
        source.state.sidebar_width = config.ui.sidebar_width + 1;
        let snapshot = capture(&source);
        crate::persist::save(&snapshot, None);
        let path = crate::session::data_dir().join("session.json");
        assert!(path.starts_with(&env.root));
        let payload = std::fs::read(&path).unwrap();
        assert_payload_omits_identity(&payload, &runtime);

        let mut restored = construct(&config, false);
        // The marker proves App::new read the fixture snapshot, not just an empty fallback.
        assert_eq!(restored.state.sidebar_width, config.ui.sidebar_width + 1);
        let restored_runtime = describe(&mut restored);
        assert!(!restored.state.embedded_attachment_available);
        assert!(restored_runtime.get("embedded_attachment").is_none());
        assert_ne!(restored_runtime["incarnation"], runtime["incarnation"]);
        assert_eq!(restored_runtime["session"], runtime["session"]);
        assert_eq!(describe(&mut restored), restored_runtime);

        env.session(if session.is_some() {
            None
        } else {
            Some("changed-session")
        });
        assert_eq!(describe(&mut source), runtime);
        assert_eq!(describe(&mut restored), restored_runtime);
        let mut fresh = construct(&config, true);
        let fresh_runtime = describe(&mut fresh);
        assert!(!fresh.state.embedded_attachment_available);
        assert_ne!(fresh_runtime["incarnation"], runtime["incarnation"]);
        assert_ne!(
            fresh_runtime["incarnation"],
            restored_runtime["incarnation"]
        );
        assert_eq!(
            fresh_runtime["session"],
            if session.is_some() {
                "default"
            } else {
                "changed-session"
            }
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_handoff_constructor_imports_empty_manifest_with_fresh_captured_identity() {
    let env = EnvGuard::new();
    let config = Config::default();
    for session in [None, Some("handoff-named")] {
        env.session(session);
        let mut source = construct(&config, true);
        assert!(!source.state.embedded_attachment_available);
        source.state.embedded_attachment_available = true;
        let runtime = describe(&mut source);
        source.state.sidebar_width = config.ui.sidebar_width + 1;
        let manifest =
            crate::server::handoff::manifest_for(capture(&source), Vec::new(), None, None).unwrap();
        assert_eq!(
            manifest.routing,
            Some(crate::server::handoff_routing::HandoffRouting::capture().unwrap())
        );
        let payload = serde_json::to_vec(&manifest).unwrap();
        assert_payload_omits_identity(&payload, &runtime);
        let manifest: crate::server::handoff::HandoffManifest =
            serde_json::from_slice(&payload).unwrap();
        assert!(manifest.snapshot.workspaces.is_empty());
        assert!(manifest.panes.is_empty());
        let mut imports = std::collections::HashMap::new();
        let (_, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut replacement = App::new_from_handoff(
            &config,
            None,
            api_rx,
            Default::default(),
            &manifest.snapshot,
            &mut imports,
        )
        .unwrap();
        assert!(imports.is_empty());
        assert!(!replacement.no_session);
        assert_eq!(replacement.state.sidebar_width, config.ui.sidebar_width + 1);
        let replacement_runtime = describe(&mut replacement);
        assert!(!replacement.state.embedded_attachment_available);
        assert!(replacement_runtime.get("embedded_attachment").is_none());
        assert_ne!(replacement_runtime["incarnation"], runtime["incarnation"]);
        assert_eq!(replacement_runtime["session"], session.unwrap_or("default"));
        env.session(Some("changed-after-handoff"));
        assert_eq!(describe(&mut replacement), replacement_runtime);
        assert_eq!(describe(&mut source), runtime);
    }
}

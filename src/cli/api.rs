const API_SCHEMA_JSON: &str = include_str!("../../docs/next/api/kitsune-api.schema.json");

use crate::api::schema::{EmptyParams, Method, Request, RuntimeFocusWorkspaceParams};

pub(super) fn run_api_command(args: &[String]) -> std::io::Result<i32> {
    let Some(subcommand) = args.first().map(String::as_str) else {
        print_api_help();
        return Ok(2);
    };

    match subcommand {
        "schema" => api_schema(&args[1..]),
        "snapshot" => api_snapshot(&args[1..]),
        "describe" | "focus-workspace" | "focus-target" => api_runtime(args),
        "help" | "--help" | "-h" => {
            print_api_help();
            Ok(0)
        }
        _ => {
            print_api_help();
            Ok(2)
        }
    }
}

fn api_schema(args: &[String]) -> std::io::Result<i32> {
    match args {
        [] => {
            print!("{}", schema_summary_text()?);
        }
        [flag] if flag == "--json" => {
            print!("{API_SCHEMA_JSON}");
        }
        [flag, path] if flag == "--output" => {
            write_schema_file(std::path::Path::new(path))?;
            println!("wrote API schema to {path}");
        }
        [flag] if flag == "--output" => {
            eprintln!("missing value for --output");
            return Ok(2);
        }
        [flag] if matches!(flag.as_str(), "help" | "--help" | "-h") => {
            print_api_schema_help();
        }
        [other] if other.starts_with('-') => {
            eprintln!("unknown option: {other}");
            return Ok(2);
        }
        _ => {
            print_api_schema_help();
            return Ok(2);
        }
    }
    Ok(0)
}

fn api_snapshot(args: &[String]) -> std::io::Result<i32> {
    if !args.is_empty() {
        eprintln!("{}", crate::product::usage("api snapshot"));
        return Ok(2);
    }

    super::print_response(&super::send_request(&Request {
        id: "cli:api:snapshot".into(),
        method: Method::SessionSnapshot(EmptyParams::default()),
    })?)
}

fn api_runtime(args: &[String]) -> std::io::Result<i32> {
    let request = match parse_runtime_request(args) {
        Ok(request) => request,
        Err(error) => {
            error.print()?;
            return Ok(error.exit_code());
        }
    };
    super::print_response(&super::send_request(&request)?)
}

fn parse_runtime_request(args: &[String]) -> Result<Request, clap::Error> {
    let matches = super::spec::api_command()
        .bin_name(crate::product::command("api"))
        .no_binary_name(true)
        .try_get_matches_from(args)?;
    let (id, method) = match matches.subcommand() {
        Some(("focus-target", matches)) => {
            let target = serde_json::from_str::<crate::api::schema::RuntimeFocusTarget>(
                matches
                    .get_one::<String>("target")
                    .expect("required by command spec"),
            )
            .map_err(|error| {
                clap::Error::raw(clap::error::ErrorKind::ValueValidation, error.to_string())
            })?;
            if !target.valid_tokens() {
                return Err(clap::Error::raw(
                    clap::error::ErrorKind::ValueValidation,
                    "target requires bounded exact IDs and generation",
                ));
            }
            (
                "cli:api:focus-target",
                Method::RuntimeFocus(crate::api::schema::RuntimeFocusParams {
                    expected_incarnation: matches
                        .get_one::<String>("expected-incarnation")
                        .expect("required by command spec")
                        .clone(),
                    target,
                }),
            )
        }
        Some(("describe", _)) => (
            "cli:api:describe",
            Method::RuntimeDescribe(EmptyParams::default()),
        ),
        Some(("focus-workspace", matches)) => (
            "cli:api:focus-workspace",
            Method::RuntimeFocusWorkspace(RuntimeFocusWorkspaceParams {
                expected_incarnation: matches
                    .get_one::<String>("expected-incarnation")
                    .expect("required by command spec")
                    .clone(),
                workspace_id: matches
                    .get_one::<String>("workspace_id")
                    .expect("required by command spec")
                    .clone(),
            }),
        ),
        _ => unreachable!("only runtime API subcommands call this parser"),
    };
    Ok(Request {
        id: id.into(),
        method,
    })
}

fn write_schema_file(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::write(path, API_SCHEMA_JSON)
}

fn schema_summary_text() -> std::io::Result<String> {
    let value: serde_json::Value = serde_json::from_str(API_SCHEMA_JSON)?;
    let protocol = value
        .get("protocol")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| std::io::Error::other("API schema is missing protocol"))?;
    let schema_version = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| std::io::Error::other("API schema is missing schema_version"))?;
    let mut schemas: Vec<&str> = value
        .get("schemas")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| std::io::Error::other("API schema is missing schemas"))?
        .keys()
        .map(String::as_str)
        .collect();
    schemas.sort();

    Ok(format!(
        "{} API schema\nprotocol: {}\nschema_version: {}\nschemas: {}\n\nUse `{}` to print the full schema.\nUse `{}` to write it to a file.\n",
        crate::product::NAME,
        protocol,
        schema_version,
        schemas.join(", "),
        crate::product::command("api schema --json"),
        crate::product::command("api schema --output PATH")
    ))
}

fn print_api_help() {
    eprintln!("{} api commands:", crate::product::cli_name());
    eprintln!("  {}", crate::product::command("api snapshot"));
    eprintln!("  {}", crate::product::command("api describe"));
    eprintln!(
        "  {}",
        crate::product::command("api focus-target --expected-incarnation TOKEN --target JSON")
    );
    eprintln!(
        "  {}",
        crate::product::command("api focus-workspace WORKSPACE_ID --expected-incarnation TOKEN")
    );
    eprintln!(
        "  {}",
        crate::product::command("api schema [--json | --output PATH]")
    );
}

fn print_api_schema_help() {
    eprintln!(
        "{}",
        crate::product::usage("api schema [--json | --output PATH]")
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn focus_target_cli_requires_strict_json_and_generation() {
        let target = serde_json::json!({"kind":"pane", "workspace_id":"w1", "tab_id":"w1:t1",
            "pane_id":"w1:p1", "terminal_id":"terminal", "expected_runtime_generation":"generation"});
        let args = |target: &serde_json::Value| {
            vec![
                "focus-target".into(),
                "--expected-incarnation=owner".into(),
                format!("--target={target}"),
            ]
        };
        let request = super::parse_runtime_request(&args(&target)).unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({"id":"cli:api:focus-target", "method":"runtime.focus",
            "params":{"expected_incarnation":"owner", "target":target}})
        );
        let mut invalid = target.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .remove("expected_runtime_generation");
        assert!(super::parse_runtime_request(&args(&invalid)).is_err());
        invalid = target;
        invalid["extra"] = serde_json::json!("ignored");
        assert!(super::parse_runtime_request(&args(&invalid)).is_err());
    }
    #[test]
    fn runtime_control_arguments_preserve_exact_values() {
        for workspace_id in ["w12", "001", "named workspace", "focused", " w1 "] {
            for args in [
                vec![
                    "focus-workspace",
                    workspace_id,
                    "--expected-incarnation",
                    "opaque",
                ],
                vec![
                    "focus-workspace",
                    "--expected-incarnation=opaque",
                    workspace_id,
                ],
            ] {
                let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
                let request = super::parse_runtime_request(&args).unwrap();
                assert_eq!(
                    serde_json::to_value(request).unwrap(),
                    serde_json::json!({
                        "id": "cli:api:focus-workspace", "method": "runtime.focus_workspace",
                        "params": {"expected_incarnation": "opaque", "workspace_id": workspace_id}
                    })
                );
            }
        }
        let request = super::parse_runtime_request(&["describe".into()]).unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({"id": "cli:api:describe", "method": "runtime.describe", "params": {}})
        );
    }

    #[test]
    fn runtime_control_arguments_reject_missing_fence_and_malformed_combinations() {
        for args in [
            vec!["describe", "--json"],
            vec!["describe", "extra"],
            vec!["describe", "--expected-incarnation", "token"],
            vec!["focus-workspace"],
            vec!["focus-workspace", "w1"],
            vec!["focus-workspace", "w1", "--expected-incarnation"],
            vec!["focus-workspace", "w1", "--expected-incarnation", ""],
            vec!["focus-workspace", "w1", "--expected-incarnation="],
            vec!["focus-workspace", "", "--expected-incarnation", "token"],
            vec!["focus-workspace", "--expected-incarnation", "token"],
            vec![
                "focus-workspace",
                "w1",
                "w2",
                "--expected-incarnation",
                "token",
            ],
            vec!["focus-workspace", "w1", "--unknown", "token"],
            vec![
                "focus-workspace",
                "w1",
                "--expected-incarnation",
                "--unknown",
            ],
            vec![
                "focus-workspace",
                "w1",
                "--expected-incarnation",
                "a",
                "--expected-incarnation",
                "b",
            ],
            vec![
                "focus-workspace",
                "w1",
                "--expected-incarnation",
                "token",
                "--json",
            ],
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let error = super::parse_runtime_request(&args).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}: {error}");
        }
    }

    #[test]
    fn schema_summary_text_stays_human_sized() {
        let text = super::schema_summary_text().unwrap();
        assert!(text.contains(&format!("{} API schema", crate::product::NAME)));
        assert!(text.contains(&format!(
            "Use `{}`",
            crate::product::command("api schema --json")
        )));
        assert!(text.len() < 400);
    }
}

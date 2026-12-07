use std::sync::{atomic::AtomicBool, Arc};

use crate::api::schema::{ErrorBody, ErrorResponse};
use crate::remote::control::{execute, ControlError, ControlOperation, Endpoint};

use super::CommandOutcome;

pub(super) fn maybe_run(args: &[String]) -> std::io::Result<CommandOutcome> {
    // Only scan leading, known root options. A later operand named "remote"
    // (for example pane send-text) must never select this command family.
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "remote" => break,
            "--session" | "--remote" | "--remote-keybindings" => index += 2,
            "--no-session" | "--handoff" | "--default-config" | "--version" | "-V" | "--help"
            | "-h" => index += 1,
            value
                if value.starts_with("--session=")
                    || value.starts_with("--remote=")
                    || value.starts_with("--remote-keybindings=") =>
            {
                index += 1;
            }
            _ => return Ok(CommandOutcome::NotCli),
        }
    }
    if args.get(index).map(String::as_str) != Some("remote") {
        return Ok(CommandOutcome::NotCli);
    }
    if index != 1 {
        eprintln!("error: remote control does not accept leading global options; put --session NAME after the remote operation");
        return Ok(CommandOutcome::Handled(2));
    }

    // Parse a fresh subtree so the root's manually handled help flag cannot
    // suppress Clap's help handling, including help after operation arguments.
    let matches = match super::spec::remote_command()
        .bin_name(format!("{} remote", crate::product::cli_name()))
        .try_get_matches_from(&args[1..])
    {
        Ok(matches) => matches,
        Err(error) => {
            let code = if error.use_stderr() { 2 } else { 0 };
            error.print()?;
            return Ok(CommandOutcome::Handled(code));
        }
    };
    let (name, operation_args) = matches.subcommand().expect("required remote operation");
    let value = |key: &str| {
        operation_args
            .get_one::<String>(key)
            .expect("required argument validated by clap")
            .clone()
    };
    let operation = match name {
        "describe" => ControlOperation::Describe,
        "focus-workspace" => ControlOperation::FocusWorkspace {
            workspace_id: value("workspace_id"),
            expected_incarnation: value("expected-incarnation"),
        },
        _ => unreachable!("remote operations defined by the shared command registry"),
    };
    let endpoint = match Endpoint::new(value("target"), value("session"), value("binary")) {
        Ok(endpoint) => endpoint,
        Err(error) => return report_error(name, error).map(CommandOutcome::Handled),
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let handler_cancelled = Arc::clone(&cancelled);
    if let Err(error) = ctrlc::set_handler(move || {
        handler_cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
    }) {
        return report_error(
            name,
            ControlError {
                code: "remote_cancel_handler_failed",
                message: format!("could not install remote cancellation handler: {error}"),
            },
        )
        .map(CommandOutcome::Handled);
    }
    match execute(&endpoint, &operation, &cancelled) {
        Ok(response) => super::print_response(&response),
        Err(error) => report_error(name, error),
    }
    .map(CommandOutcome::Handled)
}

fn report_error(operation: &str, error: ControlError) -> std::io::Result<i32> {
    let code = if error.code.starts_with("invalid_") {
        2
    } else {
        1
    };
    let response = serde_json::to_value(ErrorResponse {
        id: format!("cli:remote:{operation}"),
        error: ErrorBody {
            code: error.code.to_string(),
            message: error.message,
        },
    })?;
    super::print_response(&response)?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_router_does_not_search_command_operands_or_legacy_option_values() {
        for args in [
            vec!["kitsune", "pane", "send-text", "w1:p1", "remote"],
            vec!["kitsune", "pane", "send-text", "w1:p1", "--", "remote"],
            vec![
                "kitsune",
                "--session",
                "local",
                "pane",
                "send-text",
                "w1:p1",
                "remote",
            ],
            vec!["kitsune", "--remote", "remote"],
            vec!["kitsune", "--remote=remote"],
            vec!["kitsune", "--", "remote"],
        ] {
            let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
            assert!(matches!(maybe_run(&args).unwrap(), CommandOutcome::NotCli));
        }
    }
}

use crate::api::schema::{
    AttachmentConnectParams, AttachmentFocusParams, AttachmentOpenParams, AttachmentOperationRef,
    AttachmentPasteParams, AttachmentReadParams, AttachmentResizeParams, AttachmentTarget,
    AttachmentWriteParams, EmptyParams, Method, Request,
};

pub(super) fn run(args: &[String]) -> std::io::Result<i32> {
    let matches = match super::spec::attachment_command().try_get_matches_from(args) {
        Ok(matches) => matches,
        Err(error) => {
            let code = error.exit_code();
            error.print()?;
            return Ok(code);
        }
    };
    let Some((operation, options)) = matches.subcommand() else {
        return Ok(2);
    };
    // The shared registry validates every argument before local socket resolution.
    let text = |name: &str| {
        options
            .get_one::<String>(name)
            .expect("required argument validated by clap")
            .clone()
    };
    let generation = || {
        *options
            .get_one::<u64>("generation")
            .expect("required generation validated by clap")
    };
    let dimension = |name: &str| {
        *options
            .get_one::<u16>(name)
            .expect("required or default geometry validated by clap")
    };
    let target = || AttachmentTarget {
        attachment_id: text("attachment_id"),
        generation: generation(),
    };
    let method = match operation {
        "connect" => Method::AttachmentConnect(AttachmentConnectParams {
            target: text("target"),
            session: text("remote-session"),
            binary: text("binary"),
            cols: dimension("cols"),
            rows: dimension("rows"),
        }),
        "inventory" => Method::AttachmentInventory(target()),
        "refresh" => Method::AttachmentRefresh(target()),
        "focus" => Method::AttachmentFocus(AttachmentFocusParams {
            target: target(),
            expected_incarnation: text("expected-incarnation"),
            workspace_id: text("workspace-id"),
        }),
        "focus-status" => Method::AttachmentFocusStatus(AttachmentOperationRef {
            target: target(),
            operation_id: text("operation-id"),
        }),
        "paste" => Method::AttachmentPaste(AttachmentPasteParams {
            target: target(),
            text: text("text"),
        }),
        "release-input" => Method::AttachmentReleaseInput(target()),
        "open" => Method::AttachmentOpen(AttachmentOpenParams {
            target: text("target"),
            session: text("remote-session"),
            binary: text("binary"),
            expected_incarnation: text("expected-incarnation"),
            cols: dimension("cols"),
            rows: dimension("rows"),
        }),
        "list" => Method::AttachmentList(EmptyParams::default()),
        "inspect" => Method::AttachmentInspect(target()),
        "read" => Method::AttachmentRead(AttachmentReadParams {
            attachment_id: text("attachment_id"),
            generation: generation(),
            after_cursor: options.get_one::<u64>("after").copied(),
            max_bytes: *options
                .get_one::<u32>("max-bytes")
                .expect("read budget defaults in clap"),
        }),
        "write" => Method::AttachmentWrite(AttachmentWriteParams {
            attachment_id: text("attachment_id"),
            generation: generation(),
            data_base64: text("data-base64"),
        }),
        "resize" => Method::AttachmentResize(AttachmentResizeParams {
            attachment_id: text("attachment_id"),
            generation: generation(),
            cols: dimension("cols"),
            rows: dimension("rows"),
        }),
        "close" => Method::AttachmentClose(target()),
        _ => return Ok(2),
    };
    super::print_response(&super::send_request(&Request {
        id: format!("cli:attachment:{operation}"),
        method,
    })?)
}

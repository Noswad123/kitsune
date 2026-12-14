use super::responses::{encode_error, encode_success};
use crate::api::schema::{Method, ResponseResult};
use crate::app::App;

impl App {
    pub(super) fn handle_attachment_request(&mut self, id: String, method: Method) -> String {
        self.attachments.poll();
        let result = match method {
            Method::AttachmentConnect(params) => self
                .attachments
                .connect(params)
                .map(|attachment| ResponseResult::AttachmentInfo { attachment }),
            Method::AttachmentInventory(target) => self
                .attachments
                .inventory(&target)
                .map(|inventory| ResponseResult::AttachmentInventory { inventory }),
            Method::AttachmentRefresh(target) => self
                .attachments
                .refresh(&target)
                .map(|inventory| ResponseResult::AttachmentInventory { inventory }),
            Method::AttachmentFocus(params) => self
                .attachments
                .focus(params)
                .map(|operation| ResponseResult::AttachmentFocusOperation { operation }),
            Method::AttachmentFocusStatus(operation) => self
                .attachments
                .focus_status(&operation)
                .map(|status| ResponseResult::AttachmentFocusStatus { status }),
            Method::AttachmentPaste(params) => self.attachments.paste(&params.target, &params.text),
            Method::AttachmentFocusTarget(params) => self
                .attachments
                .focus_target(params)
                .map(|operation| ResponseResult::AttachmentFocusOperation { operation }),
            Method::AttachmentFocusTargetStatus(operation) => self
                .attachments
                .focus_target_status(&operation)
                .map(|status| ResponseResult::AttachmentFocusTargetStatus { status }),
            Method::AttachmentReleaseInput(target) => self.attachments.release_input(&target),
            Method::AttachmentOpen(params) => self
                .attachments
                .open(params)
                .map(|attachment| ResponseResult::AttachmentInfo { attachment }),
            Method::AttachmentList(_) => Ok(ResponseResult::AttachmentList {
                attachments: self.attachments.list(),
            }),
            Method::AttachmentInspect(target) => self
                .attachments
                .inspect(&target)
                .map(|attachment| ResponseResult::AttachmentInfo { attachment }),
            Method::AttachmentRead(params) => self.attachments.read(params),
            Method::AttachmentWrite(params) => self.attachments.write(params),
            Method::AttachmentResize(params) => self
                .attachments
                .resize(params)
                .map(|attachment| ResponseResult::AttachmentInfo { attachment }),
            Method::AttachmentClose(target) => self
                .attachments
                .close(&target)
                .map(|attachment| ResponseResult::AttachmentInfo { attachment }),
            _ => return encode_error(id, "invalid_method", "not an attachment operation"),
        };
        match result {
            Ok(result) => encode_success(id, result),
            Err(error) => encode_error(id, &error.code, &error.message),
        }
    }
}

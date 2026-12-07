use super::responses::{encode_error, encode_success};
use crate::api::schema::{Method, ResponseResult};
use crate::app::App;

impl App {
    pub(super) fn handle_attachment_request(&mut self, id: String, method: Method) -> String {
        self.attachments.poll();
        let result = match method {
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

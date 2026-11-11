use super::output::{emit_warnings, print_response, OutputOpts};
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_members(chat: String, json: bool) -> Result<()> {
    let resp = transport::send(Request::Members { chat })?;
    emit_warnings(&resp.data);
    print_response(
        &resp.data,
        &OutputOpts {
            json,
            with_meta: false,
            debug_source: false,
        },
    )
}

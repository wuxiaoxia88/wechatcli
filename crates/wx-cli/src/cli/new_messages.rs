use super::{
    output::{emit_warnings, print_response, OutputOpts},
    transport,
};
use crate::ipc::Request;
use anyhow::Result;
pub fn cmd_new_messages(limit: usize, opts: OutputOpts) -> Result<()> {
    let (with_meta, debug_source) = opts.request_flags();
    let response = transport::send(Request::NewMessages {
        state: None,
        limit,
        with_meta,
        debug_source,
    })?;
    emit_warnings(&response.data);
    print_response(&response.data, &opts)
}

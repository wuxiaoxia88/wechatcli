use super::history::{parse_time, parse_time_end};
use super::output::{emit_warnings, print_response, OutputOpts};
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_sns_notifications(
    limit: usize,
    since: Option<String>,
    until: Option<String>,
    include_read: bool,
    json: bool,
) -> Result<()> {
    let since_ts = since.as_deref().map(parse_time).transpose()?;
    let until_ts = until.as_deref().map(parse_time_end).transpose()?;

    let req = Request::SnsNotifications {
        limit,
        since: since_ts,
        until: until_ts,
        include_read,
    };
    let resp = transport::send(req)?;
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

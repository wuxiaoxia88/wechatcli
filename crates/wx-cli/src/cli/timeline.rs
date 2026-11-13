//! `wx timeline` — 跨会话按时间拉取消息

use super::history::{parse_time, parse_time_end};
use super::output::{emit_warnings, print_response, OutputOpts};
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_timeline(
    limit: usize,
    offset: Option<usize>,
    cursor: Option<String>,
    since: Option<String>,
    until: Option<String>,
    after: Option<String>,
    msg_type: Option<String>,
    opts: OutputOpts,
) -> Result<()> {
    if cursor.is_some() && (offset.is_some() || after.is_some()) {
        return Err(wx_core::query::cursor_conflict().into());
    }
    let since_ts = since.as_deref().map(parse_time).transpose()?;
    let until_ts = until.as_deref().map(parse_time_end).transpose()?;
    let after_ts = after
        .as_deref()
        .map(|s| super::history::parse_time_argument(s, "--after", false))
        .transpose()?;
    let type_val = match msg_type.as_deref() {
        Some(s) => Some(super::history::parse_msg_type_required(s)?),
        None => None,
    };
    let (with_meta, debug_source) = opts.request_flags();

    let resp = transport::send(Request::Timeline {
        limit,
        offset: offset.unwrap_or(0),
        cursor,
        since: since_ts,
        until: until_ts,
        after_ts,
        msg_type: type_val,
        with_meta,
        debug_source,
    })?;
    emit_warnings(&resp.data);
    print_response(&resp.data, &opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_zero_offset_and_after_conflict_before_transport() {
        for (offset, after) in [(Some(0), None), (None, Some("invalid time".into()))] {
            let e = cmd_timeline(
                3,
                offset,
                Some("opaque".into()),
                None,
                None,
                after,
                None,
                OutputOpts {
                    json: true,
                    with_meta: false,
                    debug_source: false,
                },
            )
            .unwrap_err();
            let e = wx_core::Error::from_anyhow(&e);
            assert_eq!(e.code, "invalid_argument");
            assert!(e.hint.unwrap().contains("--offset"));
        }
    }
}

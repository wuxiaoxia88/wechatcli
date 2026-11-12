//! Journal-backed watch; acknowledgement follows successful output.
use super::{
    output::{emit_warnings, print_response, response_rows, OutputOpts},
    transport,
};
use crate::ipc::Request;
use anyhow::Result;
pub fn cmd_watch(interval_ms: u64, limit: usize, opts: OutputOpts) -> Result<()> {
    loop {
        let response = transport::send(Request::SyncPull {
            transcribe: false,
            consumer: Some("__watch__".into()),
            after: None,
            limit,
        })?;
        emit_warnings(&response.data);
        if !response_rows(&response.data)?.is_empty() {
            print_event(&response.data, &opts)?;
        }
        let cursor = response.data["next_cursor"]
            .as_str()
            .ok_or_else(|| wx_core::Error::new("internal", "后台响应缺少游标"))?;
        transport::send(Request::SyncAck {
            consumer: "__watch__".into(),
            cursor: cursor.into(),
        })?;
        std::thread::sleep(std::time::Duration::from_millis(interval_ms.max(200)));
    }
}
pub(super) fn print_event(value: &serde_json::Value, opts: &OutputOpts) -> Result<()> {
    print_response(value, opts)
}

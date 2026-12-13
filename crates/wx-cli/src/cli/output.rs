use chrono::{Local, TimeZone};

/// 输出格式
pub enum Fmt {
    Text,
    Json,
}

#[derive(Clone, Copy, Debug)]
pub struct OutputOpts {
    pub json: bool,
    pub with_meta: bool,
    pub debug_source: bool,
}

impl OutputOpts {
    pub fn request_flags(self) -> (bool, bool) {
        (self.with_meta || self.debug_source, self.debug_source)
    }
}

/// 默认列表文本，--json 时输出协议 JSON
pub fn resolve(json: bool) -> Fmt {
    if json {
        Fmt::Json
    } else {
        Fmt::Text
    }
}

pub fn print_value(value: &serde_json::Value, fmt: &Fmt) -> anyhow::Result<()> {
    #[cfg(test)]
    if TEST_OUTPUT.with(|v| {
        let mut slot = v.borrow_mut();
        if let Some(rows) = slot.as_mut() {
            assert!(matches!(fmt, Fmt::Json));
            rows.push(serde_json::from_str(&serde_json::to_string_pretty(value).unwrap()).unwrap());
            true
        } else {
            false
        }
    }) {
        return Ok(());
    }
    write_value(value, fmt, &mut std::io::stdout().lock())
}
fn write_value(
    value: &serde_json::Value,
    fmt: &Fmt,
    out: &mut impl std::io::Write,
) -> anyhow::Result<()> {
    match fmt {
        Fmt::Json => writeln!(out, "{}", serde_json::to_string_pretty(value)?)?,
        Fmt::Text => print_text(value, out)?,
    }
    Ok(())
}

fn print_text(value: &serde_json::Value, out: &mut impl std::io::Write) -> anyhow::Result<()> {
    if let Some(rows) = value
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| value.as_array())
    {
        for row in rows {
            if row.get("event").is_some() {
                writeln!(
                    out,
                    "{}  {}  {}",
                    row["seq"],
                    row["event"].as_str().unwrap_or(""),
                    row["key"].as_str().unwrap_or("")
                )?;
                if let Some(m) = row.get("message").filter(|m| m.is_object()) {
                    writeln!(out, "{}", m["text"].as_str().unwrap_or(""))?;
                }
            } else if row.get("key").is_some() || row.get("message").is_some() {
                let m = row.get("message").unwrap_or(row);
                writeln!(
                    out,
                    "{}  {}  {}",
                    required_string(m, "/time")?,
                    required_string(m, "/sender/display_name")?,
                    m["text"].as_str().unwrap_or("")
                )?;
            } else {
                let fields: Vec<_> = row
                    .as_object()
                    .into_iter()
                    .flat_map(|o| o.iter())
                    .filter_map(|(k, v)| {
                        if let Some(s) = v.as_str() {
                            Some(format!("{k}: {s}"))
                        } else if v.is_number() || v.is_boolean() {
                            Some(format!("{k}: {v}"))
                        } else if k == "chat" {
                            v["display_name"].as_str().map(|s| format!("会话: {s}"))
                        } else {
                            None
                        }
                    })
                    .collect();
                writeln!(out, "{}", fields.join("  "))?;
            }
        }
        writeln!(out, "共 {} 条", rows.len())?;
    } else {
        writeln!(out, "{value}")?;
    }
    Ok(())
}

pub(super) fn deliver_new(
    data: &serde_json::Value,
    json: bool,
    mut out: impl std::io::Write,
    ack: impl FnOnce(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    response_rows(data)?;
    let cursor = data["next_cursor"]
        .as_str()
        .ok_or_else(|| wx_core::Error::new("internal", "后台响应缺少游标"))?;
    write_value(data, &resolve(json), &mut out)?;
    out.flush()?;
    ack(cursor)
}

#[test]
fn failed_flush_leaves_batch_pending() {
    struct Broken;
    impl std::io::Write for Broken {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    let data =
        serde_json::json!({"data":[],"next_cursor":"c","meta":{"complete":true,"warnings":[]}});
    let mut acked = false;
    for json in [false, true] {
        assert!(deliver_new(&data, json, Broken, |_| {
            acked = true;
            Ok(())
        })
        .is_err());
        assert!(!acked);
    }
    deliver_new(&data, true, Vec::new(), |c| {
        acked = c == "c";
        Ok(())
    })
    .unwrap();
    assert!(acked);
}

pub fn print_response(data: &serde_json::Value, opts: &OutputOpts) -> anyhow::Result<()> {
    response_rows(data)?;
    print_value(data, &resolve(opts.json))
}

pub fn emit_warnings(data: &serde_json::Value) {
    for line in warning_lines(data) {
        eprintln!("[wx] 警告：{}", line);
    }
}

pub fn warning_lines(data: &serde_json::Value) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(warnings) = data.pointer("/meta/warnings").and_then(|v| v.as_array()) {
        for warning in warnings {
            if let Some(message) = warning["message"].as_str() {
                lines.push(message.into());
            }
        }
    }
    let meta = match data.get("meta") {
        Some(v) if v.is_object() => v,
        _ => return lines,
    };

    let unknown_shards: Vec<String> = meta
        .get("unknown_shards")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    if !unknown_shards.is_empty() {
        lines.push(format!(
            "磁盘上发现 daemon 不认识的分片 {}，结果可能不完整；请在本机 Terminal 运行 {}",
            unknown_shards.join(", "),
            crate::config::RECOMMENDED_KEY_EXTRACT_HINT
        ));
    }

    let status = meta.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if status == "possibly_stale" || status == "possibly_stale_unknown_shards" {
        let session_ts = meta.get("session_last_timestamp").and_then(|v| v.as_i64());
        let chat_ts = meta.get("chat_latest_timestamp").and_then(|v| v.as_i64());
        if let (Some(session_ts), Some(chat_ts)) = (session_ts, chat_ts) {
            let subject = data
                .get("chat")
                .and_then(|v| v.as_str())
                .or_else(|| data.get("username").and_then(|v| v.as_str()))
                .unwrap_or("当前查询");
            lines.push(format!(
                "session.db 显示 '{}' 最新到 {}，但本次扫描只到 {}，结果可能过期或不完整。",
                subject,
                fmt_meta_ts(session_ts),
                fmt_meta_ts(chat_ts),
            ));
        }
    }

    lines
}

pub fn warning_block_text(data: &serde_json::Value) -> Option<String> {
    let lines = warning_lines(data);
    if lines.is_empty() {
        return None;
    }
    Some(
        lines
            .into_iter()
            .map(|line| format!("[wx] 警告：{}", line))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub fn warning_block_markdown(data: &serde_json::Value) -> Option<String> {
    let lines = warning_lines(data);
    if lines.is_empty() {
        return None;
    }
    let mut out = String::from("> [!WARNING]\n");
    for line in lines {
        out.push_str("> ");
        out.push_str(&line);
        out.push('\n');
    }
    Some(out)
}

fn fmt_meta_ts(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| ts.to_string())
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_OUTPUT: std::cell::RefCell<Option<Vec<serde_json::Value>>> = const { std::cell::RefCell::new(None) };
}

/// Fail closed on protocol drift instead of manufacturing empty results.
pub fn required_field<'a>(
    value: &'a serde_json::Value,
    pointer: &str,
) -> anyhow::Result<&'a serde_json::Value> {
    value.pointer(pointer).ok_or_else(|| {
        wx_core::Error::new("internal", &format!("后台响应缺少字段 {pointer}")).into()
    })
}

pub fn response_rows(value: &serde_json::Value) -> anyhow::Result<&Vec<serde_json::Value>> {
    let rows = required_field(value, "/data")?
        .as_array()
        .ok_or_else(|| wx_core::Error::new("internal", "后台响应字段 /data 必须是数组"))?;
    if !required_field(value, "/meta")?.is_object() {
        return Err(wx_core::Error::new("internal", "后台响应字段 /meta 必须是对象").into());
    }
    Ok(rows)
}

pub fn required_string<'a>(value: &'a serde_json::Value, pointer: &str) -> anyhow::Result<&'a str> {
    required_field(value, pointer)?.as_str().ok_or_else(|| {
        wx_core::Error::new("internal", &format!("后台响应字段 {pointer} 必须是字符串")).into()
    })
}

use crate::query::*;
pub(crate) fn get_content_bytes(row: &rusqlite::Row<'_>, idx: usize) -> Vec<u8> {
    match row.get_ref(idx) {
        Ok(rusqlite::types::ValueRef::Text(bytes) | rusqlite::types::ValueRef::Blob(bytes)) => {
            bytes.to_vec()
        }
        Ok(rusqlite::types::ValueRef::Null) => vec![],
        _ => {
            crate::query::observe::warn();
            vec![]
        }
    }
}

pub(crate) fn decompress_message(data: &[u8], ct: i64) -> String {
    match crate::parse::typed::decode_message(data, ct) {
        Ok(s) => s,
        Err(_) => {
            crate::query::observe::warn();
            String::from_utf8_lossy(data).into_owned()
        }
    }
}

pub(crate) fn decompress_or_str(data: &[u8]) -> String {
    match crate::parse::typed::decode_message(data, 0) {
        Ok(s) => s,
        Err(_) => {
            crate::query::observe::warn();
            String::from_utf8_lossy(data).into_owned()
        }
    }
}

pub(crate) fn strip_group_prefix(s: &str) -> String {
    if s.contains(":\n") {
        s.split_once(":\n").map(|x| x.1).unwrap_or(s).to_string()
    } else {
        s.to_string()
    }
}

pub fn type_code(t: i64) -> i64 {
    (t as u64 & 0xFFFFFFFF) as i64
}

#[cfg(test)]
pub fn type_id(t: i64) -> String {
    match type_code(t) {
        1 => "text".into(),
        3 => "image".into(),
        34 => "voice".into(),
        42 => "card".into(),
        43 => "video".into(),
        47 => "sticker".into(),
        48 => "location".into(),
        49 => "appmsg".into(), // 链接/文件/引用/合并… 见 appmsg_type
        50 => "call".into(),
        10000 => "system".into(),
        10002 => "revoke".into(),
        n => format!("type_{}", n),
    }
}

pub fn fmt_type(t: i64) -> String {
    let base = type_code(t);
    match base {
        1 => "文本".into(),
        3 => "图片".into(),
        34 => "语音".into(),
        42 => "名片".into(),
        43 => "视频".into(),
        47 => "表情".into(),
        48 => "位置".into(),
        49 => "链接/文件".into(),
        50 => "通话".into(),
        10000 => "系统".into(),
        10002 => "撤回".into(),
        _ => format!("type={}", base),
    }
}

#[cfg(test)]
pub fn attach_type_fields(msg: &mut Value, local_type: i64, content: &str) {
    let code = type_code(local_type);
    if let Some(obj) = msg.as_object_mut() {
        obj.insert("type_code".into(), json!(code));
        obj.insert("type_id".into(), json!(type_id(local_type)));
        if code == 49 {
            if let Some(at) = appmsg_type_code(content) {
                obj.insert("appmsg_type".into(), json!(at));
            }
        }
    }
}

pub(crate) fn fmt_content(local_id: i64, local_type: i64, content: &str, is_group: bool) -> String {
    let base = (local_type as u64 & 0xFFFFFFFF) as i64;
    match base {
        3 => return format!("[图片] local_id={}", local_id),
        34 => return "[语音]".into(),
        43 => return "[视频]".into(),
        47 => return "[表情]".into(),
        50 => return "[通话]".into(),
        10000 => return parse_sysmsg(content).unwrap_or_else(|| "[系统消息]".into()),
        10002 => return parse_revoke(content).unwrap_or_else(|| "[撤回了一条消息]".into()),
        _ => {}
    }

    let text = if is_group && content.contains(":\n") {
        content.split_once(":\n").map(|x| x.1).unwrap_or(content)
    } else {
        content
    };

    if base == 49 && text.contains("<appmsg") {
        if let Some(parsed) = parse_appmsg(text) {
            return parsed;
        }
    }
    text.to_string()
}

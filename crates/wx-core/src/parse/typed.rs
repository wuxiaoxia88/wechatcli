use crate::model::{MessageContent as C, MessageKind as K, Meta};
use roxmltree::Document;

pub fn message_content(local_type: i64, raw: &str, meta: &mut Meta) -> (K, Option<i64>, C) {
    let base = super::type_code(local_type);
    if base == 1 {
        return (K::Text, None, C::Text { text: raw.into() });
    }
    if base == 10000 || base == 10002 {
        if raw.trim_start().starts_with('<') && Document::parse(raw).is_err() {
            meta.warn(
                "xml_parse_failed",
                None,
                "系统消息 XML 无法解析，已保留原文",
            );
        }
        let revoked = base == 10002
            || raw.contains("revokemsg")
            || raw.contains("撤回了一条消息")
            || raw.contains("recalled a message");
        return if revoked {
            (K::Revoked, None, C::Revoked { raw: raw.into() })
        } else {
            (K::System, None, C::System { raw: raw.into() })
        };
    }
    let doc = match Document::parse(raw) {
        Ok(d) => d,
        Err(_) => {
            meta.warn("xml_parse_failed", None, "消息 XML 无法解析，已保留原文");
            return (K::Unknown, None, C::Unknown { raw: raw.into() });
        }
    };
    let node = |tag: &str| doc.descendants().find(|n| n.has_tag_name(tag));
    let text = |tag: &str| node(tag).and_then(|n| n.text()).map(str::to_owned);
    let attr = |tag: &str, key: &str| node(tag).and_then(|n| n.attribute(key)).map(str::to_owned);
    let xml = raw.to_owned();
    let sub = if base == 49 {
        text("type").and_then(|v| number(&v, meta)).or_else(|| {
            let n = local_type >> 32;
            (n != 0).then_some(n)
        })
    } else {
        None
    };
    let (k, c) = match (base, sub) {
        (3, _) => (
            K::Image,
            C::Image {
                md5: attr("img", "md5"),
                ocr_text: None,
                ocr_cached: None,
                raw: xml,
            },
        ),
        (34, _) => (
            K::Voice,
            C::Voice {
                transcript: None,
                cached: None,
                duration_ms: attr("voicemsg", "voicelength").and_then(|s| number(&s, meta)),
                raw: xml,
            },
        ),
        (43, _) => (
            K::Video,
            C::Video {
                md5: attr("videomsg", "md5").or_else(|| attr("videomsg", "rawmd5")),
                raw: xml,
            },
        ),
        (42, _) => (
            K::Card,
            C::Card {
                username: attr("msg", "username"),
                nickname: attr("msg", "nickname"),
                raw: xml,
            },
        ),
        (48, _) => (
            K::Location,
            C::Location {
                latitude: attr("location", "x").and_then(|s| number(&s, meta)),
                longitude: attr("location", "y").and_then(|s| number(&s, meta)),
                label: attr("location", "label"),
                city: attr("location", "cityname"),
                raw: xml,
            },
        ),
        (47, _) => (
            K::Emoji,
            C::Emoji {
                url: attr("emoji", "cdnurl"),
                raw: xml,
            },
        ),
        (50, _) => (K::Call, C::Call { raw: xml }),
        (49, Some(8)) => (
            K::Emoji,
            C::Emoji {
                url: attr("emoji", "cdnurl"),
                raw: xml,
            },
        ),
        (49, Some(6)) => (
            K::File,
            C::File {
                title: text("title"),
                md5: text("md5"),
                size: text("totallen").and_then(|s| number(&s, meta)),
                raw: xml,
            },
        ),
        (49, Some(57)) => (
            K::Quote,
            C::Quote {
                title: text("title"),
                server_id: text("svrid").and_then(|s| number(&s, meta)),
                sender: text("chatusr"),
                content: text("content"),
                raw: xml,
            },
        ),
        (49, Some(19 | 24 | 87)) => (
            K::Forward,
            C::Forward {
                title: text("title"),
                description: text("des"),
                items: forward_items(text("recorditem").as_deref(), meta, 0),
                record: text("recorditem"),
                raw: xml,
            },
        ),
        (49, Some(33 | 36)) => (
            K::Miniapp,
            C::Miniapp {
                title: text("title"),
                app_id: text("appid"),
                username: text("username"),
                path: text("pagepath"),
                url: text("url"),
                raw: xml,
            },
        ),
        (49, Some(2000)) => (
            K::Transfer,
            C::Transfer {
                amount: text("feedesc"),
                memo: text("pay_memo"),
                pay_sub_type: text("paysubtype").and_then(|s| number(&s, meta)),
                raw: xml,
            },
        ),
        (49, Some(2001 | 2003)) => (
            K::Redpacket,
            C::Redpacket {
                title: text("title"),
                raw: xml,
            },
        ),
        (49, Some(1 | 4 | 5 | 51 | 62 | 63 | 92)) => (
            K::Link,
            C::Link {
                title: text("title"),
                description: text("des").or_else(|| text("desc")),
                url: text("url"),
                raw: xml,
            },
        ),
        _ => (K::Unknown, C::Unknown { raw: xml }),
    };
    (k, sub, c)
}

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

thread_local! {
    static ZSTD_DECOMPRESSOR: std::cell::RefCell<Option<zstd::bulk::Decompressor<'static>>> =
        const { std::cell::RefCell::new(None) };
}

/// Fast zero-allocation (after buffer warmup) message decoder using a thread-local
/// `zstd::bulk::Decompressor`. Falls back to streaming decode only when the zstd
/// frame omits its content size header or needs incremental growth.
pub fn decode_message_into<'a>(
    data: &'a [u8],
    ct: i64,
    buf: &'a mut Vec<u8>,
) -> Result<&'a str, crate::Error> {
    if ct == 4 || data.starts_with(&ZSTD_MAGIC) {
        let fail = || crate::Error::new("zstd_decode_failed", "消息解压失败或超过大小限制");
        buf.clear();
        let bulk_ok = ZSTD_DECOMPRESSOR.with(|cell| {
            let mut slot = cell.borrow_mut();
            let dec = slot.get_or_insert_with(|| {
                zstd::bulk::Decompressor::new().expect("zstd decompressor init")
            });
            // Most WeChat zstd messages are < 64 KiB; grow once if needed.
            let target = (data.len().saturating_mul(8)).clamp(4096, 262_144);
            if buf.capacity() < target {
                buf.reserve(target - buf.len());
            }
            dec.decompress_to_buffer(data, buf).is_ok()
        });
        if !bulk_ok {
            use std::io::Read;
            buf.clear();
            let decoder = zstd::stream::read::Decoder::new(data).map_err(|_| fail())?;
            decoder
                .take((MAX_MESSAGE_BYTES + 1) as u64)
                .read_to_end(buf)
                .map_err(|_| fail())?;
            if buf.len() > MAX_MESSAGE_BYTES {
                return Err(fail());
            }
        }
        std::str::from_utf8(buf)
            .map_err(|_| crate::Error::new("content_decode_failed", "消息编码无效"))
    } else {
        std::str::from_utf8(data)
            .map_err(|_| crate::Error::new("content_decode_failed", "消息编码无效"))
    }
}

pub fn decode_message(data: &[u8], ct: i64) -> Result<String, crate::Error> {
    let mut buf = Vec::new();
    decode_message_into(data, ct, &mut buf).map(str::to_owned)
}

fn number<T: std::str::FromStr>(value: &str, meta: &mut Meta) -> Option<T> {
    match value.parse() {
        Ok(n) => Some(n),
        Err(_) => {
            meta.warn("xml_field_invalid", None, "XML 数值字段无效，原文已保留");
            None
        }
    }
}
fn forward_items(
    raw: Option<&str>,
    meta: &mut Meta,
    depth: usize,
) -> Vec<crate::model::ForwardItem> {
    let Some(raw) = raw else {
        return vec![];
    };
    if depth >= 8 {
        meta.warn(
            "forward_depth_exceeded",
            None,
            "合并转发嵌套过深，原文已保留",
        );
        return vec![];
    }
    let doc = match Document::parse(raw) {
        Ok(d) => d,
        Err(_) => {
            meta.warn("xml_parse_failed", None, "合并转发内容无法解析，原文已保留");
            return vec![];
        }
    };
    doc.descendants()
        .filter(|n| {
            n.has_tag_name("dataitem") && !n.ancestors().skip(1).any(|a| a.has_tag_name("dataitem"))
        })
        .map(|item| {
            let text = |tag: &str| {
                item.descendants()
                    .find(|n| n.has_tag_name(tag))
                    .and_then(|n| n.text())
                    .map(str::to_owned)
            };
            let datatype = item.attribute("datatype").and_then(|v| number(v, meta));
            let create_time = text("sourcetime").and_then(|s| number(&s, meta));
            let nested = text("recorditem");
            let children = forward_items(nested.as_deref(), meta, depth + 1);
            crate::model::ForwardItem {
                datatype,
                title: text("datatitle"),
                description: text("datadesc"),
                source_username: text("realchatname").or_else(|| text("fromusr")),
                source_name: text("sourcename"),
                create_time,
                url: text("dataurl"),
                md5: text("datamd5"),
                children,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn message_type_table_and_raw_preservation() {
        for (base, sub, kind) in [
            (3, 0, K::Image),
            (34, 0, K::Voice),
            (42, 0, K::Card),
            (43, 0, K::Video),
            (47, 0, K::Emoji),
            (48, 0, K::Location),
            (50, 0, K::Call),
            (49, 1, K::Link),
            (49, 4, K::Link),
            (49, 5, K::Link),
            (49, 6, K::File),
            (49, 8, K::Emoji),
            (49, 19, K::Forward),
            (49, 24, K::Forward),
            (49, 87, K::Forward),
            (49, 33, K::Miniapp),
            (49, 36, K::Miniapp),
            (49, 57, K::Quote),
            (49, 2000, K::Transfer),
            (49, 2001, K::Redpacket),
            (49, 2003, K::Redpacket),
            (99, 0, K::Unknown),
        ] {
            let raw =
                format!("<msg><appmsg><type>{sub}</type><title>synthetic</title></appmsg></msg>");
            let mut meta = Meta::default();
            let (actual, _, content) = message_content(base, &raw, &mut meta);
            assert_eq!(actual, kind);
            assert!(meta.complete);
            assert_eq!(serde_json::to_value(content).unwrap()["raw"], raw);
        }
        let mut meta = Meta::default();
        let (kind, _, _) = message_content(10000, "合成提示：撤回了一条消息", &mut meta);
        assert_eq!(kind, K::Revoked);
    }
    #[test]
    fn quote_has_server_id_forward_has_structured_items_and_invalid_numbers_warn() {
        let mut meta = Meta::default();
        let (_,_,content)=message_content(49,"<msg><appmsg><type>57</type><title>synthetic</title><refermsg><svrid>9001</svrid><chatusr>synthetic</chatusr><content>synthetic quoted</content></refermsg></appmsg></msg>",&mut meta);
        assert!(matches!(
            content,
            C::Quote {
                server_id: Some(9001),
                ..
            }
        ));
        let (_, _, content) = message_content(
            49,
            r#"<msg><appmsg><type>19</type><recorditem><![CDATA[<recordinfo><datalist><dataitem datatype="1"><datadesc>synthetic</datadesc></dataitem></datalist></recordinfo>]]></recorditem></appmsg></msg>"#,
            &mut meta,
        );
        assert!(
            matches!(content,C::Forward{items,..} if items.len()==1 && items[0].datatype==Some(1))
        );
        message_content(48, r#"<msg><location x="bad"/></msg>"#, &mut meta);
        assert!(!meta.complete);
    }
}

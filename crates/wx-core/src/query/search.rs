use super::*;
pub async fn q_search(
    db: &DbCache,
    names: &Names,
    keyword: &str,
    chats: Option<Vec<String>>,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
    with_meta: bool,
    debug_source: bool,
) -> Result<Value> {
    let _ = (with_meta, debug_source);
    let response = page::messages_page(
        db,
        names,
        chats,
        Some(keyword),
        page::PageOptions {
            global_scope: false,
            limit,
            offset: 0,
            since,
            until,
            msg_type,
            cursor: None,
        },
    )
    .await?;
    Ok(serde_json::to_value(crate::model::ListResponse {
        data: response
            .data
            .into_iter()
            .map(|message| crate::model::SearchHit { message })
            .collect::<Vec<_>>(),
        meta: response.meta,
        next_cursor: response.next_cursor,
    })?)
}
/// Precompiled case-insensitive keyword matcher avoiding per-row heap allocations
/// for both ASCII keywords and caseless scripts (e.g. CJK / digits).
#[derive(Clone)]
pub(crate) enum SearchMatcher {
    Exact(String),
    AsciiIgnoreCase(Vec<u8>),
    Unicode { raw: String, lower: String },
}

impl SearchMatcher {
    pub(crate) fn new(keyword: &str) -> Self {
        let lower = keyword.to_lowercase();
        let upper = keyword.to_uppercase();
        if lower == keyword && upper == keyword {
            // Pure CJK, digits, or punctuation: exact substring match is already case-insensitive.
            Self::Exact(keyword.to_owned())
        } else if keyword.is_ascii() {
            Self::AsciiIgnoreCase(lower.into_bytes())
        } else {
            Self::Unicode {
                raw: keyword.to_owned(),
                lower,
            }
        }
    }

    #[inline]
    pub(crate) fn matches(&self, haystack: &str) -> bool {
        match self {
            Self::Exact(kw) => haystack.contains(kw.as_str()),
            Self::AsciiIgnoreCase(needle) => {
                let hay = haystack.as_bytes();
                let n = needle.len();
                if n == 0 {
                    return true;
                }
                if hay.len() < n {
                    return false;
                }
                let first_lo = needle[0];
                let first_hi = first_lo.to_ascii_uppercase();
                for i in 0..=(hay.len() - n) {
                    let b = hay[i];
                    if (b == first_lo || b == first_hi)
                        && hay[i..i + n].eq_ignore_ascii_case(needle)
                    {
                        return true;
                    }
                }
                false
            }
            Self::Unicode { raw, lower } => {
                haystack.contains(raw.as_str()) || haystack.to_lowercase().contains(lower.as_str())
            }
        }
    }

    /// Sound SQLite WHERE prefilter for uncompressed TEXT plain-text rows (`base == 1`).
    /// Never drops a matching row: compressed rows, non-text blobs, and non-type-1 rows
    /// always bypass the SQL check and are evaluated in Rust.
    pub(crate) fn sql_prefilter(&self) -> Option<(&'static str, String)> {
        match self {
            Self::Exact(kw) if !kw.is_empty() => Some((
                "((local_type & 4294967295)!=1 OR COALESCE(WCDB_CT_message_content,0)=4 OR typeof(message_content)!='text' OR instr(message_content,?)>0)",
                kw.clone(),
            )),
            Self::AsciiIgnoreCase(needle) if !needle.is_empty() => {
                let raw = std::str::from_utf8(needle).ok()?;
                let mut pattern = String::with_capacity(raw.len() + 4);
                pattern.push('%');
                for ch in raw.chars() {
                    if matches!(ch, '\\' | '%' | '_') {
                        pattern.push('\\');
                    }
                    pattern.push(ch);
                }
                pattern.push('%');
                Some((
                    "((local_type & 4294967295)!=1 OR COALESCE(WCDB_CT_message_content,0)=4 OR typeof(message_content)!='text' OR message_content LIKE ? ESCAPE '\\')",
                    pattern,
                ))
            }
            _ => None,
        }
    }
}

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
pub(crate) fn contains_search_text(haystack: &str, keyword: &str, keyword_lower: &str) -> bool {
    haystack.contains(keyword)
        || (!keyword_lower.is_empty() && haystack.to_lowercase().contains(keyword_lower))
}

use super::*;
pub async fn q_history(
    db: &DbCache,
    names: &Names,
    chat: &str,
    limit: usize,
    offset: usize,
    since: Option<i64>,
    until: Option<i64>,
    // 游标：create_time 严格小于该值（向更旧翻页）
    after_ts: Option<i64>,
    // 游标：create_time 严格大于该值（向更新翻页）
    before_ts: Option<i64>,
    msg_type: Option<i64>,
    with_meta: bool,
    debug_source: bool,
) -> Result<Value> {
    let _ = (with_meta, debug_source);
    let since = match (since, before_ts) {
        (Some(s), Some(b)) => Some(s.max(b.saturating_add(1))),
        (s, None) => s,
        (None, Some(b)) => Some(b.saturating_add(1)),
    };
    let until = match (until, after_ts) {
        (Some(u), Some(a)) => Some(u.min(a.saturating_sub(1))),
        (u, None) => u,
        (None, Some(a)) => Some(a.saturating_sub(1)),
    };
    Ok(serde_json::to_value(
        page::messages_page(
            db,
            names,
            Some(vec![chat.into()]),
            None,
            page::PageOptions {
                global_scope: false,
                limit,
                offset,
                since,
                until,
                msg_type,
                cursor: None,
            },
        )
        .await?,
    )?)
}

#[cfg(test)]
pub(crate) fn history_can_early_stop(
    needed: usize,
    collected_count: usize,
    collected_top_min_ts: Option<i64>,
    next_shard_max_ts: Option<i64>,
) -> bool {
    if collected_count < needed {
        return false;
    }
    let Some(min_ts) = collected_top_min_ts else {
        return false;
    };
    match next_shard_max_ts {
        None => true,
        Some(next_max) => next_max < min_ts,
    }
}

use super::*;
pub async fn q_timeline(
    db: &DbCache,
    names: &Names,
    limit: usize,
    offset: usize,
    since: Option<i64>,
    until: Option<i64>,
    after_ts: Option<i64>,
    msg_type: Option<i64>,
    with_meta: bool,
    debug_source: bool,
) -> Result<Value> {
    let _ = (with_meta, debug_source);
    let needed = offset.saturating_add(limit);
    let cap = needed.saturating_mul(2).clamp(8, 48);
    let sessions = q_sessions(db, names, cap, false, false).await?;
    let chats = sessions["data"]
        .as_array()
        .context("invalid sessions response")?
        .iter()
        .filter(|s| s["is_placeholder"] != true)
        .filter_map(|s| s["chat"]["username"].as_str().map(str::to_owned))
        .collect();
    let until = match (until, after_ts) {
        (Some(u), Some(a)) => Some(u.min(a.saturating_sub(1))),
        (u, None) => u,
        (None, Some(a)) => Some(a.saturating_sub(1)),
    };
    let mut out = page::messages_page(
        db,
        names,
        Some(chats),
        None,
        page::PageOptions {
            global_scope: true,
            limit,
            offset,
            since,
            until,
            msg_type,
            cursor: None,
        },
    )
    .await?;
    if sessions["meta"]["complete"] == false {
        out.meta
            .warn("sessions_incomplete", None, "候选会话读取不完整");
    }
    Ok(serde_json::to_value(out)?)
}
#[cfg(test)]
pub(crate) fn timeline_session_cap(needed: usize) -> usize {
    needed.saturating_mul(2).clamp(8, 48)
}

#[cfg(test)]
pub(crate) fn timeline_per_chat(needed: usize) -> usize {
    (needed / 2).clamp(10, 80)
}

#[cfg(test)]
pub(crate) fn timeline_can_early_stop(
    needed: usize,
    collected_count: usize,
    top_needed_min_ts: Option<i64>,
    remaining_sessions_max_last_ts: i64,
) -> bool {
    if collected_count < needed {
        return false;
    }
    let Some(min_ts) = top_needed_min_ts else {
        return false;
    };
    // 更冷会话不可能再贡献进 top-needed（按 create_time 排序）
    remaining_sessions_max_last_ts < min_ts
}

#[cfg(test)]
pub(crate) fn timeline_top_needed_min_ts(timestamps: &[i64], needed: usize) -> Option<i64> {
    if needed == 0 || timestamps.is_empty() {
        return None;
    }
    let mut ts: Vec<i64> = timestamps.to_vec();
    ts.sort_by_key(|t| std::cmp::Reverse(*t));
    if ts.len() < needed {
        return None;
    }
    ts.into_iter().take(needed).min()
}

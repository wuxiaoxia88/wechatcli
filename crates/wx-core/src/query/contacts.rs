use super::*;
pub async fn q_contacts(names: &Names, query: Option<&str>, limit: usize) -> Result<Value> {
    let mut data: Vec<_> = names
        .map
        .iter()
        .filter(|(u, _)| chat_type_of(u, names) == "private")
        .filter(|(u, d)| {
            query.is_none_or(|q| {
                u.to_lowercase().contains(&q.to_lowercase())
                    || d.to_lowercase().contains(&q.to_lowercase())
            })
        })
        .map(|(u, d)| crate::model::Contact {
            username: u.clone(),
            display_name: d.clone(),
            kind: crate::model::ChatKind::Private,
        })
        .collect();
    data.sort_by(|a, b| {
        a.display_name
            .cmp(&b.display_name)
            .then(a.username.cmp(&b.username))
    });
    data.truncate(limit);
    Ok(serde_json::to_value(crate::model::ListResponse {
        data,
        meta: crate::model::Meta::default(),
        next_cursor: None,
    })?)
}

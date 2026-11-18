use super::*;
use crate::model::{ChatMember, ListResponse, Meta as ResponseMeta};

pub async fn q_members(db: &DbCache, names: &Names, chat: &str) -> Result<Value> {
    let (result,warnings)=observe::capture(async {
        let username=resolve_username(db,chat,names).await?.ok_or_else(||crate::Error::new("chat_not_found","找不到会话"))?;
        if !username.contains("@chatroom"){return Err(crate::Error::new("invalid_argument","该会话不是群聊").into());}
        let handle=db.get("contact/contact.db").await?.context("联系人库不可用")?;
        let conn=handle.open()?;
        let columns={let mut stmt=conn.prepare("PRAGMA table_info(chat_room)")?;let rows=stmt.query_map([],|r|r.get::<_,String>(1))?;rows.collect::<rusqlite::Result<Vec<_>>>()?};
        let column=["username","chat_room_name","name"].into_iter().find(|c|columns.iter().any(|s|s==c));
        let has_members:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='chatroom_member')",[],|r|r.get(0))?;
        let mut members=Vec::new();
        if let Some(column)=column.filter(|_|has_members){
            let owner_column=if columns.iter().any(|s|s=="owner"){"owner"}else{observe::partial("contact/contact.db");"''"};
            let room=conn.query_row(&format!("SELECT id,{owner_column} FROM chat_room WHERE [{column}]=?"),[&username],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<String>>(1)?.unwrap_or_default()))).warn_ok_at("contact/contact.db");
            if let Some((room,owner))=room{
                let mut stmt=conn.prepare("SELECT c.username,c.nick_name,c.remark FROM chatroom_member cm LEFT JOIN contact c ON c.id=cm.member_id WHERE cm.room_id=?")?;
                let rows=stmt.query_map([room],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?.unwrap_or_default(),r.get::<_,Option<String>>(2)?.unwrap_or_default())))?.collect::<rusqlite::Result<Vec<_>>>()?;
                let targets=rows.iter().filter_map(|r|r.0.clone()).collect();
                let nicknames=load_group_nickname_map_from_conn(&conn,&username,Some(&targets));
                for (uid,nick,remark) in rows{
                    let Some(uid)=uid else{observe::partial("contact/contact.db");continue;};
                    let contact=contact_display(&uid,&nick,&remark,&names.map);
                    let nickname=nicknames.get(&uid).filter(|s|!s.is_empty()).cloned();
                    members.push(ChatMember{display_name:nickname.clone().unwrap_or_else(||contact.clone()),contact_display_name:contact,nickname,is_owner:uid==owner,username:uid});
                }
            }
        }
        if members.is_empty(){
            // Speaker aggregation is explicitly incomplete; it cannot reconstruct silent members.
            observe::partial("contact/contact.db");
            let (shards,_)=find_msg_shards(db,names,&username,None,None).await?;
            let mut users=HashSet::new();
            for shard in shards{
                let (conn,_)=db.open_query_conn(&shard.rel_key).await?.context("消息分片不可用")?;
                let ids=load_id2u(&conn, &shard.rel_key);
                let mut stmt=conn.prepare(&format!("SELECT DISTINCT real_sender_id FROM [{}] WHERE real_sender_id>0",shard.table))?;
                for id in stmt.query_map([],|r|r.get::<_,i64>(0))?{
                    if let Some(u)=ids.get(&id?).filter(|u|*u!=&username){users.insert(u.clone());}
                }
            }
            let nicknames=load_group_nickname_map_from_conn(&conn,&username,Some(&users));
            for u in users{
                let contact=names.display(&u);let nickname=nicknames.get(&u).filter(|s|!s.is_empty()).cloned();
                members.push(ChatMember{display_name:nickname.clone().unwrap_or_else(||contact.clone()),contact_display_name:contact,nickname,is_owner:false,username:u});
            }
        }
        members.sort_by(|a,b|b.is_owner.cmp(&a.is_owner).then(a.display_name.cmp(&b.display_name)).then(a.username.cmp(&b.username)));
        Ok::<_,anyhow::Error>(members)
    }).await;
    let mut meta = ResponseMeta::default();
    for warning in warnings {
        meta.complete = false;
        meta.warnings.push(warning);
    }
    for source in current_unknown_shards(db, names)
        .into_iter()
        .filter(|s| crate::meta::shard_relevant(s, Some(false)))
    {
        meta.warn("missing_key", Some(source), "分片缺少密钥");
    }
    Ok(serde_json::to_value(ListResponse {
        data: result?,
        meta,
        next_cursor: None,
    })?)
}

//! Committed command contracts. Update only via the m2_schema example.
use crate::model::*;
use schemars::{schema::RootSchema, schema_for};
use std::collections::BTreeMap;
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct ErrorResponse {
    pub error: crate::Error,
}
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct KeyInfo {
    pub db: String,
    pub preview: String,
    pub enc_key: Option<String>,
}
pub fn command_schemas() -> BTreeMap<&'static str, RootSchema> {
    BTreeMap::from([
        (
            "sync-pull",
            schema_for!(ListResponse<crate::sync::SyncEvent>),
        ),
        (
            "sync-ack",
            schema_for!(ListResponse<crate::sync::AckResult>),
        ),
        (
            "sync-status",
            schema_for!(ListResponse<crate::sync::SyncStatus>),
        ),
        (
            "sync-reset",
            schema_for!(ListResponse<crate::sync::ResetResult>),
        ),
        (
            "sync-baseline",
            schema_for!(ListResponse<crate::sync::SyncStatus>),
        ),
        ("history", schema_for!(ListResponse<Message>)),
        ("search", schema_for!(ListResponse<SearchHit>)),
        ("timeline", schema_for!(ListResponse<Message>)),
        (
            "new-messages",
            schema_for!(ListResponse<crate::sync::SyncEvent>),
        ),
        ("watch", schema_for!(ListResponse<crate::sync::SyncEvent>)),
        ("export", schema_for!(ListResponse<Message>)),
        ("sessions", schema_for!(ListResponse<Session>)),
        ("unread", schema_for!(ListResponse<Session>)),
        ("contacts", schema_for!(ListResponse<Contact>)),
        ("members", schema_for!(ListResponse<ChatMember>)),
        ("favorites", schema_for!(ListResponse<Favorite>)),
        ("stats", schema_for!(ListResponse<Statistics>)),
        ("sns-feed", schema_for!(ListResponse<Post>)),
        ("sns-search", schema_for!(ListResponse<Post>)),
        ("sns-notifications", schema_for!(ListResponse<Notification>)),
        ("biz-articles", schema_for!(ListResponse<Article>)),
        ("attachments", schema_for!(ListResponse<Attachment>)),
        ("extract", schema_for!(ListResponse<Extraction>)),
        ("doctor", schema_for!(ListResponse<DoctorCheck>)),
        ("doctor-disk", schema_for!(ListResponse<crate::disk::Audit>)),
        ("key-list", schema_for!(ListResponse<KeyInfo>)),
        ("error", schema_for!(ErrorResponse)),
    ])
}
#[cfg(test)]
mod tests {
    #[test]
    fn message_key_schema_matches_wire_string() {
        let schema = serde_json::to_value(schemars::schema_for!(crate::model::MsgKey)).unwrap();
        assert_eq!(schema["type"], "string");
        assert!(schema["pattern"].as_str().unwrap().contains("Msg_"));
    }
    #[test]
    fn committed_command_schemas_match() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/schema");
        for (command, schema) in super::command_schemas() {
            let actual = serde_json::to_string_pretty(&schema).unwrap() + "\n";
            let expected = std::fs::read_to_string(root.join(format!("{command}.json"))).expect(
                "run cargo run -p wx-core --example m2_schema to explicitly update snapshots",
            );
            assert_eq!(
                actual, expected,
                "schema changed: {command}; update snapshots explicitly"
            );
        }
    }
}

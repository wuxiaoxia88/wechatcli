use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, str::FromStr};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MsgKey {
    pub shard: String,
    pub table: String,
    pub local_id: i64,
}

impl JsonSchema for MsgKey {
    fn schema_name() -> String {
        "MsgKey".into()
    }
    fn json_schema(generator: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        let mut schema = generator.subschema_for::<String>().into_object();
        schema.string = Some(Box::new(schemars::schema::StringValidation {
            pattern: Some("^[A-Za-z0-9_]+:Msg_[0-9a-fA-F]{32}:[1-9][0-9]*$".into()),
            ..Default::default()
        }));
        schema.into()
    }
}
impl std::fmt::Display for MsgKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:{}", self.shard, self.table, self.local_id)
    }
}
impl FromStr for MsgKey {
    type Err = crate::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts: Vec<_> = s.split(':').collect();
        let invalid = || crate::Error::new("invalid_message_key", "消息键无效");
        if parts.len() != 3
            || !parts[0]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || parts[0].is_empty()
            || !parts[1]
                .strip_prefix("Msg_")
                .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid());
        }
        let local_id = parts[2].parse::<i64>().map_err(|_| invalid())?;
        if local_id < 1 {
            return Err(invalid());
        }
        Ok(Self {
            shard: parts[0].into(),
            table: parts[1].into(),
            local_id,
        })
    }
}
impl Serialize for MsgKey {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}
impl<'de> Deserialize<'de> for MsgKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    Private,
    Group,
    Official,
    Folded,
    Other,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ChatRef {
    pub username: String,
    pub display_name: String,
    pub kind: ChatKind,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SenderRef {
    pub username: String,
    pub display_name: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct VoiceRef {
    pub server_id: i64,
    pub duration_ms: Option<i64>,
    pub available: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Text,
    Image,
    Voice,
    Video,
    File,
    Link,
    Quote,
    Forward,
    Card,
    Location,
    Emoji,
    Call,
    System,
    Revoked,
    Miniapp,
    Transfer,
    Redpacket,
    Unknown,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageContent {
    Text {
        text: String,
    },
    Image {
        md5: Option<String>,
        raw: String,
    },
    Voice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcript: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cached: Option<bool>,
        duration_ms: Option<i64>,
        raw: String,
    },
    Video {
        md5: Option<String>,
        raw: String,
    },
    File {
        title: Option<String>,
        md5: Option<String>,
        size: Option<i64>,
        raw: String,
    },
    Link {
        title: Option<String>,
        description: Option<String>,
        url: Option<String>,
        raw: String,
    },
    Quote {
        title: Option<String>,
        server_id: Option<i64>,
        sender: Option<String>,
        content: Option<String>,
        raw: String,
    },
    Forward {
        title: Option<String>,
        description: Option<String>,
        record: Option<String>,
        items: Vec<ForwardItem>,
        raw: String,
    },
    Card {
        username: Option<String>,
        nickname: Option<String>,
        raw: String,
    },
    Location {
        latitude: Option<f64>,
        longitude: Option<f64>,
        label: Option<String>,
        city: Option<String>,
        raw: String,
    },
    Emoji {
        url: Option<String>,
        raw: String,
    },
    Call {
        raw: String,
    },
    System {
        raw: String,
    },
    Revoked {
        raw: String,
    },
    Miniapp {
        title: Option<String>,
        app_id: Option<String>,
        username: Option<String>,
        path: Option<String>,
        url: Option<String>,
        raw: String,
    },
    Transfer {
        amount: Option<String>,
        memo: Option<String>,
        pay_sub_type: Option<i64>,
        raw: String,
    },
    Redpacket {
        title: Option<String>,
        raw: String,
    },
    Unknown {
        raw: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Message {
    pub key: MsgKey,
    pub server_id: i64,
    pub sort_seq: i64,
    pub create_time: i64,
    pub time: String,
    pub chat: ChatRef,
    pub sender: SenderRef,
    pub is_self: bool,
    pub kind: MessageKind,
    pub type_code: i64,
    pub sub_type: Option<i64>,
    pub text: Option<String>,
    pub content: MessageContent,
    pub voice: Option<VoiceRef>,
    pub attachment_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Session {
    pub is_placeholder: bool,
    pub chat: ChatRef,
    pub unread: i64,
    pub create_time: i64,
    pub summary: String,
    pub sender: SenderRef,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Contact {
    pub username: String,
    pub display_name: String,
    pub kind: ChatKind,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ChatMember {
    pub is_owner: bool,
    pub contact_display_name: String,
    pub username: String,
    pub display_name: String,
    pub nickname: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchHit {
    pub message: Message,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Warning {
    pub code: String,
    pub source: Option<String>,
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Meta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freshness: Option<crate::meta::Meta>,
    pub complete: bool,
    pub warnings: Vec<Warning>,
    pub sources: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<serde_json::Value>,
}
impl Default for Meta {
    fn default() -> Self {
        Self {
            complete: true,
            warnings: Vec::new(),
            sources: BTreeMap::new(),
            context: None,
            freshness: None,
        }
    }
}
impl Meta {
    pub fn warn(&mut self, code: &str, source: Option<String>, message: &str) {
        self.complete = false;
        self.warnings.push(Warning {
            code: code.into(),
            source,
            message: message.into(),
        });
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ListResponse<T> {
    pub data: Vec<T>,
    pub meta: Meta,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Favorite {
    pub id: i64,
    pub r#type: String,
    pub type_num: i64,
    pub time: String,
    pub timestamp: i64,
    pub preview: String,
    pub from: String,
    pub chat: String,
    pub url: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Article {
    pub time: String,
    pub timestamp: i64,
    pub recv_time: i64,
    pub recv_time_str: String,
    pub account: String,
    pub account_username: String,
    pub title: String,
    pub url: String,
    pub digest: String,
    pub cover_url: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Notification {
    pub r#type: String,
    pub time: String,
    pub timestamp: i64,
    pub from_username: String,
    pub from_nickname: String,
    pub content: String,
    pub feed_id: i64,
    pub feed_author_username: String,
    pub feed_author: String,
    pub feed_preview: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Post {
    pub tid: i64,
    pub timestamp: i64,
    pub time: String,
    pub author_username: String,
    pub author: String,
    pub content: String,
    pub media_count: i64,
    pub media: Vec<PostMedia>,
    pub location: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PostMedia {
    pub r#type: Option<String>,
    pub sub_type: Option<String>,
    pub url: Option<String>,
    pub thumb: Option<String>,
    pub md5: Option<String>,
    pub url_key: Option<String>,
    pub url_token: Option<String>,
    pub url_enc_idx: Option<String>,
    pub thumb_key: Option<String>,
    pub thumb_token: Option<String>,
    pub thumb_enc_idx: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub total_size: Option<i64>,
    pub video_md5: Option<String>,
    pub video_duration: Option<i64>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Attachment {
    pub attachment_id: String,
    pub kind: String,
    pub r#type: String,
    pub local_id: i64,
    pub timestamp: i64,
    pub time: String,
    pub sender: Option<String>,
    pub sender_username: Option<String>,
    pub sender_contact_display: Option<String>,
    pub sender_group_nickname: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Extraction {
    pub kind: String,
    pub md5: String,
    pub dat_path: String,
    pub dat_size: u64,
    pub output: String,
    pub output_size: u64,
    pub format: String,
    pub decoder: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TypeCount {
    pub r#type: String,
    pub count: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HourCount {
    pub hour: u8,
    pub count: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SenderCount {
    pub sender: String,
    pub count: i64,
    pub sender_username: Option<String>,
    pub sender_contact_display: Option<String>,
    pub sender_group_nickname: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Statistics {
    pub chat: String,
    pub username: String,
    pub is_group: bool,
    pub chat_type: String,
    pub total: i64,
    pub by_type: Vec<TypeCount>,
    pub top_senders: Vec<SenderCount>,
    pub by_hour: Vec<HourCount>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub fix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ForwardItem {
    pub datatype: Option<i64>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub source_username: Option<String>,
    pub source_name: Option<String>,
    pub create_time: Option<i64>,
    pub url: Option<String>,
    pub md5: Option<String>,
    pub children: Vec<ForwardItem>,
}

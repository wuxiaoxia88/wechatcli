//! Feed the daemon's typed envelope through the actual command output paths.
use super::*;

#[test]
fn data_commands_keep_daemon_envelope() {
    let names = wx_core::query::Names {
        aliases: Default::default(),
        map: std::collections::HashMap::from([("synthetic".into(), "synthetic".into())]),
        md5_to_uname: Default::default(),
        msg_db_keys: vec![],
        biz_msg_db_keys: vec![],
        verify_flags: Default::default(),
    };
    let response = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(wx_core::query::q_contacts(&names, None, 5))
        .unwrap();
    transport::TEST_RESPONSE.with(|v| *v.borrow_mut() = Some(response.clone()));
    let commands: Vec<(&str, Box<dyn Fn() -> anyhow::Result<()>>)> = vec![
        (
            "contacts",
            Box::new(|| contacts::cmd_contacts(None, 5, true)),
        ),
        (
            "members",
            Box::new(|| members::cmd_members("synthetic".into(), true)),
        ),
        (
            "favorites",
            Box::new(|| favorites::cmd_favorites(5, None, None, true)),
        ),
        (
            "biz-articles",
            Box::new(|| biz_articles::cmd_biz_articles(5, None, None, None, false, true)),
        ),
        (
            "sns-feed",
            Box::new(|| sns_feed::cmd_sns_feed(5, None, None, None, true)),
        ),
        (
            "sns-search",
            Box::new(|| sns_search::cmd_sns_search("synthetic".into(), 5, None, None, None, true)),
        ),
        (
            "sns-notifications",
            Box::new(|| sns_notifications::cmd_sns_notifications(5, None, None, false, true)),
        ),
    ];
    for (name, command) in commands {
        output::TEST_OUTPUT.with(|v| *v.borrow_mut() = Some(vec![]));
        command().unwrap();
        let rows = output::TEST_OUTPUT.with(|v| v.borrow_mut().take().unwrap());
        assert_eq!(
            rows,
            vec![response.clone()],
            "{name}: must retain nonempty data, meta and cursor"
        );
    }
    transport::TEST_RESPONSE.with(|v| *v.borrow_mut() = None);
}

// Build schema-valid synthetic DTO rows, then use the same typed-list serializer
// used by daemon query handlers. No real database, Keychain, socket or state write.
fn sample(schema: &serde_json::Value, root: &serde_json::Value) -> serde_json::Value {
    use serde_json::{json, Value};
    if let Some(reference) = schema["$ref"].as_str() {
        return sample(root.pointer(&reference[1..]).unwrap(), root);
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = schema[key].as_array() {
            return sample(&branches[0], root);
        }
    }
    if let Some(values) = schema["enum"].as_array() {
        return values[0].clone();
    }
    let ty = schema["type"]
        .as_str()
        .or_else(|| schema["type"][0].as_str());
    match ty {
        Some("object") => {
            let mut obj = serde_json::Map::new();
            if let Some(required) = schema["required"].as_array() {
                for name in required {
                    let name = name.as_str().unwrap();
                    obj.insert(name.into(), sample(&schema["properties"][name], root));
                }
            }
            Value::Object(obj)
        }
        Some("array") => json!([sample(&schema["items"], root)]),
        Some("integer" | "number") => json!(1),
        Some("boolean") => json!(true),
        Some("string") if schema.get("pattern").is_some() => {
            json!("message_0:Msg_00000000000000000000000000000000:1")
        }
        Some("string") => json!("synthetic"),
        _ => Value::Null,
    }
}

fn typed_response<T: serde::de::DeserializeOwned + serde::Serialize>(
    row: serde_json::Value,
) -> serde_json::Value {
    let row: T = serde_json::from_value(row).unwrap();
    wx_core::query::contract::typed_list(vec![row], Default::default()).unwrap()
}

fn handler_response(name: &str, row: serde_json::Value) -> serde_json::Value {
    use wx_core::model::*;
    match name {
        "history" | "timeline" | "export" => typed_response::<Message>(row),
        "new-messages" | "watch" | "sync-pull" => typed_response::<wx_core::sync::SyncEvent>(row),
        "sync-ack" => typed_response::<wx_core::sync::AckResult>(row),
        "sync-reset" => typed_response::<wx_core::sync::ResetResult>(row),
        "sync-status" | "sync-baseline" => typed_response::<wx_core::sync::SyncStatus>(row),
        "search" => typed_response::<SearchHit>(row),
        "sessions" | "unread" => typed_response::<Session>(row),
        "contacts" => typed_response::<Contact>(row),
        "members" => typed_response::<ChatMember>(row),
        "favorites" => typed_response::<Favorite>(row),
        "stats" => typed_response::<Statistics>(row),
        "sns-feed" | "sns-search" => typed_response::<Post>(row),
        "sns-notifications" => typed_response::<Notification>(row),
        "biz-articles" => typed_response::<Article>(row),
        "attachments" => typed_response::<Attachment>(row),
        "extract" => typed_response::<Extraction>(row),
        "doctor" => typed_response::<DoctorCheck>(row),
        "doctor-disk" => wx_core::query::contract::typed_list(
            vec![wx_core::disk::Audit {
                total_bytes: 0,
                state_db_bytes: 0,
                journal_rows: Some(0),
                items: Default::default(),
                unexpected: vec![],
                logs_over_quota: false,
                data_over_quota: false,
            }],
            Default::default(),
        )
        .unwrap(),
        "key-list" => wx_core::query::contract::typed_list(
            vec![wx_core::schema::KeyInfo {
                db: "synthetic".into(),
                preview: "[redacted]".into(),
                enc_key: None,
            }],
            Default::default(),
        )
        .unwrap(),
        _ => panic!("missing command fixture: {name}"),
    }
}

#[test]
fn every_schema_data_command_keeps_nonempty_envelope() {
    use clap::Parser;
    let opts = output::OutputOpts {
        json: true,
        with_meta: false,
        debug_source: false,
    };
    for (name, schema) in wx_core::schema::command_schemas() {
        if name == "error" {
            continue;
        }
        let schema = serde_json::to_value(schema).unwrap();
        let row = sample(&schema["properties"]["data"]["items"], &schema);
        let mut response = handler_response(name, row);
        response["next_cursor"] = serde_json::json!("synthetic-cursor");
        response["meta"]["warnings"] =
            serde_json::json!([{ "code": "synthetic_warning", "message": "synthetic warning" }]);
        assert!(!response["data"].as_array().unwrap().is_empty());
        assert!(response["meta"].is_object());
        transport::TEST_RESPONSE.with(|v| *v.borrow_mut() = Some(response.clone()));
        output::TEST_OUTPUT.with(|v| *v.borrow_mut() = Some(vec![]));
        match name {
            // These local commands have no daemon request; test their shared JSON
            // output boundary with synthetic typed output, avoiding OS access.
            "doctor" | "doctor-disk" | "key-list" => {
                output::print_value(&response, &output::resolve(true)).unwrap()
            }
            "sync-pull" | "sync-ack" | "sync-reset" | "sync-status" | "sync-baseline" => {
                output::print_response(&response, &opts).unwrap()
            }
            "watch" => watch::print_event(&response, &opts).unwrap(),
            "new-messages" => {
                // The command persists consumer state; exercise its output boundary.
                output::print_response(&response, &opts).unwrap();
            }
            _ => {
                let mut args = vec!["wx", name];
                match name {
                    "history" | "members" | "stats" | "attachments" | "export" => {
                        args.push("synthetic")
                    }
                    "search" | "sns-search" => args.push("synthetic"),
                    "extract" => args.extend(["synthetic", "-o", "/tmp/m2c-unused"]),
                    _ => {}
                }
                if name == "export" {
                    args.extend(["--format", "json"]);
                }
                if name != "export" {
                    args.push("--json");
                }
                dispatch(Cli::try_parse_from(args).unwrap()).unwrap();
            }
        }
        let rows = output::TEST_OUTPUT.with(|v| v.borrow_mut().take().unwrap());
        assert_eq!(
            rows,
            vec![response.clone()],
            "{name} must preserve the handler envelope"
        );
        if name == "export" {
            for flags in [vec!["--json"], vec!["--json", "-f", "json"]] {
                output::TEST_OUTPUT.with(|v| *v.borrow_mut() = Some(vec![]));
                let mut args = vec!["wx", "export", "synthetic"];
                args.extend(flags);
                dispatch(Cli::try_parse_from(args).unwrap()).unwrap();
                let rows = output::TEST_OUTPUT.with(|v| v.borrow_mut().take().unwrap());
                assert_eq!(rows, vec![response.clone()]);
            }
        }
        transport::TEST_RESPONSE.with(|v| *v.borrow_mut() = None);
    }
}

#[test]
fn malformed_response_is_internal_error_not_empty_success() {
    for value in [
        serde_json::json!({"meta": {}}),
        serde_json::json!({"data": []}),
        serde_json::json!({"data": null, "meta": {}}),
    ] {
        let err = output::print_response(
            &value,
            &output::OutputOpts {
                json: true,
                with_meta: false,
                debug_source: false,
            },
        )
        .unwrap_err();
        assert_eq!(wx_core::Error::from_anyhow(&err).code, "internal");
    }
}

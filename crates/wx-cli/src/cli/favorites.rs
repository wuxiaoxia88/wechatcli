use super::output::{emit_warnings, print_response, OutputOpts};
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

fn parse_fav_type(s: &str) -> Option<i64> {
    match s {
        "text" => Some(1),
        "image" => Some(2),
        "article" => Some(5),
        "card" => Some(19),
        "video" => Some(20),
        _ => None,
    }
}

pub fn cmd_favorites(
    limit: usize,
    fav_type: Option<String>,
    query: Option<String>,
    json: bool,
) -> Result<()> {
    let type_val = fav_type.as_deref().and_then(parse_fav_type);
    let resp = transport::send(Request::Favorites {
        limit,
        fav_type: type_val,
        query,
    })?;
    emit_warnings(&resp.data);
    print_response(
        &resp.data,
        &OutputOpts {
            json,
            with_meta: false,
            debug_source: false,
        },
    )
}

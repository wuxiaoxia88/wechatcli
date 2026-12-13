use anyhow::Result;
use clap::Subcommand;
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum OcrCommand {
    /// 兼容命令，系统内置 OCR 无需安装
    Install {
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// 检查系统 OCR 与 HEVC 解码能力
    Status {
        #[arg(long)]
        json: bool,
    },
    /// 离线识别指定图片消息（全程内存解密与推理，不落明文图片文件）
    Recognize {
        chat: String,
        /// 完整 msg_key（如 message_0:Msg_<32hex>:42）或 attachment_id
        id: String,
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: OcrCommand) -> Result<()> {
    match command {
        OcrCommand::Install { from, json } => {
            let message = if from.is_some() {
                "OCR 由系统内置，无需安装；已忽略 --from"
            } else {
                "OCR 由系统内置，无需安装"
            };
            if json {
                print_json(serde_json::json!({"message": message}))?;
            } else {
                println!("{message}");
            }
            Ok(())
        }
        OcrCommand::Status { json } => print_status(json),
        OcrCommand::Recognize { chat, id, json } => {
            let response = super::transport::send(crate::ipc::Request::OcrRecognize { chat, id })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&response.data)?);
            } else {
                for row in response.data["data"].as_array().into_iter().flatten() {
                    println!("{}", row["text"].as_str().unwrap_or(""));
                }
            }
            Ok(())
        }
    }
}

fn print_json(data: serde_json::Value) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string(&wx_core::query::contract::envelope(data)?)?
    );
    Ok(())
}

fn print_status(json: bool) -> Result<()> {
    let data = wx_core::ocr::status();
    if json {
        print_json(data)?;
    } else {
        println!(
            "{} available={} languages={} hevc_decoder={}",
            data["backend"].as_str().unwrap_or(""),
            data["available"],
            data["languages"],
            data["hevc_decoder"].as_str().unwrap_or("")
        );
        if let Some(hint) = data["error"]["hint"].as_str() {
            println!(
                "{} {hint}",
                data["error"]["code"].as_str().unwrap_or_default()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    #[test]
    fn ocr_entry_points_parse() {
        for args in [
            vec!["wx", "ocr", "install", "--from", "/tmp/wechatcli-ocr"],
            vec!["wx", "ocr", "status", "--json"],
            vec!["wx", "ocr", "recognize", "synthetic", "att_id", "--json"],
            vec!["wx", "history", "synthetic", "--ocr"],
            vec!["wx", "sync", "pull", "--consumer", "test", "--ocr"],
        ] {
            super::super::Cli::try_parse_from(args).unwrap();
        }
    }
}

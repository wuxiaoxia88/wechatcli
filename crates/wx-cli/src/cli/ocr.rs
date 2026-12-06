use anyhow::Result;
use clap::Subcommand;
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum OcrCommand {
    /// 下载并校验 PaddleOCR PP-OCRv4 ONNX 模型（支持 --from 本地目录离线安装）
    Install {
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// 检查 PaddleOCR 模型与 ONNX Runtime 动态库安装状态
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
    let root = crate::config::cli_dir().join("models");
    match command {
        OcrCommand::Install { from, json } => {
            wx_core::ocr::models::install(&root, from.as_deref())?;
            print_status(&root, json)
        }
        OcrCommand::Status { json } => print_status(&root, json),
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

fn print_status(root: &std::path::Path, json: bool) -> Result<()> {
    let data = wx_core::ocr::models::status(root);
    if json {
        println!(
            "{}",
            serde_json::json!({"data":[data],"meta":wx_core::model::Meta::default()})
        );
    } else {
        println!(
            "{} installed={} models_present={} ort_runtime_ready={} verified={} bytes={}",
            data["model_id"].as_str().unwrap_or(""),
            data["installed"],
            data["models_present"],
            data["ort_runtime_ready"],
            data["verified"],
            data["size"]
        );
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

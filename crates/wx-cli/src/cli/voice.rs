use anyhow::Result;
use clap::Subcommand;
use std::path::PathBuf;
#[derive(Subcommand)]
pub enum AsrCommand {
    Install {
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
}
#[derive(Subcommand)]
pub enum VoiceCommand {
    Transcribe {
        chat: String,
        id: String,
        #[arg(long)]
        json: bool,
    },
}
pub fn asr(command: AsrCommand) -> Result<()> {
    let root = crate::config::cli_dir().join("models");
    let json = match command {
        AsrCommand::Install { from, json } => {
            wx_core::voice::models::install(&root, from.as_deref())?;
            json
        }
        AsrCommand::Status { json } => json,
    };
    let data = wx_core::voice::models::status(&root);
    if json {
        println!(
            "{}",
            serde_json::json!({"data":[data],"meta":wx_core::model::Meta::default()})
        );
    } else {
        println!(
            "{} installed={} verified={} bytes={}",
            data["model_id"].as_str().unwrap(),
            data["installed"],
            data["verified"],
            data["size"]
        );
    }
    Ok(())
}
pub fn voice(command: VoiceCommand) -> Result<()> {
    let VoiceCommand::Transcribe { chat, id, json } = command;
    let response = super::transport::send(crate::ipc::Request::TranscribeVoice { chat, id })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&response.data)?);
    } else {
        for row in response.data["data"].as_array().into_iter().flatten() {
            println!("{}", row["text"].as_str().unwrap_or(""));
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use clap::Parser;
    #[test]
    fn entry_points_parse() {
        for args in [
            vec!["wx", "voice", "transcribe", "synthetic", "42", "--json"],
            vec!["wx", "asr", "install", "--from", "/tmp/wechatcli-models"],
            vec!["wx", "asr", "status", "--json"],
            vec!["wx", "history", "synthetic", "--transcribe"],
            vec!["wx", "sync", "pull", "--consumer", "test", "--transcribe"],
        ] {
            super::super::Cli::try_parse_from(args).unwrap();
        }
    }
}

use super::{
    output::{emit_warnings, print_response, OutputOpts},
    transport,
};
use crate::ipc::Request;
use anyhow::Result;
use clap::Subcommand;
#[derive(Subcommand)]
pub enum SyncCommand {
    Pull {
        #[arg(long)]
        transcribe: bool,
        #[arg(long)]
        ocr: bool,
        #[arg(long, required_unless_present = "after", conflicts_with = "after")]
        consumer: Option<String>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    Ack {
        #[arg(long)]
        consumer: String,
        #[arg(long)]
        cursor: String,
        #[arg(long)]
        json: bool,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    Reset {
        #[arg(long, required_unless_present = "all", conflicts_with = "all")]
        consumer: Option<String>,
        #[arg(long, requires = "consumer", conflicts_with = "all")]
        delete: bool,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    Baseline {
        #[arg(long)]
        backfill_days: Option<u32>,
        #[arg(long)]
        json: bool,
    },
}
pub fn run(command: SyncCommand) -> Result<()> {
    let (req, json) = match command {
        SyncCommand::Pull {
            transcribe,
            ocr,
            consumer,
            after,
            limit,
            json,
        } => (
            Request::SyncPull {
                mcp: None,
                transcribe,
                ocr,
                consumer,
                after,
                limit,
            },
            json,
        ),
        SyncCommand::Ack {
            consumer,
            cursor,
            json,
        } => (Request::SyncAck { consumer, cursor }, json),
        SyncCommand::Status { json } => (Request::SyncStatus, json),
        SyncCommand::Reset {
            consumer,
            delete,
            all,
            json,
        } => (
            Request::SyncReset {
                consumer,
                delete,
                all,
            },
            json,
        ),
        SyncCommand::Baseline {
            backfill_days,
            json,
        } => (Request::SyncBaseline { backfill_days }, json),
    };
    let response = transport::send(req)?;
    emit_warnings(&response.data);
    print_response(
        &response.data,
        &OutputOpts {
            json,
            with_meta: true,
            debug_source: false,
        },
    )
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    #[test]
    fn clap_sync_consumer_and_cursor_exclusivity() {
        for args in [
            vec!["wx", "sync", "pull", "--consumer", "agent", "--json"],
            vec!["wx", "sync", "pull", "--after", "opaque"],
            vec![
                "wx",
                "sync",
                "ack",
                "--consumer",
                "agent",
                "--cursor",
                "opaque",
            ],
            vec!["wx", "sync", "reset", "--all"],
            vec!["wx", "sync", "baseline", "--backfill-days", "7"],
            vec!["wx", "sync", "status", "--json"],
        ] {
            assert!(super::super::Cli::try_parse_from(args).is_ok());
        }
        for args in [
            vec!["wx", "sync", "pull"],
            vec![
                "wx",
                "sync",
                "pull",
                "--consumer",
                "agent",
                "--after",
                "opaque",
            ],
            vec!["wx", "sync", "reset", "--all", "--delete"],
            vec!["wx", "sync", "ack", "--consumer", "agent"],
        ] {
            assert!(super::super::Cli::try_parse_from(args).is_err());
        }
    }
}

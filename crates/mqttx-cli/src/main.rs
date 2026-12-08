mod bridge;
mod cli;
mod commands;
mod error;
mod headless;
mod mcp;

use clap::Parser;
use mqttx_core::i18n::{Lang, set_lang};
use mqttx_core::store::Storage;

use crate::cli::{Cli, Command};
use crate::commands::{PubArgs, SubArgs};

fn main() {
    let cli = Cli::parse();
    // CLI 面向脚本与 MCP：固定英文，不受桌面语言设置影响。
    set_lang(Lang::En);
    commands::set_verbose(cli.verbose);
    let storage = Storage::new();
    let json = cli.json;
    let result = match cli.command {
        Command::Connections => commands::list_connections(&storage, json),
        Command::Connect {
            connection,
            timeout,
        } => commands::connect(&storage, &connection, timeout, json),
        Command::Disconnect {
            connection,
            timeout,
        } => commands::disconnect(&storage, &connection, timeout, json),
        Command::Status { connection } => commands::status(&storage, connection.as_deref(), json),
        Command::Sub {
            connection,
            topic,
            qos,
            count,
            timeout,
            direction,
            headless,
            bridge,
        } => commands::subscribe(
            &storage,
            SubArgs {
                connection,
                topic,
                qos,
                count,
                timeout,
                direction,
                headless,
                bridge,
            },
            json,
        ),
        Command::Pub {
            connection,
            topic,
            message,
            file,
            encoding,
            qos,
            retain,
            content_type,
            user_properties,
            timeout,
            headless,
            bridge,
        } => commands::pub_message(
            &storage,
            PubArgs {
                connection,
                topic,
                message,
                file,
                encoding,
                qos,
                retain,
                content_type,
                user_properties,
                timeout,
                headless,
                bridge,
            },
            json,
        ),
        Command::Mcp { headless, bridge } => mcp::run(storage, headless, bridge, cli.verbose),
    };

    if let Err(err) = result {
        if err.exit != 130 {
            err.report(json);
        }
        std::process::exit(err.exit);
    }
}

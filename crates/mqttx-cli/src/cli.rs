use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "mqttx-cli",
    version,
    about = "MQTTX command line client and MCP server",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Emit machine-readable JSON on stdout.
    #[arg(long, global = true)]
    pub json: bool,
    /// Verbose diagnostics on stderr (never prints secrets).
    #[arg(long, global = true)]
    pub verbose: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List saved connections (works without the GUI).
    Connections,
    /// Connect a saved connection through the running GUI bridge.
    Connect {
        /// Connection id or unique name.
        connection: String,
        #[arg(long, default_value_t = 15)]
        timeout: u64,
    },
    /// Disconnect a saved connection through the running GUI bridge.
    Disconnect {
        /// Connection id or unique name.
        connection: String,
        #[arg(long, default_value_t = 10)]
        timeout: u64,
    },
    /// Query connection status through the running GUI bridge.
    Status {
        /// Connection id or unique name; omit to list all.
        connection: Option<String>,
    },
    /// Subscribe and stream messages until count/timeout/Ctrl-C.
    Sub {
        /// Connection id or unique name.
        connection: String,
        #[arg(short = 't', long)]
        topic: String,
        #[arg(long, default_value_t = 0)]
        qos: u8,
        /// Stop after this many messages.
        #[arg(long)]
        count: Option<usize>,
        /// Stop after this many seconds (0 = no timeout).
        #[arg(long, default_value_t = 0)]
        timeout: u64,
        /// all | received | published
        #[arg(long, default_value = "all")]
        direction: String,
        /// Use a headless session instead of the GUI bridge.
        #[arg(long, conflicts_with = "bridge")]
        headless: bool,
        /// Require the GUI bridge (fail if unavailable).
        #[arg(long)]
        bridge: bool,
    },
    /// Publish one message.
    Pub {
        /// Connection id or unique name.
        connection: String,
        #[arg(short = 't', long)]
        topic: String,
        /// UTF-8 payload text.
        #[arg(short = 'm', long, conflicts_with = "file")]
        message: Option<String>,
        /// Raw payload bytes from a file.
        #[arg(short = 'f', long)]
        file: Option<PathBuf>,
        /// utf8 | base64 (applies to --message).
        #[arg(long, default_value = "utf8")]
        encoding: EncodingArg,
        #[arg(long, default_value_t = 0)]
        qos: u8,
        #[arg(long)]
        retain: bool,
        #[arg(long)]
        content_type: Option<String>,
        /// Repeatable key=value user property.
        #[arg(long = "user-property")]
        user_properties: Vec<String>,
        /// Wait for broker acknowledgement before exiting.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        /// Use a headless session instead of the GUI bridge.
        #[arg(long, conflicts_with = "bridge")]
        headless: bool,
        /// Require the GUI bridge (fail if unavailable).
        #[arg(long)]
        bridge: bool,
    },
    /// Run the MCP server over stdio.
    Mcp {
        /// Force a headless MQTT session (no GUI bridge).
        #[arg(long, conflicts_with = "bridge")]
        headless: bool,
        /// Require the GUI bridge (fail if unavailable).
        #[arg(long)]
        bridge: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EncodingArg {
    Utf8,
    Base64,
}

impl From<EncodingArg> for mqttx_core::agent::PayloadEncoding {
    fn from(value: EncodingArg) -> Self {
        match value {
            EncodingArg::Utf8 => Self::Utf8,
            EncodingArg::Base64 => Self::Base64,
        }
    }
}

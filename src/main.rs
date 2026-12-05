mod bridge;
mod config;
mod http;
mod mcp;
mod server;
mod view;
mod wire;
mod wrap;

use std::{ffi::OsString, path::PathBuf};

use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};

use crate::config::Config;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Path to the TOML configuration.
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// Also expose MCP on stdin/stdout and exit when that client disconnects.
    #[arg(long)]
    stdio: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Launch a harness pointed at a configured p2mcp model.
    Wrap {
        /// Harness name from [harnesses.NAME].
        harness: String,
        /// API name from [apis.NAME].
        #[arg(long)]
        api: Option<String>,
        /// Override the selected API's default model.
        #[arg(long, visible_alias = "model", value_name = "ID")]
        model_id: Option<String>,
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "HARNESS_ARGS"
        )]
        args: Vec<OsString>,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Some(Command::Wrap {
            harness,
            api,
            model_id,
            args: forwarded,
        }) => {
            ensure!(!args.stdio, "--stdio applies to the p2mcp server");
            let path = args.config.map_or_else(Config::user_path, Ok)?;
            wrap::run(
                &Config::load(&path)?,
                &harness,
                api.as_deref(),
                model_id.as_deref(),
                forwarded,
            )
        }
        None => {
            let path = args.config.unwrap_or_else(|| PathBuf::from("p2mcp.toml"));
            server::run(path, args.stdio)
        }
    }
}

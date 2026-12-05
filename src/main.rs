mod bridge;
mod config;
mod http;
mod mcp;
mod server;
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
        #[command(subcommand)]
        harness: Harness,
    },
}

#[derive(Subcommand)]
enum Harness {
    /// Launch Codex with the configured model and forward its arguments.
    #[command(disable_help_flag = true)]
    Codex {
        /// Model ID from [[models]]. Defaults to codex_model in p2mcp.toml.
        #[arg(long, visible_alias = "model", value_name = "ID")]
        model_id: Option<String>,
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "CODEX_ARGS"
        )]
        args: Vec<OsString>,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Some(Command::Wrap {
            harness:
                Harness::Codex {
                    model_id,
                    args: codex_args,
                },
        }) => {
            ensure!(!args.stdio, "--stdio applies to the p2mcp server");
            let path = args.config.map_or_else(Config::user_path, Ok)?;
            wrap::codex(Config::load(&path)?, model_id.as_deref(), codex_args)
        }
        None => {
            let path = args.config.unwrap_or_else(|| PathBuf::from("p2mcp.toml"));
            server::run(path, args.stdio)
        }
    }
}

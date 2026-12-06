mod bridge;
mod config;
mod context;
mod http;
mod install;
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
    /// Manage the p2mcp configuration file.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Add p2mcp to another application's configuration.
    Install {
        #[command(subcommand)]
        target: InstallTarget,
    },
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

#[derive(Subcommand)]
enum ConfigAction {
    /// Print the configured virtual model routes as JSON.
    Models,
    /// Replace the config with this version's bundled example.
    Reset,
}

#[derive(Subcommand)]
enum InstallTarget {
    /// Register the local MCP URL and /p2mcp mount in SSMCP; repeat safely.
    Ssmcp {
        /// SSMCP destination in user@hostname form.
        #[arg(long)]
        host: String,
        /// SSMCP TOML configuration; defaults to the user config directory.
        #[arg(long)]
        ssmcp_config: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Some(Command::Config {
            action: ConfigAction::Models,
        }) => {
            ensure!(!args.stdio, "--stdio applies to the p2mcp server");
            let path = args.config.map_or_else(Config::user_path, Ok)?;
            let config = Config::load(&path)?;
            config.validate(true)?;
            let models = config
                .apis
                .values()
                .flat_map(|api| &api.models)
                .map(|model| {
                    Ok(serde_json::json!({
                        "id": model.id,
                        "protocol": model.protocol,
                        "base_url": wrap::endpoint(model)?,
                        "token_env": model.token_env,
                    }))
                })
                .collect::<Result<Vec<_>>>()?;
            println!("{}", serde_json::to_string(&models)?);
            Ok(())
        }
        Some(Command::Config {
            action: ConfigAction::Reset,
        }) => {
            ensure!(!args.stdio, "--stdio applies to the p2mcp server");
            let path = args.config.map_or_else(Config::user_path, Ok)?;
            let changed = install::reset_config(&path)?;
            let status = if changed {
                "reset"
            } else {
                "already up to date"
            };
            println!("p2mcp: configuration {status} at {}", path.display());
            Ok(())
        }
        Some(Command::Install {
            target: InstallTarget::Ssmcp { host, ssmcp_config },
        }) => {
            ensure!(!args.stdio, "--stdio applies to the p2mcp server");
            let path = args.config.map_or_else(Config::user_path, Ok)?;
            let config = Config::load(&path)?;
            config.validate(true)?;
            let listener = config.mcp.as_ref().ok_or_else(|| {
                anyhow::anyhow!("configure [mcp] before installing the HTTP resource in SSMCP")
            })?;
            let url = format!("{}/mcp", wrap::origin_for(&listener.host, listener.port)?);
            let destination = ssmcp_config.map_or_else(install::user_path, Ok)?;
            let changed = install::ssmcp(&destination, &host, &url, listener.token_env.as_deref())?;
            println!(
                "p2mcp: {} in {} for {host} ({url})",
                if changed {
                    "SSMCP configured"
                } else {
                    "SSMCP already configured"
                },
                destination.display()
            );
            Ok(())
        }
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
            let path = args.config.map_or_else(Config::user_path, Ok)?;
            server::run(path, args.stdio)
        }
    }
}

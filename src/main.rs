mod bridge;
mod config;
mod http;
mod mcp;
mod wire;
mod wrap;

use std::{collections::BTreeMap, ffi::OsString, net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result, ensure};
use axum::{Router, http::HeaderValue};
use clap::{Parser, Subcommand};
use rmcp::{ServiceExt, transport};
use tokio::{net::TcpListener, signal, task::JoinSet};

use crate::{bridge::Bridge, config::Config, mcp::Mcp, wire::Protocol};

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
    /// Launch Codex with the p2mcp-codex model and forward its arguments.
    #[command(disable_help_flag = true)]
    Codex {
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "CODEX_ARGS"
        )]
        args: Vec<OsString>,
    },
}

#[derive(Default)]
struct ApiListener {
    models: BTreeMap<String, Protocol>,
    token: Option<HeaderValue>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Some(Command::Wrap {
            harness: Harness::Codex { args: codex_args },
        }) => {
            ensure!(!args.stdio, "--stdio applies to the p2mcp server");
            let path = args.config.map_or_else(Config::user_path, Ok)?;
            wrap::codex(Config::load(&path)?, codex_args)
        }
        None => {
            let path = args.config.unwrap_or_else(|| PathBuf::from("p2mcp.toml"));
            run_server(Config::load(&path)?, args.stdio)
        }
    }
}

#[tokio::main]
async fn run_server(config: Config, stdio: bool) -> Result<()> {
    let timeout = config.validate(stdio)?;
    let bridge = Bridge::new(&config.models)?;
    let mut groups = BTreeMap::<(String, u16), ApiListener>::new();
    for model in &config.models {
        let listener = model.listener();
        let token = listener.token()?;
        let group = groups
            .entry((listener.host, listener.port))
            .or_insert_with(|| ApiListener {
                models: BTreeMap::new(),
                token: token.clone(),
            });
        ensure!(
            group.token == token,
            "models on the same listener must use the same API token"
        );
        group.models.insert(model.id.clone(), model.protocol);
    }

    let mut listeners = Vec::new();
    for ((host, port), group) in groups {
        let router = http::router(bridge.clone(), group.models, timeout);
        let listener = bind(&host, port).await?;
        listeners.push((
            listener,
            http::with_token(router, group.token),
            "harness API",
        ));
    }
    if let Some(mcp) = &config.mcp {
        let router = mcp::router(bridge.clone(), &mcp.host);
        let token = mcp.token()?;
        listeners.push((
            bind(&mcp.host, mcp.port).await?,
            http::with_token(router, token),
            "MCP /mcp",
        ));
    }

    let mut servers = JoinSet::new();
    for (listener, router, label) in listeners {
        let addr: SocketAddr = listener.local_addr()?;
        eprintln!("p2mcp {label} listening on {addr}");
        servers.spawn(serve(listener, router));
    }

    let stdio = async {
        if !stdio {
            return std::future::pending().await;
        }
        Mcp::new(bridge)
            .serve(transport::stdio())
            .await?
            .waiting()
            .await?;
        Ok(())
    };

    tokio::select! {
        result = shutdown_signal() => result,
        result = stdio => result,
        result = servers.join_next() => result.context("no HTTP listeners running")?.context("HTTP server task failed")?,
    }
}

async fn bind(host: &str, port: u16) -> Result<TcpListener> {
    TcpListener::bind((host, port))
        .await
        .with_context(|| format!("binding {host} port {port}"))
}

async fn serve(listener: TcpListener, router: Router) -> Result<()> {
    axum::serve(listener, router).await.context("serving HTTP")
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = signal::ctrl_c() => result?,
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    signal::ctrl_c().await?;
    Ok(())
}

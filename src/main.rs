mod bridge;
mod config;
mod http;
mod mcp;
mod wire;

use std::{collections::BTreeMap, fs, net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result, ensure};
use axum::{Router, http::HeaderValue};
use clap::Parser;
use rmcp::{ServiceExt, transport};
use tokio::{net::TcpListener, signal, task::JoinSet};

use crate::{bridge::Bridge, config::Config, mcp::Mcp, wire::Protocol};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Path to the TOML configuration.
    #[arg(short, long, default_value = "p2mcp.toml")]
    config: PathBuf,
    /// Also expose MCP on stdin/stdout and exit when that client disconnects.
    #[arg(long)]
    stdio: bool,
}

#[derive(Default)]
struct ApiListener {
    models: BTreeMap<String, Protocol>,
    token: Option<HeaderValue>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let path = args.config.display();
    let source = fs::read_to_string(&args.config).with_context(|| format!("reading {path}"))?;
    let config: Config = toml::from_str(&source).with_context(|| format!("parsing {path}"))?;
    let timeout = config.validate(args.stdio)?;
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
        if !args.stdio {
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

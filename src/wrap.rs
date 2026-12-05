use std::{ffi::OsString, net::Ipv6Addr, process::Command};

use anyhow::{Context, Result, ensure};
use axum::http::uri::Authority;

use crate::{config::Config, wire::Protocol};

const DEFAULT_CODEX_MODEL: &str = "p2mcp-codex";
const CODEX_TOKEN: &str = "P2MCP_WRAP_CODEX_TOKEN";

pub(crate) fn codex(config: Config, args: Vec<OsString>) -> Result<()> {
    config.validate(true)?;
    let model_id = config.codex_model.as_deref().unwrap_or(DEFAULT_CODEX_MODEL);
    let mut models = config.models.iter().filter(|model| model.id == model_id);
    let model = models
        .next()
        .with_context(|| format!("configure the Codex model {model_id} in p2mcp.toml"))?;
    ensure!(models.next().is_none(), "duplicate model ID {model_id}");
    ensure!(
        model.protocol == Protocol::OpenaiResponses,
        "{model_id} must use protocol openai_responses"
    );

    let host = match model.host.as_str() {
        "0.0.0.0" => "127.0.0.1".into(),
        "::" => "[::1]".into(),
        host if host.parse::<Ipv6Addr>().is_ok() => format!("[{host}]"),
        host => host.to_owned(),
    };
    let authority = format!("{host}:{}", model.port);
    let authority: Authority = authority
        .parse()
        .context("invalid Codex listener address")?;
    ensure!(
        authority.host() == host && authority.port_u16() == Some(model.port),
        "invalid Codex listener host"
    );

    let token = model.listener().token()?;
    let token = token
        .as_ref()
        .map(|value| {
            value
                .to_str()
                .context("Codex token must be an ASCII HTTP header value")
        })
        .transpose()?
        .unwrap_or("local-p2mcp");
    let mut command = Command::new("codex");
    command.env(CODEX_TOKEN, token);
    let overrides = [
        ("model", toml::Value::String(model_id.into())),
        ("model_provider", toml::Value::String("p2mcp".into())),
        (
            "model_providers.p2mcp.name",
            toml::Value::String("p2mcp".into()),
        ),
        (
            "model_providers.p2mcp.base_url",
            toml::Value::String(format!("http://{authority}/v1")),
        ),
        (
            "model_providers.p2mcp.wire_api",
            toml::Value::String("responses".into()),
        ),
        (
            "model_providers.p2mcp.env_key",
            toml::Value::String(CODEX_TOKEN.into()),
        ),
        (
            "model_providers.p2mcp.requires_openai_auth",
            toml::Value::Boolean(false),
        ),
        (
            "model_providers.p2mcp.supports_websockets",
            toml::Value::Boolean(false),
        ),
    ];
    for (key, value) in overrides {
        command.args(["-c", &format!("{key}={value}")]);
    }
    command.args(args);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).context("launching codex from PATH")
    }
    #[cfg(not(unix))]
    {
        let status = command.status().context("launching codex from PATH")?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

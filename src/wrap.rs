use std::{ffi::OsString, net::Ipv6Addr, process::Command};

use anyhow::{Context, Result, bail, ensure};
use axum::http::uri::Authority;

use crate::{
    config::{Api, Config, Model},
    wire::Protocol,
};

pub(crate) fn run(
    config: &Config,
    name: &str,
    api_override: Option<&str>,
    model_override: Option<&str>,
    forwarded: Vec<OsString>,
) -> Result<()> {
    config.validate(true)?;
    let harness = config.harnesses.get(name).with_context(|| {
        format!(
            "unknown harness {name:?}; available harnesses: {}",
            list(config.harnesses.keys().map(String::as_str))
        )
    })?;
    let api_name = api_override
        .or(harness.default_api.as_deref())
        .or(config.default_api.as_deref());
    let candidates = || {
        config
            .apis
            .iter()
            .filter(|(_, api)| harness.adapters.contains_key(&api.protocol))
            .map(|(id, _)| id.as_str())
    };
    let api = api_name
        .and_then(|id| config.apis.get(id))
        .filter(|api| harness.adapters.contains_key(&api.protocol))
        .with_context(|| {
            format!(
                "API {api_name:?} is not available for {name}; available APIs: {}",
                list(candidates())
            )
        })?;
    let adapter = &harness.adapters[&api.protocol];
    let model = model(api, model_override)?;
    let label = &harness.program;
    let mut command = Command::new(label);
    for key in &adapter.unset_env {
        command.env_remove(key);
    }
    for (key, value) in &adapter.env {
        command.env(key, render(value, model, true)?);
    }
    if let Some(cwd) = &adapter.cwd {
        command.current_dir(render(cwd, model, false)?);
    }
    for arg in &adapter.args {
        command.arg(render(arg, model, false)?);
    }
    let mut forwarded = forwarded.into_iter();
    if let Some(first) = forwarded.next() {
        if let Some(mapped) = first.to_str().and_then(|arg| harness.subcommands.get(arg)) {
            command.arg(mapped);
        } else {
            command.arg(first);
        }
    }
    command.args(forwarded);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).with_context(|| format!("launching {label}"))
    }
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .with_context(|| format!("launching {label}"))?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

fn model<'a>(api: &'a Api, explicit: Option<&str>) -> Result<&'a Model> {
    let selected = explicit.or(api.default_model.as_deref());
    if let Some(model) = api
        .models
        .iter()
        .find(|model| Some(model.id.as_str()) == selected)
    {
        return Ok(model);
    }
    if explicit.is_none()
        && let [only] = api.models.as_slice()
    {
        if let Some(stale) = selected {
            eprintln!(
                "p2mcp: configured default {stale:?} is unavailable; using {}",
                only.id
            );
        }
        return Ok(only);
    }
    bail!(
        "model {selected:?} is not available; available model IDs: {}",
        list(api.models.iter().map(|model| model.id.as_str()))
    )
}

fn list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let entries = items.collect::<Vec<_>>();
    if entries.is_empty() {
        "(none)".into()
    } else {
        entries.join(", ")
    }
}

fn render(template: &str, model: &Model, allow_token: bool) -> Result<String> {
    let mut output = String::new();
    let mut rest = template;
    while let Some((literal, tail)) = rest.split_once('{') {
        output.push_str(literal);
        if let Some(after) = tail.strip_prefix('{') {
            output.push('{');
            rest = after;
            continue;
        }
        let (key, after) = tail
            .split_once('}')
            .context("unclosed launch placeholder")?;
        let (key, quoted) = key
            .strip_suffix(".toml")
            .map_or((key, false), |key| (key, true));
        let value = match key {
            "model_id" => model.id.clone(),
            "origin" => origin(model)?,
            "base_url" => {
                let version = if model.protocol == Protocol::AnthropicMessages {
                    ""
                } else {
                    "/v1"
                };
                format!("{}{version}", endpoint(model)?)
            }
            "catalog_url" => format!(
                "{}{}",
                endpoint(model)?,
                model
                    .catalog_path
                    .as_deref()
                    .context("configure catalog_path for this API before using {catalog_url}")?
            ),
            "api_token" if allow_token => match model.listener().token()? {
                Some(token) => token
                    .to_str()
                    .context("API token must be ASCII")?
                    .to_owned(),
                None => "local-p2mcp".into(),
            },
            "api_token" => bail!("api_token can only be used in launch environment values"),
            _ => bail!("unknown launch placeholder {key:?}"),
        };
        if quoted {
            output.push_str(&toml::Value::String(value).to_string());
        } else {
            output.push_str(&value);
        }
        rest = after;
    }
    output.push_str(rest);
    Ok(output)
}

fn origin(model: &Model) -> Result<String> {
    let host = match model.host.as_str() {
        "0.0.0.0" => "127.0.0.1".into(),
        "::" => "[::1]".into(),
        host if host.parse::<Ipv6Addr>().is_ok() => format!("[{host}]"),
        host => host.to_owned(),
    };
    let authority: Authority = format!("{host}:{}", model.port)
        .parse()
        .context("invalid API listener address")?;
    ensure!(
        authority.host() == host && authority.port_u16() == Some(model.port),
        "invalid API listener host"
    );
    Ok(format!("http://{authority}"))
}

fn endpoint(model: &Model) -> Result<String> {
    Ok(format!("{}{}", origin(model)?, model.base_path))
}

use std::{
    env,
    ffi::OsString,
    net::Ipv6Addr,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use axum::http::uri::Authority;

use crate::{
    config::{Api, Config, Model},
    install,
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
    let mut forwarded = forwarded;
    if let Some(first) = forwarded.first_mut()
        && let Some(mapped) = first.to_str().and_then(|arg| harness.subcommands.get(arg))
    {
        *first = mapped.as_str().into();
    }
    let insertions = adapter
        .args
        .iter()
        .filter(|arg| arg.as_str() == "{args}")
        .count();
    ensure!(
        insertions <= 1,
        "{{args}} may appear only once as a complete launch argument"
    );
    let literal_tail = forwarded
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(forwarded.len());
    for arg in &adapter.args {
        if arg == "{args}" {
            command.args(&forwarded[..literal_tail]);
        } else {
            command.arg(render(arg, model, false)?);
        }
    }
    if insertions == 1 {
        command.args(&forwarded[literal_tail..]);
    } else {
        command.args(&forwarded);
    }

    if name == "codex" && api.protocol == Protocol::OpenaiResponses {
        let base_url = render("{base_url}", model, false)?;
        let catalog_url = model
            .catalog_path
            .as_ref()
            .map(|_| render("{catalog_url}", model, false))
            .transpose()?;
        install::codex(
            &codex_config_path(&command)?,
            &base_url,
            catalog_url.as_deref(),
            model.token_env.as_deref(),
        )?;
    }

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

fn codex_config_path(command: &Command) -> Result<PathBuf> {
    let codex_home = match command.get_envs().find(|(key, _)| *key == "CODEX_HOME") {
        Some((_, value)) => value.map(PathBuf::from),
        None => env::var_os("CODEX_HOME").map(PathBuf::from),
    };
    let directory = if let Some(path) = codex_home.filter(|path| !path.as_os_str().is_empty()) {
        command
            .get_current_dir()
            .unwrap_or(Path::new("."))
            .join(path)
    } else {
        env::home_dir()
            .context("could not locate the Codex config directory; set CODEX_HOME")?
            .join(".codex")
    };
    Ok(directory.join("config.toml"))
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
        let (key, format) = if let Some(key) = key.strip_suffix(".toml") {
            (key, "toml")
        } else if let Some(key) = key.strip_suffix(".json") {
            (key, "json")
        } else {
            (key, "")
        };
        let value = match key {
            "model_id" => model.id.clone(),
            "pi_extension" => pi_extension()?,
            "continue_config" => {
                cache_file("continue.yaml", include_str!("../contrib/continue.yaml"))?
            }
            "origin" => origin(model)?,
            "base_url" => {
                let version = if matches!(
                    model.protocol,
                    Protocol::AnthropicMessages | Protocol::GeminiGenerateContent
                ) {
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
        match format {
            "toml" => output.push_str(&toml::Value::String(value).to_string()),
            "json" => output.push_str(&serde_json::to_string(&value)?),
            _ => output.push_str(&value),
        }
        rest = after;
    }
    output.push_str(rest);
    Ok(output)
}

fn origin(model: &Model) -> Result<String> {
    origin_for(&model.host, model.port)
}

pub(crate) fn origin_for(host: &str, port: u16) -> Result<String> {
    let host = match host {
        "0.0.0.0" => "127.0.0.1".into(),
        "::" => "[::1]".into(),
        host if host.parse::<Ipv6Addr>().is_ok() => format!("[{host}]"),
        host => host.to_owned(),
    };
    let authority: Authority = format!("{host}:{port}")
        .parse()
        .context("invalid API listener address")?;
    ensure!(
        authority.host() == host && authority.port_u16() == Some(port),
        "invalid API listener host"
    );
    Ok(format!("http://{authority}"))
}

pub(crate) fn endpoint(model: &Model) -> Result<String> {
    Ok(format!("{}{}", origin(model)?, model.base_path))
}

fn pi_extension() -> Result<String> {
    cache_file(
        "pi-provider.mjs",
        include_str!("../contrib/pi-provider.mjs"),
    )
}

fn cache_file(name: &str, source: &str) -> Result<String> {
    use std::{env, fs, io::Write};
    let base = env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".cache")))
        .context("could not locate the p2mcp cache directory")?;
    let directory = base.join("p2mcp");
    let path = directory.join(name);
    if fs::read_to_string(&path).ok().as_deref() != Some(source) {
        fs::create_dir_all(&directory)?;
        let temporary = directory.join(format!(".{name}-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(source.as_bytes())?;
            drop(file);
            fs::rename(&temporary, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.with_context(|| format!("writing the {name} cache"))?;
    }
    Ok(path
        .to_str()
        .context("p2mcp cache path must be UTF-8")?
        .to_owned())
}

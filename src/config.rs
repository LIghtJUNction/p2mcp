use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::http::HeaderValue;
use serde::Deserialize;

use crate::wire::Protocol;

pub(crate) const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_QUEUE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_QUEUE_REQUESTS: usize = 64;
pub(crate) const MAX_ACTIVE_REQUESTS: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    #[serde(default = "default_timeout")]
    pub response_timeout_secs: u64,
    pub mcp: Option<Listener>,
    pub codex_model: Option<String>,
    pub models: Vec<Model>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listener {
    #[serde(default = "localhost")]
    pub host: String,
    pub port: u16,
    pub token_env: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Model {
    pub id: String,
    #[serde(default = "localhost")]
    pub host: String,
    pub port: u16,
    pub token_env: Option<String>,
    #[serde(default)]
    pub base_path: String,
    pub protocol: Protocol,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let source =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&source, path)
    }

    pub fn parse(source: &str, path: &Path) -> Result<Self> {
        toml::from_str(source).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn user_path() -> Result<PathBuf> {
        let base = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::home_dir().map(|home| home.join(".config")))
            .context("could not locate user config directory; pass --config")?;
        Ok(base.join("p2mcp/p2mcp.toml"))
    }

    pub fn validate(&self, stdio: bool) -> Result<Duration> {
        ensure!(
            stdio || self.mcp.is_some(),
            "configure [mcp] or pass --stdio"
        );
        ensure!(
            !self.models.is_empty(),
            "configure at least one [[models]] entry"
        );
        ensure!(
            (1..=86_400).contains(&self.response_timeout_secs),
            "response_timeout_secs must be between 1 and 86400"
        );
        if let Some(mcp) = &self.mcp {
            mcp.validate()?;
        }
        let mut ids = BTreeSet::new();
        for model in &self.models {
            ensure!(ids.insert(&model.id), "duplicate model ID {}", model.id);
            model.listener().validate()?;
            if !model.base_path.is_empty() {
                ensure!(
                    model.base_path.strip_prefix('/').is_some_and(|path| {
                        path.split('/').all(|segment| {
                            !matches!(segment, "" | "." | "..")
                                && segment.bytes().all(|byte| {
                                    byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)
                                })
                        })
                    }),
                    "invalid base_path {:?} for {}",
                    model.base_path,
                    model.id
                );
                ensure!(
                    model.base_path != "/mcp" && !model.base_path.starts_with("/mcp/"),
                    "base_path /mcp is reserved for MCP"
                );
            }
            ensure!(
                !model.id.is_empty()
                    && model
                        .id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)),
                "invalid model ID {:?}",
                model.id
            );
        }
        Ok(Duration::from_secs(self.response_timeout_secs))
    }
}

impl Model {
    pub fn listener(&self) -> Listener {
        Listener {
            host: self.host.clone(),
            port: self.port,
            token_env: self.token_env.clone(),
        }
    }
}

impl Listener {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.host.is_empty() && self.port != 0,
            "host must be nonempty and port must be nonzero"
        );
        Ok(())
    }

    pub fn token(&self) -> Result<Option<HeaderValue>> {
        let Some(name) = &self.token_env else {
            return Ok(None);
        };
        let token =
            env::var(name).with_context(|| format!("reading token environment variable {name}"))?;
        ensure!(
            !token.is_empty() && !token.bytes().any(|byte| byte.is_ascii_whitespace()),
            "invalid token in {name}"
        );
        let mut value = HeaderValue::from_str(&token)
            .with_context(|| format!("invalid HTTP token in {name}"))?;
        value.set_sensitive(true);
        Ok(Some(value))
    }
}

fn localhost() -> String {
    "127.0.0.1".into()
}

const fn default_timeout() -> u64 {
    300
}

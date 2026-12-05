use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use axum::http::HeaderValue;
use serde::Deserialize;

use crate::wire::Protocol;

pub(crate) const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_QUEUE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_QUEUE_REQUESTS: usize = 64;
pub(crate) const MAX_ACTIVE_REQUESTS: usize = 32;

pub(crate) struct Config {
    pub response_timeout_secs: u64,
    pub mcp: Option<Listener>,
    pub default_api: Option<String>,
    pub catalog_api: Option<Protocol>,
    pub apis: BTreeMap<String, Api>,
    pub harnesses: BTreeMap<String, Harness>,
    pub models: Vec<Model>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default = "default_timeout")]
    response_timeout_secs: u64,
    mcp: Option<Listener>,
    listen: Option<Listener>,
    default_api: Option<String>,
    catalog_api: Option<String>,
    codex_model: Option<String>,
    claude_model: Option<String>,
    models: Models,
    #[serde(default)]
    apis: BTreeMap<String, ApiConfig>,
    #[serde(default)]
    harnesses: BTreeMap<String, Harness>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Models {
    Registry(Vec<String>),
    Legacy(Vec<Model>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiConfig {
    protocol: Protocol,
    default_model: Option<String>,
    models: Option<Vec<String>>,
    listen: Option<Listener>,
    catalog_path: Option<String>,
    #[serde(default)]
    compatibility_prefixes: Vec<String>,
}

pub(crate) struct Api {
    pub protocol: Protocol,
    pub default_model: Option<String>,
    pub models: Vec<Model>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Harness {
    pub program: String,
    pub default_api: Option<String>,
    #[serde(default)]
    pub subcommands: BTreeMap<String, String>,
    pub adapters: BTreeMap<Protocol, Adapter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Adapter {
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub unset_env: Vec<String>,
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listener {
    #[serde(default = "localhost")]
    pub host: String,
    pub port: u16,
    pub token_env: Option<String>,
}

#[derive(Clone, Deserialize)]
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
    #[serde(default)]
    pub catalog_path: Option<String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let source =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&source, path)
    }

    pub fn parse(source: &str, path: &Path) -> Result<Self> {
        let file: ConfigFile =
            toml::from_str(source).with_context(|| format!("parsing {}", path.display()))?;
        file.normalize()
            .with_context(|| format!("configuring {}", path.display()))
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
            ensure!(
                ids.insert((
                    &model.id,
                    model.protocol,
                    &model.host,
                    model.port,
                    &model.base_path
                )),
                "duplicate model ID {} on the same API endpoint",
                model.id
            );
            if let Some(path) = &model.catalog_path {
                ensure!(
                    model.protocol == Protocol::OpenaiResponses
                        && valid_path(path)
                        && !matches!(
                            path.as_str(),
                            "/mcp"
                                | "/v1/models"
                                | "/v1/responses"
                                | "/v1/messages"
                                | "/v1/chat/completions"
                                | "/v1beta/models"
                        )
                        && !path.starts_with("/mcp/"),
                    "invalid Responses catalog_path {path:?}"
                );
            }
            model.listener().validate()?;
            if !model.base_path.is_empty() {
                ensure!(
                    valid_path(&model.base_path),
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

impl ConfigFile {
    fn normalize(self) -> Result<Config> {
        let mut harnesses = self.harnesses;
        let mut apis = BTreeMap::new();
        let mut compatibility_routes = Vec::new();
        match self.models {
            Models::Legacy(models) => {
                ensure!(
                    self.apis.is_empty(),
                    "use model IDs under models when defining apis"
                );
                let mut names = BTreeSet::new();
                for mut model in models {
                    ensure!(
                        names.insert(model.id.clone()),
                        "duplicate model ID {}",
                        model.id
                    );
                    let (name, default_model) = match model.protocol {
                        Protocol::OpenaiResponses => {
                            model
                                .catalog_path
                                .get_or_insert_with(|| "/v1/codex/models".into());
                            ("responses", &self.codex_model)
                        }
                        Protocol::OpenaiChat => ("chat", &None),
                        Protocol::AnthropicMessages => ("messages", &self.claude_model),
                        Protocol::GeminiGenerateContent => ("gemini", &None),
                    };
                    apis.entry(name.into())
                        .or_insert_with(|| Api {
                            protocol: model.protocol,
                            default_model: default_model.clone(),
                            models: Vec::new(),
                        })
                        .models
                        .push(model);
                }
                let legacy: BTreeMap<String, Harness> =
                    toml::from_str(include_str!("../contrib/legacy-wrap.toml"))
                        .context("loading legacy harness profiles")?;
                for (name, harness) in legacy {
                    harnesses.entry(name).or_insert(harness);
                }
            }
            Models::Registry(registry) => {
                ensure!(!self.apis.is_empty(), "configure at least one [apis.NAME]");
                let ids: BTreeSet<_> = registry.iter().collect();
                ensure!(ids.len() == registry.len(), "duplicate model ID in models");
                ensure!(
                    self.codex_model.is_none() && self.claude_model.is_none(),
                    "set default_model in [apis.NAME]"
                );
                for (name, api) in self.apis {
                    let listen = api
                        .listen
                        .as_ref()
                        .or(self.listen.as_ref())
                        .with_context(|| format!("configure a listener for API {name}"))?;
                    let mut selected = BTreeSet::new();
                    let mut models = Vec::new();
                    for id in api.models.as_ref().unwrap_or(&registry) {
                        ensure!(ids.contains(id), "API {name} refers to unknown model {id}");
                        ensure!(selected.insert(id), "duplicate model ID {id} in API {name}");
                        models.push(Model {
                            id: id.clone(),
                            host: listen.host.clone(),
                            port: listen.port,
                            token_env: listen.token_env.clone(),
                            base_path: String::new(),
                            protocol: api.protocol,
                            catalog_path: api.catalog_path.clone(),
                        });
                    }
                    ensure!(!models.is_empty(), "API {name} has no models");
                    for prefix in api.compatibility_prefixes {
                        ensure!(
                            valid_path(&prefix),
                            "invalid compatibility prefix {prefix:?} for API {name}"
                        );
                        compatibility_routes.extend(models.iter().cloned().map(|mut model| {
                            model.base_path.clone_from(&prefix);
                            model
                        }));
                    }

                    apis.insert(
                        name,
                        Api {
                            protocol: api.protocol,
                            default_model: api.default_model,
                            models,
                        },
                    );
                }
            }
        }
        if let Some(name) = &self.default_api {
            ensure!(apis.contains_key(name), "unknown default API {name}");
        }
        let catalog_api = self
            .catalog_api
            .as_ref()
            .or(self.default_api.as_ref())
            .map(|name| {
                apis.get(name)
                    .map(|api| api.protocol)
                    .with_context(|| format!("unknown catalog API {name}"))
            })
            .transpose()?;
        for (name, harness) in &harnesses {
            if harness.program.trim().is_empty() || harness.adapters.is_empty() {
                bail!("harness {name} needs a program and at least one adapter");
            }
        }
        let models = apis
            .values()
            .flat_map(|api| api.models.iter().cloned())
            .chain(compatibility_routes)
            .collect();
        Ok(Config {
            response_timeout_secs: self.response_timeout_secs,
            mcp: self.mcp,
            default_api: self.default_api,
            catalog_api,
            apis,
            harnesses,
            models,
        })
    }
}

fn valid_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|segments| {
        segments.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
    })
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

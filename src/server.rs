use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    extract::Request,
    http::{HeaderValue, StatusCode},
    response::IntoResponse,
};
use rmcp::{ServiceExt, transport};
use tokio::{net::TcpListener, signal, sync::oneshot, task::JoinSet, time};
use tower::ServiceExt as _;

use crate::{
    bridge::Bridge,
    config::Config,
    http,
    mcp::{self, Mcp},
    wire::Protocol,
};

const RELOAD_INTERVAL: Duration = Duration::from_millis(500);

type Address = (String, u16);
type Routes = BTreeMap<Address, Router>;

#[derive(Default)]
struct ApiListener {
    models: BTreeMap<String, BTreeSet<Protocol>>,
    catalog_paths: BTreeSet<String>,
    token: Option<HeaderValue>,
}

struct McpListener {
    address: Address,
    token: Option<HeaderValue>,
    router: Router,
}

#[derive(Default)]
struct Server {
    bridge: Bridge,
    routes: Arc<RwLock<Routes>>,
    listeners: BTreeMap<Address, oneshot::Sender<()>>,
    mcp: Option<McpListener>,
    tasks: JoinSet<Result<()>>,
}

#[tokio::main]
pub(crate) async fn run(path: PathBuf, stdio: bool) -> Result<()> {
    let _instance = lock_instance()?;
    let mut server = Server::default();
    let mut applied = read(&path).await?;
    server.apply(Config::parse(&applied, &path)?, stdio).await?;

    let bridge = server.bridge.clone();
    let stdio_task = async {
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
    tokio::pin!(stdio_task);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    let mut interval = time::interval(RELOAD_INTERVAL);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut last_error = None;
    loop {
        tokio::select! {
            result = &mut shutdown => return result,
            result = &mut stdio_task => return result,
            result = server.tasks.join_next(), if !server.tasks.is_empty() => {
                result.context("missing listener task")?.context("HTTP listener task failed")??;
            }
            _ = interval.tick() => {
                match server.reload(&path, stdio, &mut applied).await {
                    Ok(true) => {
                        last_error = None;
                        eprintln!("p2mcp reloaded {}", path.display());
                    }
                    Ok(false) => last_error = None,
                    Err(error) => {
                        let message = format!("{error:#}");
                        if last_error.as_ref() != Some(&message) {
                            eprintln!("p2mcp kept previous configuration: {message}");
                            last_error = Some(message);
                        }
                    }
                }
            }
        }
    }
}

impl Server {
    async fn reload(&mut self, path: &Path, stdio: bool, applied: &mut String) -> Result<bool> {
        let source = read(path).await?;
        if source == *applied {
            return Ok(false);
        }
        self.apply(Config::parse(&source, path)?, stdio).await?;
        *applied = source;
        Ok(true)
    }

    async fn apply(&mut self, config: Config, stdio: bool) -> Result<()> {
        let timeout = config.validate(stdio)?;
        let mut groups = BTreeMap::<(Address, String), ApiListener>::new();
        for model in &config.models {
            let listener = model.listener();
            let token = listener.token()?;
            let group = groups
                .entry(((listener.host, listener.port), model.base_path.clone()))
                .or_insert_with(|| ApiListener {
                    models: BTreeMap::new(),
                    catalog_paths: BTreeSet::new(),
                    token: token.clone(),
                });
            ensure!(
                group.token == token,
                "models with the same listener and base_path must use the same API token"
            );
            group
                .models
                .entry(model.id.clone())
                .or_default()
                .insert(model.protocol);
            if let Some(path) = &model.catalog_path {
                group.catalog_paths.insert(path.clone());
            }
        }

        let mut routes = Routes::new();
        for ((address, prefix), group) in groups {
            let api = http::with_token(
                http::router(
                    self.bridge.clone(),
                    group.models,
                    group.catalog_paths,
                    config.catalog_api,
                    timeout,
                ),
                group.token,
            );
            let router = routes.entry(address).or_default();
            let current = std::mem::take(router);
            *router = if prefix.is_empty() {
                current.merge(api)
            } else {
                current.nest(&prefix, api)
            };
        }

        let mut mcp = None;
        if let Some(listener) = &config.mcp {
            let address = (listener.host.clone(), listener.port);
            let token = listener.token()?;
            let router = self
                .mcp
                .as_ref()
                .filter(|old| old.address == address && old.token == token)
                .map_or_else(
                    || {
                        http::with_token(
                            mcp::router(self.bridge.clone(), &listener.host),
                            token.clone(),
                        )
                    },
                    |old| old.router.clone(),
                );
            let route = routes.entry(address.clone()).or_default();
            *route = std::mem::take(route).merge(router.clone());
            mcp = Some(McpListener {
                address,
                token,
                router,
            });
        }

        // Reserve every new address before publishing the next configuration.
        let mut prepared = Vec::new();
        for address in routes
            .keys()
            .filter(|address| !self.listeners.contains_key(*address))
        {
            let listener = TcpListener::bind((address.0.as_str(), address.1))
                .await
                .with_context(|| format!("binding {} port {}", address.0, address.1))?;
            prepared.push((address.clone(), listener));
        }

        {
            let mut current = self.routes.write().expect("listener routes lock poisoned");
            self.bridge.configure(&config.models);
            self.listeners
                .retain(|address, _| routes.contains_key(address));
            *current = routes;
        }
        self.mcp = mcp;
        for (address, listener) in prepared {
            self.add_listener(address, listener);
        }
        Ok(())
    }

    fn add_listener(&mut self, address: Address, listener: TcpListener) {
        let (stop, stopping) = oneshot::channel();
        self.listeners.insert(address.clone(), stop);
        eprintln!("p2mcp listening on {} port {}", address.0, address.1);

        let routes = self.routes.clone();
        let dispatch = Router::new().fallback(move |request: Request| {
            let router = routes
                .read()
                .expect("listener routes lock poisoned")
                .get(&address)
                .cloned();
            async move {
                match router {
                    Some(router) => router.oneshot(request).await.into_response(),
                    None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                }
            }
        });
        self.tasks.spawn(async move {
            axum::serve(listener, dispatch)
                .with_graceful_shutdown(async {
                    let _ = stopping.await;
                })
                .await
                .context("serving HTTP")
        });
    }
}

async fn read(path: &Path) -> Result<String> {
    tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("reading {}", path.display()))
}

fn lock_instance() -> Result<File> {
    let directory = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".local/state")))
        .context("could not locate user state directory")?
        .join("p2mcp");
    fs::create_dir_all(&directory).with_context(|| format!("creating {}", directory.display()))?;
    let path = directory.join("server.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("p2mcp server already running for this user"),
        Err(error) => Err(error).with_context(|| format!("locking {}", path.display())),
    }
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

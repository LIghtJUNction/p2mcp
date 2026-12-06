use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::Ipv6Addr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use axum::http::Uri;
use toml_edit::{DocumentMut, Item, Table, TableLike, Value, value};
use uuid::Uuid;

const RESOURCE: &str = "/local/p2mcp";
const MOUNT: &str = "/p2mcp";
const TARGET: &str = "resource:/local/p2mcp";
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

pub(crate) fn user_path() -> Result<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".config")))
        .context("could not locate the SSMCP config directory; pass --ssmcp-config")?;
    Ok(base.join("ssmcp/config.toml"))
}

pub(crate) fn reset_config(path: &Path) -> Result<bool> {
    let example = include_str!("../p2mcp.example.toml");
    crate::config::Config::parse(example, path)?.validate(false)?;
    edit(path, |source| {
        Ok((source != example.as_bytes()).then(|| example.to_owned()))
    })
}

/// Add a local HTTP resource and a host mount without starting either service.
pub(crate) fn ssmcp(path: &Path, host: &str, url: &str, token_env: Option<&str>) -> Result<bool> {
    edit(path, |source| {
        updated(std::str::from_utf8(source)?, host, url, token_env)
    })
}

/// Register the wrapped Codex provider for later session resumes.
pub(crate) fn codex(
    path: &Path,
    base_url: &str,
    catalog_url: Option<&str>,
    token_env: Option<&str>,
) -> Result<bool> {
    edit(path, |source| {
        let mut document = std::str::from_utf8(source)?
            .parse::<DocumentMut>()
            .context("parsing Codex configuration")?;
        let providers = table(document.as_table_mut(), "model_providers")?;
        let provider = table(providers, "p2mcp")?;
        let mut changed = false;
        for (key, desired) in [
            ("name", Some(Value::from("p2mcp"))),
            ("base_url", Some(Value::from(base_url))),
            ("model_catalog_url", catalog_url.map(Value::from)),
            ("wire_api", Some(Value::from("responses"))),
            ("requires_openai_auth", Some(Value::from(false))),
            ("supports_websockets", Some(Value::from(false))),
            ("env_key", token_env.map(Value::from)),
        ] {
            let Some(mut desired) = desired else {
                changed |= provider.remove(key).is_some();
                continue;
            };
            if let Some(current) = provider.get(key).and_then(Item::as_value) {
                if current.as_str() == desired.as_str() && current.as_bool() == desired.as_bool() {
                    continue;
                }
                *desired.decor_mut() = current.decor().clone();
            }
            provider.insert(key, Item::Value(desired));
            changed = true;
        }
        if !changed {
            return Ok(None);
        }
        let contents = document.to_string();
        let _: toml::Value =
            toml::from_str(&contents).context("validating Codex configuration edit")?;
        Ok(Some(contents))
    })
    .with_context(|| format!("registering Codex provider in {}", path.display()))
}

fn edit(path: &Path, update: impl FnOnce(&[u8]) -> Result<Option<String>>) -> Result<bool> {
    let resolved;
    let path = if path.is_symlink() {
        resolved = path
            .canonicalize()
            .with_context(|| format!("resolving {}", path.display()))?;
        resolved.as_path()
    } else {
        path
    };
    let original = read(path)?;
    let Some(contents) = update(original.as_deref().unwrap_or_default())? else {
        return Ok(false);
    };
    save(path, original.as_deref(), contents.as_bytes())
}

fn updated(source: &str, host: &str, url: &str, token_env: Option<&str>) -> Result<Option<String>> {
    validate_target(host, url, token_env)?;
    let mut document = source
        .parse::<DocumentMut>()
        .context("parsing SSMCP configuration")?;
    let root = document.as_table();
    let resources = optional_table(root, "resources")?;
    let resource = resources.and_then(|resources| resources.get(RESOURCE));
    let add_resource = resource.is_none();
    let mut add_token = token_env.is_some();
    if let Some(resource) = resource {
        let resource = resource
            .as_table_like()
            .context("SSMCP resource /local/p2mcp must be a table")?;
        ensure!(
            resource.get("command").is_none(),
            "SSMCP resource /local/p2mcp already uses another transport"
        );
        for field in ["type", "transport"] {
            if let Some(kind) = resource.get(field) {
                ensure!(
                    matches!(kind.as_str(), Some("http" | "streamable-http")),
                    "SSMCP resource /local/p2mcp already uses another transport"
                );
            }
        }
        let mut found_url = false;
        for field in ["url", "httpUrl"] {
            if let Some(existing) = resource.get(field) {
                ensure!(
                    existing.as_str() == Some(url),
                    "SSMCP resource /local/p2mcp already has a different URL"
                );
                found_url = true;
            }
        }
        ensure!(
            found_url,
            "SSMCP resource /local/p2mcp already exists without an HTTP URL"
        );
        if let Some(expected) = token_env {
            ensure!(
                resource.get("bearer_token_file").is_none(),
                "SSMCP resource /local/p2mcp already uses bearer_token_file"
            );
            if let Some(existing) = resource.get("bearer_token_env_var") {
                ensure!(
                    existing.as_str() == Some(expected),
                    "SSMCP resource /local/p2mcp already uses another token environment variable"
                );
                add_token = false;
            }
        }
    }

    let shared = check_mounts(optional_table(root, "mounts")?, resources)?;
    let host_table = optional_table(root, "hosts")?
        .map(|hosts| optional_table(hosts, host))
        .transpose()?
        .flatten();
    let host_mounts = host_table
        .map(|host| optional_table(host, "mounts"))
        .transpose()?
        .flatten();
    let mounted = check_mounts(host_mounts, resources)? || shared;

    if !add_resource && !add_token && mounted {
        return Ok(None);
    }
    check_imports(root, add_resource, !mounted)?;

    if add_resource || add_token {
        let resources = table(document.as_table_mut(), "resources")?;
        let resource = table(resources, RESOURCE)?;
        if add_resource {
            resource.insert("url", value(url));
        }
        if add_token {
            resource.insert(
                "bearer_token_env_var",
                value(token_env.expect("checked token")),
            );
        }
    }
    if !mounted {
        let hosts = table(document.as_table_mut(), "hosts")?;
        let host = table(hosts, host)?;
        table(host, "mounts")?.insert(MOUNT, value(TARGET));
    }
    let contents = document.to_string();
    ensure!(
        contents.len() as u64 <= MAX_CONFIG_BYTES,
        "SSMCP configuration exceeds 1 MiB"
    );
    let _: toml::Value =
        toml::from_str(&contents).context("validating SSMCP configuration edit")?;
    Ok(Some(contents))
}

fn optional_table<'a>(parent: &'a dyn TableLike, name: &str) -> Result<Option<&'a dyn TableLike>> {
    parent
        .get(name)
        .map(|item| {
            item.as_table_like()
                .with_context(|| format!("SSMCP {name:?} must be a TOML table"))
        })
        .transpose()
}

fn table<'a>(parent: &'a mut dyn TableLike, name: &str) -> Result<&'a mut dyn TableLike> {
    if !parent.contains_key(name) {
        let mut child = Table::new();
        child.set_implicit(true);
        parent.insert(name, Item::Table(child));
    }
    parent
        .get_mut(name)
        .expect("table entry exists")
        .as_table_like_mut()
        .with_context(|| format!("{name:?} must be a TOML table"))
}

fn canonical_mount(path: &str) -> &str {
    path.strip_suffix('/')
        .filter(|path| path.len() > 1)
        .unwrap_or(path)
}

fn check_mounts(mounts: Option<&dyn TableLike>, resources: Option<&dyn TableLike>) -> Result<bool> {
    let mut mounted = false;
    if let Some(mounts) = mounts {
        for (path, item) in mounts.iter() {
            let path = canonical_mount(path);
            if path == MOUNT {
                ensure!(
                    item.as_str() == Some(TARGET),
                    "SSMCP mount /p2mcp already points to another resource"
                );
                mounted = true;
            } else if path == "/" {
                let reference = item
                    .as_str()
                    .context("SSMCP mount targets must be strings")?;
                let resource_name = reference.strip_prefix("resource:").unwrap_or(reference);
                let kind = resources
                    .and_then(|resources| resources.get(resource_name))
                    .and_then(Item::as_table_like)
                    .and_then(|resource| resource.get("type"))
                    .and_then(Item::as_str);
                ensure!(
                    !reference.starts_with("file:")
                        && !reference.starts_with("dir:")
                        && !matches!(kind, Some("file" | "directory")),
                    "SSMCP native mount / already owns /p2mcp"
                );
            }
        }
    }
    Ok(mounted)
}

fn check_imports(root: &dyn TableLike, add_resource: bool, add_mount: bool) -> Result<()> {
    let Some(imports) = root.get("imports") else {
        return Ok(());
    };
    // Imported names come from other files. Do not shadow a possibly occupied namespace.
    let imports: Vec<&dyn TableLike> = if let Some(tables) = imports.as_array_of_tables() {
        tables.iter().map(|table| table as &dyn TableLike).collect()
    } else if let Some(values) = imports.as_array() {
        values
            .iter()
            .map(|item| {
                item.as_inline_table()
                    .map(|table| table as &dyn TableLike)
                    .context("SSMCP imports must contain tables")
            })
            .collect::<Result<_>>()?
    } else {
        bail!("SSMCP imports must be an array of tables");
    };
    for import in imports {
        let prefix = import
            .get("prefix")
            .and_then(Item::as_str)
            .context("SSMCP imports need a prefix")?;
        let prefix = prefix.trim_end_matches('/');
        let inside = |path: &str| {
            path.strip_prefix(prefix)
                .is_some_and(|remaining| remaining.starts_with('/'))
        };
        ensure!(
            !add_resource || !inside(RESOURCE),
            "SSMCP import namespace may already provide /local/p2mcp; define that resource explicitly first"
        );
        ensure!(
            !add_mount
                || import.get("mount").and_then(Item::as_bool) != Some(true)
                || !inside(MOUNT),
            "SSMCP automatic import may already mount /p2mcp; resolve that mount before installing"
        );
    }
    Ok(())
}

fn validate_target(host: &str, url: &str, token_env: Option<&str>) -> Result<()> {
    let valid_name = |name: &str| {
        name.as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    };
    let valid_host = host.split_once('@').is_some_and(|(username, address)| {
        let ipv6 = address
            .strip_prefix('[')
            .and_then(|address| address.strip_suffix(']'))
            .is_some_and(|address| address.parse::<Ipv6Addr>().is_ok());
        valid_name(username) && (valid_name(address) || ipv6)
    });
    ensure!(
        valid_host,
        "SSMCP host must be user@hostname or user@[IPv6]"
    );
    let uri: Uri = url.parse().context("invalid p2mcp MCP URL")?;
    ensure!(
        !url.contains('#')
            && uri.scheme_str() == Some("http")
            && uri.query().is_none()
            && uri.path() == "/mcp"
            && uri.authority().is_some_and(|authority| {
                !authority.as_str().contains('@')
                    && matches!(authority.host(), "127.0.0.1" | "[::1]" | "localhost")
                    && authority.port_u16().is_some_and(|port| port != 0)
            }),
        "SSMCP needs a loopback HTTP MCP listener with a nonzero port and path /mcp"
    );
    if let Some(name) = token_env {
        ensure!(
            !name.is_empty()
                && !name
                    .chars()
                    .any(|character| character.is_whitespace() || matches!(character, '\0' | '=')),
            "invalid token environment variable name"
        );
    }
    Ok(())
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !path.is_symlink() => {
            return Ok(None);
        }
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let mut source = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut source)
        .with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        source.len() as u64 <= MAX_CONFIG_BYTES,
        "{} exceeds 1 MiB",
        path.display()
    );
    Ok(Some(source))
}

fn save(path: &Path, original: Option<&[u8]>, contents: &[u8]) -> Result<bool> {
    ensure!(
        contents.len() as u64 <= MAX_CONFIG_BYTES,
        "{} exceeds 1 MiB",
        path.display()
    );
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(directory).with_context(|| format!("creating {}", directory.display()))?;
    let mut lock_options = OpenOptions::new();
    lock_options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options.mode(0o600);
    }
    let lock = lock_options.open(path.with_extension("toml.lock"))?;
    lock.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    let current = read(path)?;
    if current.as_deref() == Some(contents) {
        return Ok(false);
    }
    ensure!(
        current.as_deref() == original,
        "{} changed while configuring; run the command again",
        path.display()
    );
    let permissions = if original.is_some() {
        Some(fs::metadata(path)?.permissions())
    } else {
        None
    };
    let temporary = directory.join(format!(".p2mcp-install-{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| -> Result<()> {
        let mut file = options.open(&temporary)?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.with_context(|| format!("saving {}", path.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "lightjunction@ssmcp.lmm.best";
    const URL: &str = "http://127.0.0.1:7330/mcp";

    fn install(source: &str) -> Result<Option<String>> {
        updated(source, HOST, URL, None)
    }

    fn parse(source: &str) -> toml::Value {
        toml::from_str(source).unwrap()
    }

    #[test]
    fn codex_refreshes_only_provider_fields_and_references_token_by_name() {
        let directory = Directory::new();
        let path = directory.0.join("nested/config.toml");
        let catalog = "http://127.0.0.1:7330/bridge/v1/codex/models";
        assert!(
            codex(
                &path,
                "http://127.0.0.1:7330/bridge/v1",
                Some(catalog),
                Some("MY_TOKEN")
            )
            .unwrap()
        );
        let mut source = fs::read_to_string(&path).unwrap();
        assert_eq!(
            parse(&source)["model_providers"]["p2mcp"]["env_key"].as_str(),
            Some("MY_TOKEN")
        );
        source.push_str("request_max_retries = 2 # keep this setting\n");
        fs::write(&path, source).unwrap();
        let refreshed_url = "http://127.0.0.1:7440/v1";
        assert!(codex(&path, refreshed_url, None, None).unwrap());
        let source = fs::read_to_string(&path).unwrap();
        let config = parse(&source);
        let provider = &config["model_providers"]["p2mcp"];
        assert_eq!(provider["base_url"].as_str(), Some(refreshed_url));
        assert!(provider.get("env_key").is_none());
        assert!(provider.get("model_catalog_url").is_none());
        assert!(source.contains("request_max_retries = 2 # keep this setting"));
        assert!(!codex(&path, refreshed_url, None, None).unwrap());
    }

    #[test]
    fn codex_rejects_invalid_configuration_without_replacing_it() {
        let directory = Directory::new();
        let path = directory.0.join("config.toml");
        for original in ["model_providers = [", "model_providers = { p2mcp = 42 }"] {
            fs::write(&path, original).unwrap();
            assert!(codex(&path, URL, None, None).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn adds_host_mount_and_preserves_existing_configuration() {
        let source = "# user configuration\n[background]\ntarget = 'dev' # keep alias\n\n[mounts]\n'/bash' = '!bash' # keep shell\n'/$$skills' = '~/.agents/skills'\n\n[hosts.\"lightjunction@ssmcp.lmm.best\"]\nalias = 'dev'\n\n[hosts.\"other@example.com\".mounts]\n'/p2mcp' = 'resource:/other'\n";
        let output = install(source).unwrap().unwrap();
        let config = parse(&output);
        assert_eq!(config["resources"][RESOURCE]["url"].as_str(), Some(URL));
        assert_eq!(
            config["hosts"][HOST]["mounts"][MOUNT].as_str(),
            Some(TARGET)
        );
        assert_eq!(config["mounts"]["/bash"].as_str(), Some("!bash"));
        assert_eq!(
            config["hosts"]["other@example.com"]["mounts"][MOUNT].as_str(),
            Some("resource:/other")
        );
        assert!(output.contains("# user configuration"));
        assert!(output.contains("target = 'dev' # keep alias"));
        assert!(output.contains("'/bash' = '!bash' # keep shell"));
        assert!(install(&output).unwrap().is_none());
    }

    #[test]
    fn existing_install_is_byte_preserving() {
        let source = "# keep every byte\n[resources.\"/local/p2mcp\"]\nurl='http://127.0.0.1:7330/mcp' # custom style\n\n[hosts.\"lightjunction@ssmcp.lmm.best\".mounts]\n'/p2mcp'='resource:/local/p2mcp'\n";
        assert!(install(source).unwrap().is_none());
    }

    #[test]
    fn preserves_inline_tables_and_resource_headers() {
        let source = "resources = { '/local/p2mcp' = { url = 'http://127.0.0.1:7330/mcp', headers = { 'X-Client' = 'mine' } } }\nhosts = { 'lightjunction@ssmcp.lmm.best' = { mounts = { '/bash' = '!bash' } } }\n";
        let output = install(source).unwrap().unwrap();
        let config = parse(&output);
        assert_eq!(
            config["resources"][RESOURCE]["headers"]["X-Client"].as_str(),
            Some("mine")
        );
        assert_eq!(
            config["hosts"][HOST]["mounts"][MOUNT].as_str(),
            Some(TARGET)
        );
        assert!(install(&output).unwrap().is_none());
        let empty_inline = install("imports = []\nresources = {}\nhosts = {}\n")
            .unwrap()
            .unwrap();
        let config = parse(&empty_inline);
        assert_eq!(config["resources"][RESOURCE]["url"].as_str(), Some(URL));
        assert_eq!(
            config["hosts"][HOST]["mounts"][MOUNT].as_str(),
            Some(TARGET)
        );
        assert!(install(&empty_inline).unwrap().is_none());
    }

    #[test]
    fn rejects_resource_and_mount_conflicts() {
        for source in [
            "[resources.\"/local/p2mcp\"]\nurl = 'http://127.0.0.1:9999/mcp'\n",
            "[resources.\"/local/p2mcp\"]\ncommand = 'other-server'\n",
            "[resources.\"/local/p2mcp\"]\ntype = 'directory'\npath = '/tmp'\n",
            "[mounts]\n'/p2mcp' = '!other'\n",
            "[hosts.\"lightjunction@ssmcp.lmm.best\".mounts]\n'/p2mcp/' = 'resource:/other'\n",
            "[mounts]\n'/' = 'dir:/tmp'\n",
        ] {
            assert!(install(source).is_err(), "{source}");
        }
    }

    #[test]
    fn reuses_matching_shared_or_trailing_slash_mounts() {
        for section in ["mounts", "hosts.\"lightjunction@ssmcp.lmm.best\".mounts"] {
            let source = format!("[{section}]\n'/p2mcp/' = '{TARGET}'\n");
            let output = install(&source).unwrap().unwrap();
            assert_eq!(output.matches("resource:/local/p2mcp").count(), 1);
            assert!(install(&output).unwrap().is_none());
        }
    }

    #[test]
    fn token_is_an_environment_reference_and_conflicts_are_rejected() {
        let source = install("").unwrap().unwrap();
        let output = updated(&source, HOST, URL, Some("P2MCP_MCP_TOKEN"))
            .unwrap()
            .unwrap();
        assert_eq!(
            parse(&output)["resources"][RESOURCE]["bearer_token_env_var"].as_str(),
            Some("P2MCP_MCP_TOKEN")
        );
        assert!(
            updated(&output, HOST, URL, Some("P2MCP_MCP_TOKEN"))
                .unwrap()
                .is_none()
        );
        assert!(updated(&output, HOST, URL, Some("OTHER_TOKEN")).is_err());
        assert!(install(&output).unwrap().is_none());
    }

    #[test]
    fn rejects_invalid_input_and_overlapping_import_namespaces() {
        for source in [
            "broken = [",
            "hosts = []",
            "resources = 'wrong'",
            "[[imports]]\npath = 'client.toml'\nprefix = '/local'\n",
        ] {
            assert!(install(source).is_err(), "{source}");
        }
        assert!(updated("", "not-a-destination", URL, None).is_err());
        assert!(updated("", HOST, "http://example.com:7330/mcp", None).is_err());
        assert!(updated("", HOST, "http://127.0.0.1:0/mcp", None).is_err());
        assert!(updated("", HOST, "http://127.0.0.1:7330/mcp?token=secret", None).is_err());
        assert!(updated("", HOST, URL, Some("BAD=NAME")).is_err());
        assert!(updated("", "user@[::1]", "http://[::1]:7330/mcp", None).is_ok());
    }

    struct Directory(PathBuf);

    impl Directory {
        fn new() -> Self {
            let path = env::temp_dir().join(format!("p2mcp-install-test-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn writes_once_to_a_custom_path() {
        let directory = Directory::new();
        let path = directory.0.join("nested/custom.toml");
        assert!(ssmcp(&path, HOST, URL, None).unwrap());
        let contents = fs::read_to_string(&path).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(!ssmcp(&path, HOST, URL, None).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    }

    #[test]
    fn failed_install_and_concurrent_edit_preserve_the_original_file() {
        let directory = Directory::new();
        let path = directory.0.join("config.toml");
        let source = "# belongs to the user\n[mounts]\n'/p2mcp' = '!other'\n";
        fs::write(&path, source).unwrap();
        assert!(ssmcp(&path, HOST, URL, None).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        assert!(save(&path, Some(b"# stale configuration"), b"# replacement").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    }

    #[cfg(unix)]
    #[test]
    fn preserves_symlink_and_file_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let directory = Directory::new();
        let target = directory.0.join("actual.toml");
        let path = directory.0.join("config.toml");
        fs::write(&target, "# shared configuration\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&target, &path).unwrap();
        assert!(ssmcp(&path, HOST, URL, None).unwrap());
        assert!(path.is_symlink());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(!ssmcp(&path, HOST, URL, None).unwrap());
    }
}

//! Loads and validates process-level server configuration.
use std::{
    env,
    ffi::OsStr,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use sqlx::sqlite::SqliteConnectOptions;

use crate::{Error, Result};

const DATA_DIR_NAME: &str = ".cursor-byok";
const DATABASE_FILE_NAME: &str = "cursor-byok.db";
const DEFAULT_PROVIDER_REQUEST_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:3000";
pub const DATA_DIR_ENV: &str = "CURSOR_BYOK_DATA_DIR";

/// Resolves the configured instance root without touching the filesystem.
///
/// Validation-only callers (the offline CLI) must use this instead of
/// [`managed_data_dir`], so a rejected configuration creates no root, lock, or cache.
pub fn managed_data_dir_path() -> Result<PathBuf> {
    let configured = env::var_os(DATA_DIR_ENV);
    let home_dir = dirs::home_dir();
    resolve_managed_data_dir(configured.as_deref(), home_dir.as_deref())
}

/// Ensures the configured instance root exists with private permissions.
/// Server startup owns instance creation; validation-only callers use the path form.
pub fn managed_data_dir() -> Result<PathBuf> {
    let data_dir = managed_data_dir_path()?;
    fs::create_dir_all(&data_dir)?;
    #[cfg(unix)]
    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700))?;
    Ok(data_dir)
}

/// The desktop instance database file inside the managed data root.
pub fn managed_database_path() -> Result<PathBuf> {
    Ok(managed_data_dir_path()?.join(DATABASE_FILE_NAME))
}

fn resolve_managed_data_dir(
    configured: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(configured) = configured {
        let data_dir = PathBuf::from(configured);
        if !data_dir.is_absolute() {
            return Err(Error::Config(format!(
                "{DATA_DIR_ENV} must be an absolute path"
            )));
        }
        return Ok(data_dir);
    }

    let home_dir =
        home_dir.ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    Ok(home_dir.join(DATA_DIR_NAME))
}

/// 每个进程只有一个实例数据根（`managed_data_dir`）。数据库必须是它的直接子文件。
/// 路径复用 lease 的解析能力：相对路径接 CWD、symlink 解析到最终目标、拒绝硬链接；
/// 比较真实目录而不是字符串前缀。
pub fn validate_database_in_root(database_url: &str, instance_root: &Path) -> Result<()> {
    resolve_database_url_in_root(database_url, instance_root).map(|_| ())
}

/// One database identity resolved from CLI path semantics: `url` is parsed by
/// SQLx for `Store::connect`, `path` is the canonical file passed to
/// `DatabaseLease`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDatabase {
    pub url: String,
    pub path: PathBuf,
    pub instance_root: PathBuf,
}

/// Resolves a CLI filesystem path into one canonical database identity.
///
/// Query, percent, fragment, URI, and in-memory forms are rejected before any
/// lease or database file exists; the returned URL is re-parsed with SQLx and
/// must resolve to the same canonical path.
pub fn resolve_path_database_in_root(
    database_path: &Path,
    instance_root: &Path,
) -> Result<ResolvedDatabase> {
    let text = database_path_text(database_path)?;
    let candidate_url = format!("sqlite://{text}");
    let (path, instance_root) = resolve_database_url_in_root(&candidate_url, instance_root)?;
    let canonical_text = path.to_str().ok_or_else(|| {
        Error::Config(format!(
            "resolved database path {} is not valid UTF-8; refusing to construct a SQLite URL",
            path.display()
        ))
    })?;
    if canonical_text
        .chars()
        .any(|ch| matches!(ch, '?' | '%' | '#'))
    {
        return Err(Error::Config(format!(
            "resolved database path {} contains SQLite URL syntax ('?', '%', or '#'); refusing to build an ambiguous database URL",
            path.display()
        )));
    }
    let url = format!("sqlite://{canonical_text}");
    let (reparsed, _) = resolve_database_url_in_root(&url, &instance_root)?;
    if reparsed != path {
        return Err(Error::Config(format!(
            "database identity changed while building its URL: {} vs {}",
            path.display(),
            reparsed.display()
        )));
    }
    Ok(ResolvedDatabase {
        url,
        path,
        instance_root,
    })
}

fn database_path_text(path: &Path) -> Result<&str> {
    let text = path.to_str().ok_or_else(|| {
        Error::Config(format!(
            "database path {} is not valid UTF-8; pass a UTF-8 filesystem path",
            path.display()
        ))
    })?;
    if text.is_empty() {
        return Err(Error::Config(
            "database path is empty; pass a filesystem path inside the instance data root".into(),
        ));
    }
    if text == ":memory:" || text.starts_with("file:") || text.starts_with("sqlite:") {
        return Err(Error::Config(format!(
            "database argument {text:?} is a SQLite URL or in-memory name; pass a filesystem path inside the instance data root"
        )));
    }
    if text.chars().any(|ch| matches!(ch, '?' | '%' | '#')) {
        return Err(Error::Config(format!(
            "database path {text:?} contains SQLite URL syntax ('?', '%', or '#'); pass a plain filesystem path, not a query/percent/fragment alias"
        )));
    }
    Ok(text)
}

fn resolve_database_url_in_root(
    database_url: &str,
    instance_root: &Path,
) -> Result<(PathBuf, PathBuf)> {
    if crate::lease::is_in_memory(database_url) {
        return Err(Error::Config(
            "database must be a file inside the Cursor BYOK data directory; in-memory SQLite has no instance root"
                .into(),
        ));
    }
    let options = SqliteConnectOptions::from_str(database_url)
        .map_err(|error| Error::Config(format!("invalid database URL: {error}")))?;
    let filename = options.get_filename();
    if filename == Path::new(":memory:") || filename.to_string_lossy().starts_with("file:") {
        return Err(Error::Config(
            "database must be a file inside the Cursor BYOK data directory; SQLite in-memory and URI database names have no instance root"
                .into(),
        ));
    }
    let database = crate::lease::resolve_database_path(filename)?;
    let parent = database.parent().ok_or_else(|| {
        Error::Config(format!(
            "database {} has no parent directory",
            database.display()
        ))
    })?;
    let instance_root = fs::canonicalize(instance_root).map_err(|error| {
        Error::Config(format!(
            "cannot resolve the Cursor BYOK data directory {}: {error}",
            instance_root.display()
        ))
    })?;
    if parent != instance_root {
        return Err(Error::Config(format!(
            "database {} must be a direct child of the Cursor BYOK data directory {}; one instance has one root for its cache, rules and control reset",
            database.display(),
            instance_root.display()
        )));
    }
    Ok((database, instance_root))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
}

#[derive(Clone)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub request_url: String,
    pub api_key: String,
    pub custom_headers: reqwest::header::HeaderMap,
    pub max_output_tokens: Option<u64>,
}

#[derive(Clone)]
pub struct Config {
    pub listen_addr: SocketAddr,
    pub database_url: String,
    pub provider_request_timeout: Duration,
    pub provider_stream_idle_timeout: Duration,
    pub console: Option<ConsoleSource>,
    pub use_persisted_ports: bool,
    /// CURSOR_ACCESS_TOKEN 设置的访问令牌;未设置时由控制层生成并持久化。
    pub access_token: Option<String>,
    /// 面向用户的应用版本;桌面壳会覆盖为自身版本,用于插件 minAppVersion 门控。
    pub app_version: String,
}

#[derive(Clone)]
pub enum ConsoleSource {
    Directory(PathBuf),
    Proxy(url::Url),
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let (listen_addr, use_persisted_ports) =
            listen_configuration(env::var_os("CURSOR_LISTEN_ADDR").as_deref())?;
        let access_token = env::var("CURSOR_ACCESS_TOKEN").ok();
        let request_timeout = match env::var("CURSOR_PROVIDER_TIMEOUT_SECONDS") {
            Ok(value) => Duration::from_secs(value.parse().map_err(|error| {
                Error::Config(format!("invalid CURSOR_PROVIDER_TIMEOUT_SECONDS: {error}"))
            })?),
            Err(env::VarError::NotPresent) => DEFAULT_PROVIDER_REQUEST_TIMEOUT,
            Err(error) => {
                return Err(Error::Config(format!(
                    "invalid CURSOR_PROVIDER_TIMEOUT_SECONDS: {error}"
                )))
            }
        };
        let console_dir = env::var_os("CURSOR_CONSOLE_DIR").map(PathBuf::from);
        let console_proxy = env::var("CURSOR_CONSOLE_PROXY")
            .ok()
            .map(|value| {
                value.parse().map_err(|error| {
                    Error::Config(format!("invalid CURSOR_CONSOLE_PROXY: {error}"))
                })
            })
            .transpose()?;
        let console = match (console_dir, console_proxy) {
            (Some(_), Some(_)) => {
                return Err(Error::Config(
                    "CURSOR_CONSOLE_DIR and CURSOR_CONSOLE_PROXY cannot both be set".into(),
                ))
            }
            (Some(directory), None) => Some(ConsoleSource::Directory(directory)),
            (None, Some(proxy)) => Some(ConsoleSource::Proxy(proxy)),
            (None, None) => None,
        };
        Ok(Self {
            listen_addr,
            database_url: database_url_from_env()?,
            provider_request_timeout: request_timeout,
            provider_stream_idle_timeout: DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT,
            console,
            use_persisted_ports,
            access_token,
            app_version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    pub fn desktop() -> Result<Self> {
        Ok(Self {
            listen_addr: "127.0.0.1:0"
                .parse()
                .expect("desktop listen address is static"),
            database_url: default_database_url()?,
            provider_request_timeout: DEFAULT_PROVIDER_REQUEST_TIMEOUT,
            provider_stream_idle_timeout: DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT,
            console: None,
            use_persisted_ports: true,
            access_token: None,
            app_version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    /// Applies the saved service port when this process may choose it. A standalone
    /// server honors `/settings/ports` unless `CURSOR_LISTEN_ADDR` was explicit;
    /// the desktop always uses the saved port. Binding never writes it back.
    pub fn apply_persisted_service_port(&mut self, service_port: u16) {
        if self.use_persisted_ports && service_port != 0 {
            self.listen_addr.set_port(service_port);
        }
    }

    /// The service port fixed by an explicit `CURSOR_LISTEN_ADDR`; desktop and
    /// default standalone configs leave the port to binding.
    pub fn fixed_service_port(&self) -> Option<u16> {
        (!self.use_persisted_ports).then_some(self.listen_addr.port())
    }

    /// Root of the extracted local-loop module (`bridge/` + `generated/`).
    ///
    /// The desktop shell injects its packaged resource before first use; this
    /// server-side boundary never selects an alternate loop or runtime.
    pub fn local_loop_assets(&self) -> PathBuf {
        crate::local_loop::assets_dir()
    }

    /// Startup error for a service listener that cannot bind. The message names the
    /// failed port and where to change it; there is no random-port fallback.
    pub fn service_bind_error(&self, error: impl std::fmt::Display) -> Error {
        let address = self.listen_addr;
        if address.port() == 0 {
            return Error::Config(format!(
                "cannot bind the service listener on {address} (port 0 asks the OS to choose a free port): {error}"
            ));
        }
        let guidance = if self.use_persisted_ports {
            "change the saved service_port in Settings -> Ports (/settings/ports, network_ports.service_port) or stop the process using it; a standalone server can instead start with CURSOR_LISTEN_ADDR set to a free port"
        } else {
            "change CURSOR_LISTEN_ADDR to a free port or stop the process using it"
        };
        Error::Config(format!(
            "cannot bind service port {} on {address}: {error}; {guidance}, then restart. The server does not fall back to a random port.",
            address.port()
        ))
    }
}

/// Explicit `CURSOR_LISTEN_ADDR` wins over the saved service port; otherwise
/// the saved port is applied by `App::new`. Binding never persists the actual port.
fn listen_configuration(configured: Option<&OsStr>) -> Result<(SocketAddr, bool)> {
    match configured {
        Some(value) => {
            let value = value.to_str().ok_or_else(|| {
                Error::Config("invalid CURSOR_LISTEN_ADDR: not valid UTF-8".into())
            })?;
            let address: SocketAddr = value
                .parse()
                .map_err(|error| Error::Config(format!("invalid CURSOR_LISTEN_ADDR: {error}")))?;
            if address.port() == 0 {
                return Err(Error::Config(
                    "invalid CURSOR_LISTEN_ADDR: port 0 is not allowed; omit CURSOR_LISTEN_ADDR to use the saved service port".into(),
                ));
            }
            Ok((address, false))
        }
        None => Ok((
            DEFAULT_LISTEN_ADDR.parse().expect("static default address"),
            true,
        )),
    }
}

fn database_url_from_env() -> Result<String> {
    match env::var("CURSOR_DATABASE_URL") {
        Ok(database_url) => Ok(database_url),
        Err(env::VarError::NotPresent) => default_database_url(),
        Err(error) => Err(Error::Config(format!(
            "invalid CURSOR_DATABASE_URL: {error}"
        ))),
    }
}

fn default_database_url() -> Result<String> {
    let data_dir = managed_data_dir()?;
    database_url_for_dir(&data_dir)
}

fn database_url_for_dir(data_dir: &std::path::Path) -> Result<String> {
    let database_path = data_dir.join(DATABASE_FILE_NAME);
    let database_path = database_path
        .to_str()
        .ok_or_else(|| Error::Config("database path is not valid UTF-8".into()))?;
    Ok(format!("sqlite://{database_path}"))
}

#[cfg(test)]
#[path = "tests/unit/config.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/unit/config_ports.rs"]
mod port_tests;

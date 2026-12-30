use std::{
    ffi::OsString,
    process::ExitCode,
    sync::{Arc, Mutex},
};

use axum::{
    extract::{Extension, Json},
    http::StatusCode,
    routing::post,
    Router,
};
use tauri::{
    path::BaseDirectory, webview::Color, AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use tauri_plugin_opener::OpenerExt;
use tokio_util::sync::CancellationToken;

#[cfg(dev)]
use cursor_server::config::ConsoleSource;
use cursor_server::{
    local_app::CursorHarness,
    store::{StorageResetResult, StorageResetStatus, Store},
    App, Config, Result,
};

#[cfg(not(dev))]
use crate::frontend;
use crate::startup::{self, StartupDiagnostics};
use crate::tray;

pub(crate) const MAIN_WINDOW_LABEL: &str = "main";
const AUTOSTART_ARG: &str = "--autostart";

#[path = "desktop_exit.rs"]
mod exit;
use exit::DesktopExit;

#[cfg(test)]
#[path = "tests/desktop_security.rs"]
mod security_tests;

struct DesktopRuntime {
    shutdown: CancellationToken,
    server: Mutex<Option<tokio::task::JoinHandle<Result<()>>>>,
    cleanup: Mutex<Option<tokio::task::JoinHandle<()>>>,
    exit: Arc<Mutex<DesktopExit>>,
}

fn begin_exit(app: &AppHandle, code: i32) {
    let runtime = app.state::<DesktopRuntime>();
    if !runtime
        .exit
        .lock()
        .expect("exit lock poisoned")
        .request(code)
    {
        return;
    }
    let server = runtime
        .server
        .lock()
        .expect("server lock poisoned")
        .take()
        .expect("the first exit request owns the server task");
    let shutdown = runtime.shutdown.clone();
    let exit = runtime.exit.clone();
    let app = app.clone();
    let mut cleanup_slot = runtime.cleanup.lock().expect("cleanup lock poisoned");
    let cleanup = tauri::async_runtime::handle().inner().spawn(async move {
        let result = cursor_server::app::shutdown_process(server, shutdown).await;
        if let Err(error) = &result {
            tracing::error!(%error, "desktop process cleanup failed");
        }
        exit.lock()
            .expect("exit lock poisoned")
            .complete(result.is_err());
        // Only stop the event loop here. `run` owns the OS exit status once
        // cleanup completes.
        let event_loop = app.clone();
        // If the loop has already ended, scheduling fails without AppHandle's
        // request_exit fallback calling process::exit(0) and losing our status.
        let _ = app.run_on_main_thread(move || event_loop.exit(0));
    });
    *cleanup_slot = Some(cleanup);
}

#[tauri::command]
fn open_terminal_with_command(command: String) -> tauri::Result<()> {
    crate::terminal::open(&command)
}

#[tauri::command]
fn pick_plugin_directory(window: WebviewWindow, title: String) -> Option<String> {
    // rfd 在 macOS、Windows 和 Linux 上分别打开 NSOpenPanel、IFileDialog 和 portal/GTK。
    // 对话框和随后的复制发生在同一个进程里，macOS 对所选目录的授权因此仍然有效。
    rfd::FileDialog::new()
        .set_title(title)
        .set_parent(&window)
        .pick_folder()
        .map(|path| path.to_string_lossy().into_owned())
}

#[derive(serde::Deserialize)]
struct OpenExternalUrlRequest {
    url: String,
}

fn validate_external_url(url: &str) -> std::result::Result<url::Url, String> {
    let parsed = url::Url::parse(url).map_err(|error| format!("invalid URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("only absolute HTTP and HTTPS URLs are allowed".into());
    }
    Ok(parsed)
}

fn open_external_url(app: &AppHandle, url: &str) -> std::result::Result<(), String> {
    let parsed = validate_external_url(url)?;

    app.opener()
        .open_url(parsed.as_str(), None::<&str>)
        .map_err(|error| format!("failed to open URL: {error}"))
}

async fn open_external_url_handler(
    Extension(app): Extension<AppHandle>,
    Json(request): Json<OpenExternalUrlRequest>,
) -> std::result::Result<StatusCode, (StatusCode, String)> {
    open_external_url(&app, &request.url)
        .map(|_| StatusCode::NO_CONTENT)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenAuthorizationRequest {
    #[serde(default)]
    url: String,
    authorization_hosts: Vec<String>,
    action: Option<String>,
}

fn oauth_host_allowed(url: &url::Url, hosts: &[String]) -> bool {
    if url.scheme() == "http" && url.host_str() == Some("127.0.0.1") {
        return true;
    }
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    hosts.iter().any(|allowed| {
        let allowed = allowed.trim().trim_end_matches('.').to_ascii_lowercase();
        !allowed.is_empty()
            && (host.eq_ignore_ascii_case(&allowed)
                || host
                    .to_ascii_lowercase()
                    .strip_suffix(&format!(".{allowed}"))
                    .is_some())
    })
}

enum AuthorizationAction {
    Close,
    Open(url::Url),
}

fn parse_authorization_action(
    request: &OpenAuthorizationRequest,
) -> std::result::Result<AuthorizationAction, String> {
    if request.action.as_deref() == Some("close") {
        return Ok(AuthorizationAction::Close);
    }
    let url = url::Url::parse(&request.url).map_err(|error| format!("invalid URL: {error}"))?;
    Ok(AuthorizationAction::Open(url))
}

fn open_authorization_window(
    app: &AppHandle,
    request: OpenAuthorizationRequest,
) -> std::result::Result<(), String> {
    const LABEL: &str = "plugin-oauth";
    let url = match parse_authorization_action(&request)? {
        AuthorizationAction::Close => {
            if let Some(window) = app.get_webview_window(LABEL) {
                window.close().map_err(|error| error.to_string())?;
            }
            return Ok(());
        }
        AuthorizationAction::Open(url) => url,
    };
    if request.authorization_hosts.is_empty() {
        return open_external_url(app, url.as_str());
    }
    if !oauth_host_allowed(&url, &request.authorization_hosts) {
        return Err("authorization host is not allowed".into());
    }
    if let Some(window) = app.get_webview_window(LABEL) {
        if url.scheme() == "http" && url.host_str() == Some("127.0.0.1") {
            open_external_url(app, url.as_str()).map_err(|error| error.to_string())?;
            window.close().map_err(|error| error.to_string())?;
        } else if oauth_host_allowed(&url, &request.authorization_hosts) {
            window.navigate(url).map_err(|error| error.to_string())?;
            window.show().map_err(|error| error.to_string())?;
            window.set_focus().map_err(|error| error.to_string())?;
        } else {
            open_external_url(app, url.as_str()).map_err(|error| error.to_string())?;
            window.close().map_err(|error| error.to_string())?;
        }
        return Ok(());
    }
    let hosts = request.authorization_hosts;
    let navigation_app = app.clone();
    WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(url))
        .title("Trae 登录")
        .inner_size(1_080.0, 820.0)
        .min_inner_size(420.0, 600.0)
        .center()
        .on_navigation(move |url| {
            if url.scheme() == "http" && url.host_str() == Some("127.0.0.1") {
                if let Err(error) = open_external_url(&navigation_app, url.as_str()) {
                    tracing::error!(%error, "failed to hand OAuth callback to the browser");
                }
                if let Some(window) = navigation_app.get_webview_window(LABEL) {
                    let _ = window.close();
                }
                return false;
            }
            if !oauth_host_allowed(url, &hosts) {
                if let Err(error) = open_external_url(&navigation_app, url.as_str()) {
                    tracing::error!(%error, "failed to hand OAuth callback to the browser");
                }
                if let Some(window) = navigation_app.get_webview_window(LABEL) {
                    let _ = window.close();
                }
                return false;
            }
            true
        })
        .build()
        .map(|_| ())
        .map_err(|error| format!("failed to open authorization window: {error}"))
}

async fn open_authorization_handler(
    Extension(app): Extension<AppHandle>,
    Json(request): Json<OpenAuthorizationRequest>,
) -> std::result::Result<StatusCode, (StatusCode, String)> {
    let (response, receiver) = tokio::sync::oneshot::channel();
    app.clone()
        .run_on_main_thread(move || {
            let _ = response.send(open_authorization_window(&app, request));
        })
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    receiver
        .await
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
        .map(|_| StatusCode::NO_CONTENT)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))
}

fn desktop_api_router(app: AppHandle) -> Router {
    Router::new()
        .route(
            "/__byok-api__/api/desktop/open-external-url",
            post(open_external_url_handler),
        )
        .route(
            "/__byok-api__/api/desktop/plugin-oauth",
            post(open_authorization_handler),
        )
        .layer(Extension(app))
        .layer(axum::middleware::from_fn(
            cursor_server::control::require_local,
        ))
}

fn create_main_window(
    app: &AppHandle,
    address: std::net::SocketAddr,
    theme: &str,
) -> tauri::Result<WebviewWindow> {
    let url = format!("http://{address}/__byok-api__/")
        .parse()
        .expect("local frontend URL");
    let light = theme == "default-light";
    let builder = WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::External(url))
        .title("Cursor BYOK")
        .inner_size(950.0, 680.0)
        .min_inner_size(950.0, 680.0)
        .center()
        .background_color(if light {
            Color(252, 252, 252, 255)
        } else {
            Color(20, 20, 20, 255)
        })
        .decorations(cfg!(target_os = "macos"))
        .shadow(true)
        .resizable(true)
        .visible(false);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);

    let window = builder.build()?;
    #[cfg(target_os = "linux")]
    crate::webview_ime::install(&window)?;
    #[cfg(target_os = "linux")]
    crate::webview_recovery::install(&window)?;
    Ok(window)
}

/// Points the server at the bundled Deno, Node and local-loop resources.
/// Development and CI builds without staged resources keep using `BYOK_DENO`,
/// `BYOK_NODE`, `BYOK_LOCAL_LOOP_DIR`, the in-repo module, or `PATH`.
///
/// This runs before `App::new`, which resolves the local-loop assets directory.
fn configure_packaged_resources(app: &AppHandle) {
    let packaged = |relative: &str| {
        app.path()
            .resolve(relative, BaseDirectory::Resource)
            .ok()
            .filter(|path| path.is_file())
    };
    cursor_server::deno::set_packaged(packaged(&format!(
        "deno/{}",
        cursor_server::deno::PACKAGED_EXECUTABLE
    )));
    cursor_server::node::set_packaged(packaged(&format!(
        "node/{}",
        cursor_server::node::PACKAGED_EXECUTABLE
    )));
    let local_loop = app
        .path()
        .resolve("local-loop", BaseDirectory::Resource)
        .ok()
        .filter(|path| path.is_dir());
    cursor_server::local_loop::set_packaged_dir(local_loop);
}

fn failed_result(message: impl Into<String>) -> StorageResetResult {
    StorageResetResult {
        status: StorageResetStatus::Failed,
        message: Some(message.into()),
        freed_bytes: 0,
    }
}

/// Owns the POST-side sequence: restore Cursor settings, persist `pending`,
/// spawn the same executable in maintenance mode, then leave through the
/// existing graceful shutdown. A failure before the spawn keeps the app alive.
async fn perform_storage_reset(
    app: AppHandle,
    store: Store,
    harness: CursorHarness,
    relaunch_args: Vec<OsString>,
) -> std::result::Result<(), String> {
    let database = cursor_server::config::managed_database_path()
        .map_err(|error| format!("cannot resolve the instance database: {error}"))?;
    let database =
        crate::maintenance::validate_database(&database).map_err(|error| error.to_string())?;
    if let Err(error) = harness.disable().await {
        let _ = harness.restore_on_startup().await;
        let message = format!("Cursor settings restore failed: {error}");
        crate::maintenance::set_current_result(failed_result(&message));
        return Err(message);
    }
    if let Err(error) = store.write_storage_reset_pending().await {
        let _ = harness.restore_on_startup().await;
        let message = format!("cannot record the pending storage reset: {error}");
        crate::maintenance::set_current_result(failed_result(&message));
        return Err(message);
    }
    if let Err(error) = crate::maintenance::launch_maintenance_child(&database, &relaunch_args) {
        // No child owns the pending row. Discard it before restoring takeover
        // so the next normal startup does not report a reset that never began.
        let _ = store.take_storage_reset_result().await;
        let _ = harness.restore_on_startup().await;
        let message = format!("cannot start storage maintenance: {error}");
        crate::maintenance::set_current_result(failed_result(&message));
        return Err(message);
    }
    // Let the accepted response reach the webview before the graceful shutdown
    // cancels the serving task.
    let exit_app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let main_thread_app = exit_app.clone();
        let _ = exit_app.run_on_main_thread(move || begin_exit(&main_thread_app, 0));
    });
    Ok(())
}

fn storage_reset_api(
    app: AppHandle,
    store: Store,
    harness: CursorHarness,
) -> crate::maintenance::StorageResetApi {
    // Keep the maintenance child out of silent autostart mode so the relaunched
    // window can show the completed result. All other original arguments pass through.
    let relaunch_args: Vec<OsString> = std::env::args_os()
        .skip(1)
        .filter(|arg| arg != AUTOSTART_ARG)
        .collect();
    crate::maintenance::StorageResetApi::new(
        move || {
            let app = app.clone();
            let store = store.clone();
            let harness = harness.clone();
            let relaunch_args = relaunch_args.clone();
            Box::pin(async move { perform_storage_reset(app, store, harness, relaunch_args).await })
        },
        crate::maintenance::take_current_result,
    )
}

pub fn run() -> ExitCode {
    // Maintenance mode must not initialize desktop logging, single-instance,
    // resources, or a window.
    let command = match crate::maintenance::parse_command(std::env::args_os()) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("Cursor BYOK storage reset: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(command) = command {
        return crate::maintenance::run_storage_reset(command);
    }

    #[cfg(dev)]
    configure_development_data_dir();

    let diagnostics = match StartupDiagnostics::initialize() {
        Ok(diagnostics) => diagnostics,
        Err(error) => {
            startup::report_logging_failure(error.as_ref());
            return ExitCode::FAILURE;
        }
    };
    #[cfg(unix)]
    {
        let open_file_limit = match crate::resource_limits::raise_open_file_limit() {
            Ok(limit) => limit,
            Err(error) => {
                diagnostics.report_fatal(&error);
                return ExitCode::FAILURE;
            }
        };
        tracing::info!(
            requested = crate::resource_limits::REQUESTED_OPEN_FILE_LIMIT,
            previous = open_file_limit.previous,
            effective = open_file_limit.effective,
            hard = open_file_limit.hard,
            "open file limit configured"
        );
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        architecture = std::env::consts::ARCH,
        log_directory = %diagnostics.log_directory().display(),
        "desktop starting"
    );
    crate::maintenance::load_startup_result();

    let started_by_autostart = std::env::args_os().any(|arg| arg == AUTOSTART_ARG);
    let exit = Arc::new(Mutex::new(DesktopExit::default()));
    let runtime_exit = exit.clone();

    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            pick_plugin_directory,
            open_terminal_with_command,
        ])
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == AUTOSTART_ARG) {
                tray::show_main_window(app);
            }
        }))
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            configure_packaged_resources(app.handle());
            app.handle().plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                Some(vec![AUTOSTART_ARG]),
            ))?;
            let config = {
                let mut config = Config::desktop()?;
                // 插件的 minAppVersion 按桌面应用版本判定,而不是内嵌 server 库的版本。
                config.app_version = env!("CARGO_PKG_VERSION").into();
                config
            };
            #[cfg(dev)]
            let config = {
                let mut config = config;
                config.console = Some(ConsoleSource::Proxy(
                    "http://127.0.0.1:1420"
                        .parse()
                        .expect("Vite development URL"),
                ));
                config
            };
            let server = tauri::async_runtime::block_on(App::new(config))?;
            let reset_api =
                storage_reset_api(app.handle().clone(), server.store(), server.harness());
            let server = server
                .merge_router(desktop_api_router(app.handle().clone()))
                .merge_router(crate::maintenance::storage_reset_router(reset_api));
            #[cfg(not(dev))]
            let server = {
                let frontend_store = server.store();
                server.merge_router(frontend::router(app.handle().clone(), frontend_store))
            };
            let listener = tauri::async_runtime::block_on(server.bind())?;
            let address = listener.local_addr()?;
            let desktop_settings =
                tauri::async_runtime::block_on(server.store().desktop_settings())
                    .unwrap_or_default();
            #[cfg(target_os = "macos")]
            app.handle()
                .set_dock_visibility(desktop_settings.show_dock_icon)?;
            // Finish fallible native setup before starting the owned server.
            let window = match create_main_window(app.handle(), address, &desktop_settings.theme) {
                Ok(window) => window,
                Err(error) => {
                    return Err(error.into());
                }
            };
            if desktop_settings.silent_start && started_by_autostart {
                tracing::info!("silent autostart enabled; keeping the main window hidden");
            } else {
                window.show()?;
                window.set_focus()?;
            }
            tray::create(app)?;
            let shutdown = CancellationToken::new();
            let server_shutdown = shutdown.clone();
            app.manage(DesktopRuntime {
                shutdown,
                server: Mutex::new(None),
                cleanup: Mutex::new(None),
                exit: runtime_exit.clone(),
            });
            let runtime = app.state::<DesktopRuntime>();
            let mut server_slot = runtime.server.lock().expect("server lock poisoned");
            let app_handle = app.handle().clone();
            let task = tauri::async_runtime::handle().inner().spawn(async move {
                let result = server.serve_on(listener, server_shutdown).await;
                if let Err(error) = &result {
                    tracing::error!(%error, "desktop server stopped unexpectedly");
                    app_handle.exit(1);
                }
                result
            });
            *server_slot = Some(task);
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            diagnostics.report_fatal(&error);
            return ExitCode::FAILURE;
        }
    };

    let handle = app.handle().clone();
    app.run_return(|app, event| match event {
        RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::CloseRequested { api, .. },
            ..
        } if label == MAIN_WINDOW_LABEL => {
            let runtime = app.state::<DesktopRuntime>();
            if runtime.exit.lock().expect("exit lock poisoned").running() {
                api.prevent_close();
                if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                    let _ = window.hide();
                }
            }
        }
        RunEvent::ExitRequested { api, code, .. } => {
            let ready = app
                .state::<DesktopRuntime>()
                .exit
                .lock()
                .expect("exit lock poisoned")
                .ready();
            if !ready {
                api.prevent_exit();
                begin_exit(app, code.unwrap_or(0));
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => tray::show_main_window(app),
        _ => {}
    });

    if let Some(runtime) = handle.try_state::<DesktopRuntime>() {
        let cleanup = runtime
            .cleanup
            .lock()
            .expect("cleanup lock poisoned")
            .take();
        if let Some(cleanup) = cleanup {
            if let Err(error) = tauri::async_runtime::block_on(cleanup) {
                tracing::error!(%error, "desktop cleanup task failed");
                exit.lock().expect("exit lock poisoned").complete(true);
            }
        }
    }
    let completed = exit.lock().expect("exit lock poisoned").ready();
    if !completed {
        tracing::error!("event loop returned before process cleanup completed");
        // Retain ownership even on an unexpected event-loop return. Never
        // discard a server JoinHandle merely because the window loop ended.
        if let Some(runtime) = handle.try_state::<DesktopRuntime>() {
            let server = runtime.server.lock().expect("server lock poisoned").take();
            if let Some(server) = server {
                let _ = tauri::async_runtime::block_on(cursor_server::app::shutdown_process(
                    server,
                    runtime.shutdown.clone(),
                ));
            }
        }
        exit.lock().expect("exit lock poisoned").complete(true);
    }
    let code = {
        let exit = exit.lock().expect("exit lock poisoned");
        exit.exit_code()
    };
    // Release the file logger and its worker guard before the maintenance
    // child may delete `logs/`. The handoff marker is written only when the
    // whole shutdown completed successfully.
    drop(diagnostics);
    if let Err(error) = crate::maintenance::finish_parent_shutdown(code == ExitCode::SUCCESS) {
        eprintln!("Cursor BYOK cannot signal storage maintenance handoff: {error}");
    }
    code
}

#[cfg(dev)]
fn configure_development_data_dir() {
    if std::env::var_os(cursor_server::config::DATA_DIR_ENV).is_some() {
        return;
    }
    let data_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/cursor-byok-dev/desktop");
    std::env::set_var(cursor_server::config::DATA_DIR_ENV, data_dir);
}

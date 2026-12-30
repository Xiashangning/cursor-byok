mod desktop;
#[cfg(not(dev))]
mod frontend;
mod maintenance;
mod resource_limits;
mod startup;
mod terminal;
mod tray;
#[cfg(target_os = "linux")]
mod webview_ime;
#[cfg(target_os = "linux")]
mod webview_recovery;

pub fn run() -> std::process::ExitCode {
    desktop::run()
}

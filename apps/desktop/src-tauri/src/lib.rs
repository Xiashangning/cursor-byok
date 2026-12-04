mod desktop;
#[cfg(not(dev))]
mod frontend;
mod maintenance;
mod resource_limits;
mod startup;
mod terminal;
mod tray;

pub fn run() -> std::process::ExitCode {
    desktop::run()
}

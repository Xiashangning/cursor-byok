use std::process::Command;

#[cfg(target_os = "macos")]
const TERMINAL_SCRIPT: &str = r#"on run argv
    tell application "Terminal"
        activate
        do script (item 1 of argv)
    end tell
end run"#;

#[cfg(target_os = "macos")]
pub(crate) fn open(command: &str) -> tauri::Result<()> {
    open_macos(command, |process| process.status())
}

#[cfg(target_os = "macos")]
fn open_macos(
    command: &str,
    launch: impl FnOnce(&mut Command) -> std::io::Result<std::process::ExitStatus>,
) -> tauri::Result<()> {
    let mut process = Command::new("osascript");
    process
        .arg("-e")
        .arg(TERMINAL_SCRIPT)
        .arg("--")
        .arg(command);
    let status = launch(&mut process).map_err(|error| {
        std::io::Error::new(error.kind(), format!("failed to launch osascript: {error}"))
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("osascript exited with status {status}")).into())
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn open(command: &str) -> tauri::Result<()> {
    const TERMINALS: &[(&str, &[&str])] = &[
        ("x-terminal-emulator", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["--execute"]),
        ("alacritty", &["-e"]),
        ("kitty", &[]),
    ];
    let script = format!("{command}; exec bash");
    for (terminal, separator) in TERMINALS {
        let mut process = Command::new(terminal);
        process.args(*separator);
        process.arg("bash").arg("-c").arg(&script);
        match process.spawn() {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(tauri::Error::from(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no supported terminal emulator found",
    )))
}

#[cfg(test)]
#[path = "tests/terminal.rs"]
mod tests;

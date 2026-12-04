//! Starts the Cursor BYOK server executable.
use std::{
    ffi::OsString,
    future::Future,
    io::{self, Write},
    process::ExitCode,
};

use cursor_server::{App, Config, Result};
use tracing_subscriber::prelude::*;

const USAGE: &str = "Usage: cursor-server [OPTIONS]";
const HELP: &str = "Starts the Cursor BYOK server.\n\nUsage: cursor-server [OPTIONS]\n\nOptions:\n  -h, --help  Print help\n";

enum Action {
    Serve,
    Help,
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> std::result::Result<Action, String> {
    if let Some(argument) = args.into_iter().next() {
        if argument == "-h" || argument == "--help" {
            return Ok(Action::Help);
        }
        return Err(format!("unknown argument '{}'", argument.to_string_lossy()));
    }
    Ok(Action::Serve)
}

async fn run<F>(
    args: impl IntoIterator<Item = OsString>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    serve: impl FnOnce() -> F,
) -> ExitCode
where
    F: Future<Output = Result<()>>,
{
    match parse_args(args) {
        Ok(Action::Help) => {
            if let Err(error) = stdout.write_all(HELP.as_bytes()) {
                let _ = writeln!(stderr, "error: cannot write help: {error}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            let _ = writeln!(stderr, "error: {error}\n\n{USAGE}");
            ExitCode::FAILURE
        }
        Ok(Action::Serve) => match serve().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let _ = writeln!(stderr, "error: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

async fn serve() -> Result<()> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "cursor_server=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    App::new(Config::from_env()?).await?.serve().await
}

#[tokio::main]
async fn main() -> ExitCode {
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    run(std::env::args_os().skip(1), &mut stdout, &mut stderr, serve).await
}

#[cfg(test)]
#[path = "../tests/unit/bin/cursor_server.rs"]
mod tests;

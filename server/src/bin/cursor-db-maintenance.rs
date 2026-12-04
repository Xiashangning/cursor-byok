//! Offline database and local-loop maintenance CLI.

use std::{path::PathBuf, process::ExitCode};

use cursor_server::{maintenance, Error};

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Error> {
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        return Err(Error::Config(
            "usage: cursor-db-maintenance reset <database>".into(),
        ));
    };
    if command == "--help" || command == "-h" {
        println!("usage: cursor-db-maintenance reset <database>");
        return Ok(());
    }
    if command != "reset" {
        return Err(Error::Config(format!(
            "unknown maintenance command {}; usage: cursor-db-maintenance reset <database>",
            command.to_string_lossy()
        )));
    }
    let database = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| Error::Config("reset requires a database path".into()))?;
    if args.next().is_some() {
        return Err(Error::Config(
            "reset accepts exactly one database path".into(),
        ));
    }
    let report = maintenance::reset_offline(&database).await?;
    println!(
        "reset complete: {} worktree(s) removed, controlled files deleted: {} bytes, database size: {} bytes",
        report.worktrees_removed,
        report.files_freed,
        report.database.bytes
    );
    Ok(())
}

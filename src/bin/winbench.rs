//! The program on the PC.
#![cfg_attr(windows, windows_subsystem = "windows")]

use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use winbench::{agent::Agent, log, update, wire};

#[derive(Parser)]
#[command(version, about)]
struct Arguments {
    /// Run without installing, without the tray and without updates. For tests and other systems.
    #[arg(long, requires = "folder")]
    here: bool,
    /// Keep everything in this folder.
    #[arg(long)]
    folder: Option<PathBuf>,
    /// The port, with --here.
    #[arg(long, default_value_t = wire::PORT)]
    port: u16,
    /// Write a pairing code to standard output, with --here.
    #[arg(long)]
    pair: bool,
    /// Do not answer when others look for PCs, with --here.
    #[arg(long)]
    unlisted: bool,
    /// Fetch the newest version, put it in the place of this program, and end.
    #[arg(long, requires = "folder")]
    update_now: bool,
    #[arg(long, hide = true)]
    after_update: bool,
}

fn main() -> std::process::ExitCode {
    // Both libraries that use it ask for the one that the program chose.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    match start(Arguments::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            log::line(format!("{e:#}"));
            std::process::ExitCode::FAILURE
        }
    }
}

fn start(arguments: Arguments) -> Result<()> {
    if let Some(folder) = &arguments.folder {
        log::to(&folder.join("winbench.log"))?;
        if arguments.update_now {
            return update_now(folder);
        }
        if arguments.here {
            let agent = Agent::open(folder)?;
            if arguments.pair {
                println!("{}", agent.new_code()?);
            }
            return tokio::runtime::Runtime::new()?.block_on(agent.serve(arguments.port, !arguments.unlisted));
        }
    }
    normal(&arguments)
}

fn update_now(folder: &std::path::Path) -> Result<()> {
    let Some(ready) = update::fetch(folder)? else {
        log::line("This is the newest version");
        return Ok(());
    };
    update::swap(&ready.file, &std::env::current_exe().context("no program")?)?;
    log::line(format!("Version {} is in place", ready.version));
    Ok(())
}

#[cfg(not(windows))]
fn normal(_: &Arguments) -> Result<()> {
    anyhow::bail!("only Windows has the tray. Use --here --folder <folder>")
}

#[cfg(windows)]
fn normal(arguments: &Arguments) -> Result<()> {
    use std::time::Duration;
    use winbench::{install, tray, win};

    win::sharp_text();
    let wait = Duration::from_secs(if arguments.after_update { 30 } else { 3 });
    if !win::only_one(wait) {
        win::say("Winbench is already running. Its icon is in the tray, next to the clock. To install another version, quit it there first.");
        return Ok(());
    }
    if !install::is_installed() {
        return install::install().inspect_err(|e| win::say(&format!("Winbench was not installed: {e:#}")));
    }
    let folder = install::folder()?;
    log::to(&folder.join("winbench.log"))?;
    update::tidy(&install::program()?);
    let agent = Agent::open(&folder).inspect_err(|e| win::say(&format!("Winbench can't start: {e:#}")))?;
    let runtime = tokio::runtime::Runtime::new()?;
    let serving = agent.clone();
    runtime.spawn(async move {
        if let Err(e) = serving.serve(wire::PORT, true).await {
            log::line(format!("{e:#}"));
            tokio::task::spawn_blocking(move || win::say(&format!("Winbench can't be reached: {e:#}")));
        }
    });
    let (looking, place) = (agent.clone(), folder.clone());
    runtime.spawn(async move {
        loop {
            // Never load the computer while it is being measured.
            if looking.busy().is_none() {
                let place = place.clone();
                match tokio::task::spawn_blocking(move || update::fetch(&place)).await {
                    Ok(Ok(Some(ready))) => looking.set_update(ready),
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => log::line(format!("No news of updates: {e:#}")),
                    Err(e) => log::line(format!("No news of updates: {e}")),
                }
            }
            tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        }
    });
    tray::show(&agent, folder)?;
    agent.stop();
    runtime.shutdown_timeout(Duration::from_secs(5));
    Ok(())
}

//! Puts Winbench on this computer, for this user only, and takes it off again.

use crate::{log, update, win};
use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Where Winbench and everything it keeps is.
pub fn folder() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Windows has no LOCALAPPDATA")?).join("Winbench"))
}

pub fn program() -> Result<PathBuf> {
    Ok(folder()?.join("winbench.exe"))
}

pub fn is_installed() -> bool {
    match (program().and_then(|p| Ok(p.canonicalize()?)), std::env::current_exe().and_then(|p| p.canonicalize())) {
        (Ok(there), Ok(here)) => there == here,
        _ => false,
    }
}

/// Ask, then copy this program to its place and start it there.
pub fn install() -> Result<()> {
    if !win::ask(
        "Install Winbench?\n\nIt runs browser benchmarks for a computer that you pair it with. It starts when you log in, \
         and its icon is in the tray, next to the clock.\n\nWindows will then ask to let it through the firewall, for \
         computers on your own network.",
    ) {
        return Ok(());
    }
    let program = program()?;
    fs::create_dir_all(folder()?)?;
    fs::copy(std::env::current_exe()?, &program).context("could not copy Winbench to its folder")?;
    win::start_at_login(Some(program.as_os_str()))?;
    if !win::let_through()
        && let Err(e) = win::let_me_through(&program.display().to_string())
    {
        win::say(&format!(
            "Winbench is not through the firewall yet: {e:#}.\n\nOther computers can't reach it until you choose \
             \"Allow through the firewall\" in its tray menu."
        ));
    }
    Command::new(&program).spawn()?;
    win::say("Winbench is installed.\n\nIts icon is in the tray, next to the clock. Windows may hide it behind the small arrow. Right-click it and choose \"Pair a computer\".");
    Ok(())
}

/// Forget everything, and show the folder with the program, which cannot delete itself.
pub fn uninstall() -> Result<()> {
    win::start_at_login(None)?;
    if win::let_through()
        && let Err(e) = win::no_longer_through()
    {
        win::say(&format!("The firewall rule \"Winbench\" is still there: {e:#}"));
    }
    let folder = folder()?;
    for file in ["identity.json", "paired.json"] {
        let _ = fs::remove_file(folder.join(file));
    }
    for part in ["profiles", "kept", "updates"] {
        let _ = fs::remove_dir_all(folder.join(part));
    }
    win::say("Winbench no longer starts, and has forgotten the computers it was paired with.\n\nDelete the folder that opens now to remove the rest.");
    Command::new("explorer").arg(&folder).spawn()?;
    Ok(())
}

/// Install a new version over this program and start it. The caller then ends this one.
pub fn update(new: &Path) -> Result<()> {
    let program = std::env::current_exe()?;
    update::swap(new, &program)?;
    if let Err(e) = Command::new(&program).arg("--after-update").spawn() {
        update::undo(&program)?;
        return Err(e).context("the new version did not start, so the old one is back");
    }
    log::line("Handing over to the new version");
    Ok(())
}

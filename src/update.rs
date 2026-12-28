//! New versions from GitHub. They are fetched and checked by themselves, and installed only when somebody at the PC says so.

use crate::{VERSION, identity::hex};
use anyhow::{Context, Result, ensure};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const LATEST: &str = "https://api.github.com/repos/j-tucc/winbench/releases/latest";
const DOWNLOADS: &str = "https://github.com/j-tucc/winbench/releases/download/";
const FILE: &str = "winbench.exe";

/// A newer version that is on this computer, checked, and waits to be installed.
#[derive(Clone, Debug)]
pub struct Ready {
    pub version: Version,
    pub file: PathBuf,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

/// Look for a newer release and fetch it. This blocks.
pub fn fetch(folder: &Path) -> Result<Option<Ready>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(300)))
        .user_agent(format!("winbench/{VERSION}"))
        .build()
        .into();
    let release = match agent.get(LATEST).header("Accept", "application/vnd.github+json").call() {
        Ok(mut answer) => answer.body_mut().read_to_string()?,
        // No release is out.
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(e) => return Err(e).context("could not ask GitHub for the latest version"),
    };
    let release: Release = serde_json::from_str(&release)?;
    let version = Version::parse(release.tag_name.trim_start_matches('v'))?;
    if version <= Version::parse(VERSION)? {
        return Ok(None);
    }
    let asset = release.assets.iter().find(|a| a.name == FILE).context("the release has no winbench.exe")?;
    ensure!(asset.browser_download_url.starts_with(DOWNLOADS), "the release's file is somewhere else");
    let digest = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .context("GitHub gives no hash for the file")?;
    let file = folder.join("updates").join(format!("winbench-{version}.exe"));
    if fs::read(&file).is_ok_and(|bytes| hex(&Sha256::digest(bytes)) == digest) {
        return Ok(Some(Ready { version, file }));
    }
    let bytes = agent
        .get(&asset.browser_download_url)
        .call()
        .context("could not download the new version")?
        .body_mut()
        .with_config()
        .limit(100 << 20)
        .read_to_vec()?;
    ensure!(hex(&Sha256::digest(&bytes)) == digest, "the download is damaged");
    let updates = folder.join("updates");
    // Whatever is there is an older one that nobody installed.
    if updates.exists() {
        fs::remove_dir_all(&updates)?;
    }
    fs::create_dir_all(&updates)?;
    fs::write(&file, bytes)?;
    Ok(Some(Ready { version, file }))
}

fn old(program: &Path) -> PathBuf {
    program.with_extension("old")
}

/// Put the new program in the place of this one. Windows lets a running program be renamed, but not overwritten.
pub fn swap(new: &Path, program: &Path) -> Result<()> {
    let old = old(program);
    if old.exists() {
        fs::remove_file(&old).context("the version before is still in use")?;
    }
    fs::rename(program, &old)?;
    if let Err(e) = fs::rename(new, program) {
        fs::rename(&old, program).context("could not put the version before back")?;
        return Err(e).context("could not install the new version");
    }
    Ok(())
}

/// Put the version before back, if the new one does not even start.
pub fn undo(program: &Path) -> Result<()> {
    fs::remove_file(program)?;
    fs::rename(old(program), program)?;
    Ok(())
}

/// Delete the version before. It may still be closing, and then the next start does this.
pub fn tidy(program: &Path) {
    let old = old(program);
    for _ in 0..10 {
        if !old.exists() || fs::remove_file(&old).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_version_takes_the_place_of_the_old_one() -> Result<()> {
        let folder = std::env::temp_dir().join(format!("winbench-swap-{}", std::process::id()));
        fs::create_dir_all(&folder)?;
        let (program, new) = (folder.join("winbench.exe"), folder.join("new.exe"));
        fs::write(&program, "one")?;
        fs::write(&new, "two")?;
        swap(&new, &program)?;
        assert_eq!(fs::read_to_string(&program)?, "two");
        undo(&program)?;
        assert_eq!(fs::read_to_string(&program)?, "one");
        // A new version that is not there leaves the old one in its place.
        assert!(swap(&new, &program).is_err());
        assert_eq!(fs::read_to_string(&program)?, "one");
        fs::remove_dir_all(&folder)?;
        Ok(())
    }
}

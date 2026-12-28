//! Small JSON files that belong to one user.

use crate::wire::Kept;
use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

/// What is in a folder, the largest first. Links are not followed.
pub fn kept(folder: &Path) -> Vec<Kept> {
    let mut all: Vec<Kept> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| Kept { name: entry.file_name().to_string_lossy().into_owned(), bytes: size(&entry) })
        .collect();
    all.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    all
}

fn size(entry: &fs::DirEntry) -> u64 {
    // This is the entry itself, also where it is a link.
    let Ok(about) = entry.metadata() else { return 0 };
    if about.is_dir() { kept(&entry.path()).iter().map(|k| k.bytes).sum() } else { about.len() }
}

/// Read a file, or nothing if there is none.
pub fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("{} is damaged", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Replace a file whole, so that a crash leaves the old one. Only this user may read it.
pub fn write<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let next = path.with_extension("next");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&next)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&next, path).with_context(|| format!("could not write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_counts_all_that_is_in_it() -> Result<()> {
        let folder = std::env::temp_dir().join(format!("winbench-kept-{}", std::process::id()));
        fs::create_dir_all(folder.join("a/b"))?;
        fs::write(folder.join("a/b/two"), "22")?;
        fs::write(folder.join("a/one"), "1")?;
        fs::write(folder.join("c"), "")?;
        let found = kept(&folder);
        fs::remove_dir_all(&folder)?;
        assert_eq!(found, [Kept { name: "a".into(), bytes: 3 }, Kept { name: "c".into(), bytes: 0 }]);
        assert!(kept(&folder).is_empty());
        Ok(())
    }
}

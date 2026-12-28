//! What the agent did, on standard error and in a file, because a tray program has no console.

use std::{
    fs::{File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::Path,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const MOST: u64 = 1 << 20;
static FILE: OnceLock<Mutex<File>> = OnceLock::new();

/// Also write to this file. It starts anew whenever it is larger than a megabyte.
pub fn to(path: &Path) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut file = OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.seek(SeekFrom::End(0))?;
    let _ = FILE.set(Mutex::new(file));
    Ok(())
}

pub fn line(text: impl AsRef<str>) {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (h, m, s) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    let line = format!("{h:02}:{m:02}:{s:02}Z {}\n", text.as_ref());
    // Nobody may be listening, and a log that fails must not stop the work.
    let _ = std::io::stderr().write_all(line.as_bytes());
    if let Some(file) = FILE.get()
        && let Ok(mut file) = file.lock()
    {
        if file.stream_position().is_ok_and(|at| at > MOST) && file.set_len(0).is_ok() {
            let _ = file.rewind();
        }
        let _ = file.write_all(line.as_bytes());
    }
}

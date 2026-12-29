//! What the two computers say to each other: JSON, each message with its length before it.

use anyhow::{Context, Result, bail, ensure};
use quinn::{RecvStream, SendStream};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

/// Both sides must speak the same version of this.
pub const PROTOCOL: &[u8] = b"winbench/1";
/// The UDP port of the agent.
pub const PORT: u16 = 47810;
/// The most that somebody who is not paired may send at once.
pub const SMALL: usize = 16 * 1024;
/// The most that a paired computer may send at once.
pub const LARGE: usize = 64 * 1024 * 1024;

/// The first message of a stream that the controller opens.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    Pair { name: String, message: Vec<u8> },
    Info,
    Run(Box<Job>),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// The agent's half of pairing, with proof that it knows the code.
    Pair { name: String, message: Vec<u8>, proof: Vec<u8> },
    Paired,
    Info(Box<Info>),
    Began { run: u32, of: u32, cold: bool },
    Log(String),
    Picture { name: String, png: String },
    Done(Box<Report>),
    Failed(String),
}

/// A benchmark. It is data on purpose: nothing in it can start a program, open a file or leave the page.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    /// The path of the page on the controller's own server, such as `/?test`.
    pub path: String,
    /// The body of an async function that runs in the page once it has loaded. What it returns is the result.
    #[serde(default)]
    pub script: String,
    /// The size of the page itself, in CSS pixels.
    #[serde(default = "width")]
    pub width: u32,
    #[serde(default = "height")]
    pub height: u32,
    #[serde(default)]
    pub fullscreen: bool,
    /// Device pixels to a CSS pixel. Without it, what Windows is set to.
    pub scale: Option<f64>,
    /// Runs with a new profile each, so that Chrome has no shader or file from before.
    #[serde(default = "one")]
    pub cold: u32,
    /// Runs after those, with the profile of the last one.
    #[serde(default)]
    pub warm: u32,
    /// Do not wait for the monitor.
    #[serde(default)]
    pub uncapped: bool,
    /// Exact WebGPU timestamps. Chrome otherwise rounds them to 0.1 ms.
    #[serde(default)]
    pub exact_gpu_times: bool,
    #[serde(default)]
    pub sound: bool,
    /// Draw WebGPU on the processor, for a computer without a graphics card.
    #[serde(default)]
    pub software_webgpu: bool,
    /// The most seconds that one run may take.
    #[serde(default = "timeout")]
    pub timeout: u64,
    /// For a person who wants to use the page: leave it open until they close its window, however long that takes.
    /// An agent that does not know this refuses the job, so it is only sent when it is wanted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub until_closed: bool,
    /// Keep the profile under this name and use it again the next time, for a page that is opened often and need not
    /// compile its shaders anew. The first run is cold only if there is no such profile yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<String>,
}

fn width() -> u32 {
    1920
}
fn height() -> u32 {
    1080
}
fn one() -> u32 {
    1
}
fn timeout() -> u64 {
    300
}

impl Job {
    pub fn check(&self) -> Result<()> {
        ensure!(self.path.starts_with('/') && !self.path.starts_with("//"), "path must begin with one /");
        ensure!(!self.path.chars().any(|c| c.is_control() || c.is_whitespace()), "path must not hold spaces");
        ensure!((200..=7680).contains(&self.width) && (200..=4320).contains(&self.height), "width or height is out of range");
        ensure!(self.scale.is_none_or(|s| (0.5..=4.0).contains(&s)), "scale must be from 0.5 to 4");
        ensure!(self.cold >= 1, "the first run is always cold, so cold must be at least 1");
        ensure!(self.cold.saturating_add(self.warm) <= 50, "at most 50 runs");
        ensure!((1..=3600).contains(&self.timeout), "timeout must be from 1 to 3600 seconds");
        ensure!(
            !self.until_closed || ((self.cold, self.warm) == (1, 0) && self.script.is_empty()),
            "a page that stays open has one run and no script"
        );
        if let Some(name) = &self.keep {
            ensure!(self.cold == 1, "a kept profile can be cold only once, so cold must be 1");
            // It becomes the name of a folder.
            ensure!(
                (1..=40).contains(&name.len()) && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "a kept profile's name has small letters, digits and -, and at most 40 of them"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Info {
    pub version: String,
    /// A newer version that waits for a click on the PC.
    pub update_waiting: Option<String>,
    pub chrome: Option<String>,
    pub locked: bool,
    pub paused: bool,
    pub busy: bool,
    pub machine: Machine,
    /// Everything that Winbench has on the PC now.
    #[serde(default)]
    pub kept: Vec<Kept>,
}

/// A file, or a folder with all that is in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub name: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Machine {
    pub os: String,
    pub processor: String,
    pub threads: usize,
    pub memory_gb: f64,
    pub monitor: Option<Monitor>,
    pub power: Option<Power>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Monitor {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Power {
    pub plugged_in: Option<bool>,
    pub plan: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub winbench: String,
    pub machine: Machine,
    pub job: Job,
    pub runs: Vec<Run>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Run {
    pub cold: bool,
    /// How busy the processor was in the second before, in percent.
    pub busy_before: f32,
    pub browser: String,
    /// What Chrome says about the graphics card and its driver.
    pub gpu: Value,
    /// The size, scale, focus and WebGPU adapter that the page really had.
    pub page: Value,
    /// From the start of loading until the page's load event, in milliseconds.
    pub load_ms: f64,
    /// The size of the profile after the run, in bytes, and the largest files and folders in it. All of it is deleted.
    #[serde(default)]
    pub profile_bytes: u64,
    #[serde(default)]
    pub profile_parts: Vec<Kept>,
    pub result: Value,
    /// Errors that the page or the browser wrote.
    pub problems: Vec<String>,
    /// Why the run failed, if it did. No run follows it.
    pub error: Option<String>,
}

pub async fn send<T: Serialize>(stream: &mut SendStream, message: &T) -> Result<()> {
    let bytes = serde_json::to_vec(message)?;
    ensure!(bytes.len() <= LARGE, "the message is too large: {} bytes", bytes.len());
    stream.write_all(&u32::try_from(bytes.len())?.to_be_bytes()).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}

pub async fn receive<T: DeserializeOwned>(stream: &mut RecvStream, most: usize) -> Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).await.context("the other side hung up")?;
    let length = usize::try_from(u32::from_be_bytes(length))?;
    if length > most {
        bail!("the message is too large: {length} bytes");
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await.context("the other side hung up")?;
    serde_json::from_slice(&bytes).context("the other side sent something unknown; the two versions may differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(json: &str) -> Result<()> {
        serde_json::from_str::<Job>(json)?.check()
    }

    #[test]
    fn a_job_stays_on_the_page() {
        assert!(job(r#"{"path":"/?test","script":""}"#).is_ok());
        for path in ["file:///C:/", "//evil.example/", "http://evil.example/", "", "/a b"] {
            assert!(job(&format!(r#"{{"path":"{path}","script":""}}"#)).is_err(), "{path}");
        }
    }

    #[test]
    fn a_job_cannot_bring_arguments_for_chrome() {
        assert!(job(r#"{"path":"/","script":"","args":["--gpu-launcher=calc"]}"#).is_err());
        assert!(job(r#"{"path":"/","script":"","scale":9}"#).is_err());
        assert!(job(r#"{"path":"/","script":"","cold":0,"warm":1}"#).is_err());
    }

    #[test]
    fn a_page_stays_open_only_when_asked() -> Result<()> {
        assert!(job(r#"{"path":"/","until_closed":true}"#).is_ok());
        assert!(job(r#"{"path":"/","until_closed":true,"warm":1}"#).is_err());
        assert!(job(r#"{"path":"/","until_closed":true,"script":"return 1"}"#).is_err());
        assert!(job(r#"{"path":"/","until_closed":true,"keep":"my-game-2"}"#).is_ok());
        for name in ["", "..", "a/b", "a\\\\b", "C:", "Game", "con.txt"] {
            assert!(job(&format!(r#"{{"path":"/","until_closed":true,"keep":"{name}"}}"#)).is_err(), "{name}");
        }
        assert!(job(r#"{"path":"/","script":"","keep":"game","warm":2}"#).is_ok());
        assert!(job(r#"{"path":"/","script":"","keep":"game","cold":2}"#).is_err());
        // An older agent knows no such field, so an ordinary job must not have it.
        let plain: Job = serde_json::from_str(r#"{"path":"/","script":""}"#)?;
        assert!(!serde_json::to_string(&plain)?.contains("until_closed"));
        assert!(!serde_json::to_string(&plain)?.contains("keep"));
        Ok(())
    }
}

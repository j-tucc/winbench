//! The command on the computer that wants to know how fast something is on the PC.

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use clap::{Parser, Subcommand};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use semver::Version;
use serde_json::json;
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
use winbench::{
    files, find,
    identity::{Friend, Id, Identity, caller},
    machine,
    pair::{Half, Side, digits},
    tunnel,
    wire::{self, Answer, Ask, Info, Job},
};

/// The first version that can leave a page open and keep a profile.
const KEEPS: Version = Version::new(0, 2, 0);

#[derive(Parser)]
#[command(version, about = "Runs browser benchmarks on a PC that runs Winbench")]
struct Arguments {
    /// Keep this computer's key and its paired PCs in this folder.
    #[arg(long, global = true, env = "WINBENCH_FOLDER")]
    folder: Option<PathBuf>,
    /// Which PC, by name, if several are paired.
    #[arg(long, global = true)]
    pc: Option<String>,
    /// Where the PC is, such as 192.168.1.20:47810, if it can't be found.
    #[arg(long, global = true)]
    address: Option<SocketAddr>,
    #[command(subcommand)]
    what: What,
}

#[derive(Subcommand)]
enum What {
    /// List the PCs on this network that run Winbench
    Find,
    /// Pair with a PC. Its tray menu shows the code, which is asked for here
    Pair,
    /// Say what the PC is, as JSON
    Info,
    /// Open a page on the PC for somebody to use, and wait until they close its window
    Open {
        /// The path of the page on the local server, such as /?test
        #[arg(default_value = "/")]
        path: String,
        /// The port of the local server that has the page
        #[arg(long)]
        port: u16,
        /// Fill the whole screen. F11 leaves that
        #[arg(long)]
        fullscreen: bool,
        /// Keep the page's profile on the PC under this name, so that it starts faster and finds what it saved
        #[arg(long)]
        keep: Option<String>,
        /// Let the page be heard. It is silent without this
        #[arg(long)]
        sound: bool,
    },
    /// Run a job and write the report to standard output, as JSON
    Run {
        /// The job, as JSON, or - for standard input
        job: PathBuf,
        /// The port of the local server that has the page
        #[arg(long)]
        port: u16,
        /// Use the kept profile of this name, as open does, instead of what the job says
        #[arg(long)]
        keep: Option<String>,
        /// Let the page be heard. It is silent without this, and a job cannot ask for it
        #[arg(long)]
        sound: bool,
        /// Put pictures in this folder
        #[arg(long, default_value = "results")]
        out: PathBuf,
    },
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match start(Arguments::parse()).await {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

struct Controller {
    folder: PathBuf,
    identity: Identity,
    endpoint: Endpoint,
    pc: Option<String>,
    address: Option<SocketAddr>,
}

async fn start(arguments: Arguments) -> Result<bool> {
    let folder = arguments.folder.map_or_else(usual_folder, Ok)?;
    let me = Controller {
        identity: Identity::open(&folder)?,
        folder,
        endpoint: Endpoint::client((Ipv4Addr::UNSPECIFIED, 0).into())?,
        pc: arguments.pc,
        address: arguments.address,
    };
    let done = me.what(arguments.what).await;
    // Say goodbye after a failure too, so that the PC does not wait for this computer.
    me.endpoint.close(0u32.into(), b"done");
    let _ = tokio::time::timeout(Duration::from_secs(2), me.endpoint.wait_idle()).await;
    done
}
fn usual_folder() -> Result<PathBuf> {
    let (variable, inside) = if cfg!(windows) {
        ("APPDATA", "winbenchctl")
    } else if cfg!(target_os = "macos") {
        ("HOME", "Library/Application Support/winbenchctl")
    } else {
        ("HOME", ".config/winbenchctl")
    };
    Ok(Path::new(&std::env::var_os(variable).with_context(|| format!("{variable} is not set"))?).join(inside))
}

fn read_job(path: &Path) -> Result<Job> {
    let mut text = String::new();
    if path == Path::new("-") {
        std::io::stdin().read_to_string(&mut text)?;
    } else {
        text = std::fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    }
    serde_json::from_str(&text).context("the job is not right")
}

/// Only the command itself can let a page be heard, so that no job file plays sound unexpectedly.
fn with_sound(mut job: Job, sound: bool) -> Result<Job> {
    ensure!(sound || !job.sound, "a job cannot turn the sound on: take \"sound\" out of it, and add --sound to the command to hear it");
    job.sound = sound;
    Ok(job)
}

async fn ask(connection: &Connection, ask: &Ask) -> Result<(SendStream, RecvStream)> {
    let (mut send, receive) = connection.open_bi().await?;
    wire::send(&mut send, ask).await?;
    Ok((send, receive))
}

async fn answer(receive: &mut RecvStream) -> Result<Answer> {
    match wire::receive(receive, wire::LARGE).await? {
        Answer::Failed(why) => bail!("the PC says: {why}"),
        answer => Ok(answer),
    }
}

impl Controller {
    /// Gives whether all went well.
    async fn what(&self, what: What) -> Result<bool> {
        match what {
            What::Find => {
                let found = find::ask(Duration::from_secs(4)).await?;
                for (address, here) in &found {
                    println!("{}\t{address}\tWinbench {}", here.name, here.version);
                }
                if found.is_empty() {
                    eprintln!("No PC on this network answers.");
                }
                Ok(!found.is_empty())
            }
            What::Pair => self.pair().await.map(|()| true),
            What::Info => {
                let connection = self.connect().await?;
                println!("{}", serde_json::to_string_pretty(&self.info(&connection).await?)?);
                Ok(true)
            }
            What::Open { path, port, fullscreen, keep, sound } => {
                let job = json!({ "path": path, "fullscreen": fullscreen, "sound": sound, "until_closed": true, "keep": keep });
                let job: Job = serde_json::from_value(job)?;
                job.check()?;
                self.run(job, port, Path::new("results")).await
            }
            What::Run { job, port, keep, sound, out } => {
                let mut job = with_sound(read_job(&job)?, sound)?;
                job.keep = keep.or(job.keep);
                job.check()?;
                self.run(job, port, &out).await
            }
        }
    }

    fn paired(&self) -> PathBuf {
        self.folder.join("paired.json")
    }

    fn friends(&self) -> Result<Vec<Friend>> {
        Ok(files::read(&self.paired())?.unwrap_or_default())
    }

    /// Remember a PC, or where it is now.
    fn remember(&self, friend: Friend) -> Result<()> {
        let mut friends = self.friends()?;
        friends.retain(|f| f.id != friend.id);
        friends.push(friend);
        files::write(&self.paired(), &friends)
    }

    async fn dial(&self, address: SocketAddr, only: Option<Id>) -> Result<Connection> {
        let connecting = self.endpoint.connect_with(self.identity.client(only)?, address, "winbench")?;
        tokio::time::timeout(Duration::from_secs(5), connecting)
            .await
            .ok()
            .context("no answer")?
            .with_context(|| format!("could not connect to {address}"))
    }

    /// Reach the paired PC, where it was last or wherever it is now.
    async fn connect(&self) -> Result<Connection> {
        let friends = self.friends()?;
        let mut fitting = friends.into_iter().filter(|f| self.pc.as_ref().is_none_or(|pc| f.name.eq_ignore_ascii_case(pc)));
        let friend = fitting.next().context("no such PC is paired. Run winbenchctl pair")?;
        if let Some(other) = fitting.next() {
            bail!("several PCs are paired. Say which with --pc, such as --pc {} or --pc {}", friend.name, other.name);
        }
        if let Some(address) = self.address.or(friend.address)
            && let Ok(connection) = self.dial(address, Some(friend.id.clone())).await
        {
            return Ok(connection);
        }
        let found = find::ask(Duration::from_secs(4)).await?;
        let address = found.iter().find(|(_, here)| here.id == friend.id).map(|(address, _)| *address);
        let address = address.with_context(|| {
            format!("{} does not answer. Is it on, on this network, and through its firewall?", friend.name)
        })?;
        let connection = self.dial(address, Some(friend.id.clone())).await?;
        self.remember(Friend { address: Some(address), ..friend })?;
        Ok(connection)
    }

    async fn info(&self, connection: &Connection) -> Result<Info> {
        let (_send, mut receive) = ask(connection, &Ask::Info).await?;
        match answer(&mut receive).await? {
            Answer::Info(info) => Ok(*info),
            _ => bail!("the PC answered something else"),
        }
    }

    async fn pair(&self) -> Result<()> {
        let address = match self.address {
            Some(address) => address,
            None => {
                let found = find::ask(Duration::from_secs(4)).await?;
                let mut fitting =
                    found.iter().filter(|(_, here)| self.pc.as_ref().is_none_or(|pc| here.name.eq_ignore_ascii_case(pc)));
                let (address, here) = fitting.next().context("no PC on this network answers. Is Winbench running there?")?;
                if fitting.next().is_some() {
                    bail!("several PCs answer. Say which with --pc:\n{}", found.iter().map(|(_, h)| h.name.as_str()).collect::<Vec<_>>().join("\n"));
                }
                eprintln!("Found {} at {address}.", here.name);
                *address
            }
        };
        eprint!("On the PC, choose \"Pair a computer\" in Winbench's tray menu. The code: ");
        std::io::stderr().flush()?;
        let mut typed = String::new();
        std::io::stdin().read_line(&mut typed)?;

        let connection = self.dial(address, None).await?;
        let agent = caller(&connection)?;
        let half = Half::new(Side::Controller, &digits(&typed)?);
        let (mut send, mut receive) =
            ask(&connection, &Ask::Pair { name: machine::name(), message: half.message.clone() }).await?;
        let Answer::Pair { name, message, proof } = answer(&mut receive).await? else {
            bail!("the PC answered something else");
        };
        let shared = half.finish(&message, &self.identity.id(), &agent)?;
        shared.check(Side::Agent, &proof)?;
        wire::send(&mut send, &shared.prove(Side::Controller)?).await?;
        let Answer::Paired = answer(&mut receive).await? else {
            bail!("the PC answered something else");
        };
        self.remember(Friend { name: name.clone(), id: agent, address: Some(address) })?;
        eprintln!("Paired with {name}.");
        Ok(())
    }

    /// Gives whether every run went well.
    async fn run(&self, job: Job, port: u16, out: &Path) -> Result<bool> {
        if tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_err() {
            bail!("no server answers on port {port} of this computer");
        }
        let connection = self.connect().await?;
        if job.until_closed || job.keep.is_some() {
            let version = self.info(&connection).await?.version;
            if Version::parse(&version)? < KEEPS {
                bail!("the PC has Winbench {version}, and this needs {KEEPS}. Install it from Winbench's tray menu there");
            }
        }
        let serving = tokio::spawn(tunnel::serve(connection.clone(), port));
        let (_send, mut receive) = ask(&connection, &Ask::Run(Box::new(job))).await?;
        let (mut run, mut pictures) = (0, 0);
        let report = loop {
            match answer(&mut receive).await? {
                Answer::Began { run: now, of, cold } => {
                    run = now;
                    eprintln!("Run {run} of {of}, {}", if cold { "cold" } else { "warm" });
                }
                Answer::Log(text) => eprintln!("  {text}"),
                Answer::Picture { name, png } => {
                    pictures += 1;
                    let name: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '-' }).take(80).collect();
                    let path = out.join(format!("{run}-{pictures}-{name}.png"));
                    std::fs::create_dir_all(out)?;
                    std::fs::write(&path, BASE64_STANDARD.decode(png)?)?;
                    eprintln!("  picture: {}", path.display());
                }
                Answer::Done(report) => break report,
                _ => bail!("the PC answered something else"),
            }
        };
        serving.abort();
        println!("{}", serde_json::to_string_pretty(&report)?);
        for problem in report.runs.iter().filter_map(|r| r.error.as_ref()) {
            eprintln!("A run failed: {problem}");
        }
        Ok(report.runs.iter().all(|r| r.error.is_none()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(words: &[&str]) -> Option<bool> {
        match Arguments::parse_from(words).what {
            What::Open { sound, .. } | What::Run { sound, .. } => Some(sound),
            _ => None,
        }
    }

    #[test]
    fn a_page_is_silent_unless_the_command_says_sound() -> Result<()> {
        assert_eq!(heard(&["winbenchctl", "open", "/", "--port", "1"]), Some(false));
        assert_eq!(heard(&["winbenchctl", "open", "/", "--port", "1", "--sound"]), Some(true));
        assert_eq!(heard(&["winbenchctl", "run", "job.json", "--port", "1"]), Some(false));
        assert_eq!(heard(&["winbenchctl", "run", "job.json", "--port", "1", "--sound"]), Some(true));

        let quiet: Job = serde_json::from_str(r#"{ "path": "/" }"#)?;
        let loud: Job = serde_json::from_str(r#"{ "path": "/", "sound": true }"#)?;
        assert!(!with_sound(quiet.clone(), false)?.sound);
        assert!(with_sound(quiet, true)?.sound);
        assert!(with_sound(loud, false).is_err());
        Ok(())
    }
}

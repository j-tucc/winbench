//! The agent. It answers the computers that it is paired with, and runs one benchmark at a time.

use crate::{
    VERSION, chrome, files, find,
    identity::{Friend, Id, Identity, caller},
    log, machine,
    pair::{Code, Half, Side},
    run,
    update::Ready,
    wire::{self, Answer, Ask, Info, Job},
};
use anyhow::{Context, Result, anyhow, bail};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};

/// A benchmark that is running.
struct Busy {
    who: String,
    stop: watch::Sender<bool>,
}

#[derive(Default)]
struct State {
    friends: Vec<Friend>,
    code: Option<Code>,
    busy: Option<Busy>,
    update: Option<Ready>,
}

pub struct Agent {
    folder: PathBuf,
    identity: Identity,
    state: Mutex<State>,
    pub paused: AtomicBool,
}

impl Agent {
    pub fn open(folder: &Path) -> Result<Arc<Self>> {
        run::tidy(&folder.join("profiles"));
        let friends = files::read(&folder.join("paired.json"))?.unwrap_or_default();
        Ok(Arc::new(Self {
            folder: folder.to_owned(),
            identity: Identity::open(folder)?,
            state: Mutex::new(State { friends, ..State::default() }),
            paused: AtomicBool::new(false),
        }))
    }

    /// Nothing that holds the lock can leave the state half changed, so a panic elsewhere does not matter.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A new code to show. The one before no longer works.
    pub fn new_code(&self) -> Result<String> {
        let code = Code::new()?;
        let shown = code.shown();
        self.state().code = Some(code);
        Ok(shown)
    }

    pub fn friends(&self) -> Vec<String> {
        self.state().friends.iter().map(|f| f.name.clone()).collect()
    }

    pub fn forget_friends(&self) -> Result<()> {
        let mut state = self.state();
        files::write(&self.folder.join("paired.json"), &Vec::<Friend>::new())?;
        state.friends.clear();
        if let Some(busy) = &state.busy {
            busy.stop.send_replace(true);
        }
        Ok(())
    }

    /// Whose benchmark is running.
    pub fn busy(&self) -> Option<String> {
        self.state().busy.as_ref().map(|b| b.who.clone())
    }

    pub fn stop(&self) {
        if let Some(busy) = &self.state().busy {
            busy.stop.send_replace(true);
        }
    }

    pub fn set_update(&self, ready: Ready) {
        self.state().update = Some(ready);
    }

    pub fn update(&self) -> Option<Ready> {
        self.state().update.clone()
    }

    fn friend(&self, id: &Id) -> Option<Friend> {
        self.state().friends.iter().find(|f| f.id == *id).cloned()
    }

    fn add_friend(&self, friend: Friend) -> Result<()> {
        let mut state = self.state();
        let mut friends = state.friends.clone();
        friends.retain(|f| f.id != friend.id);
        friends.push(friend);
        files::write(&self.folder.join("paired.json"), &friends)?;
        state.friends = friends;
        // A code is for one computer.
        state.code = None;
        Ok(())
    }

    /// Take the only place there is for a benchmark. It is free again when the place is dropped.
    fn take(self: &Arc<Self>, who: String) -> Result<(Place, watch::Receiver<bool>)> {
        if self.paused.load(Ordering::Relaxed) {
            bail!("Winbench is paused on the PC");
        }
        let mut state = self.state();
        if let Some(busy) = &state.busy {
            bail!("a benchmark for {} is running", busy.who);
        }
        let (stop, stopped) = watch::channel(false);
        state.busy = Some(Busy { who, stop });
        Ok((Place(self.clone()), stopped))
    }

    /// Answer on this port for as long as the program runs.
    pub async fn serve(self: Arc<Self>, port: u16, findable: bool) -> Result<()> {
        let endpoint = Endpoint::server(self.identity.server()?, (Ipv4Addr::UNSPECIFIED, port).into())
            .with_context(|| format!("could not listen on port {port}"))?;
        let here = find::Here { name: machine::name(), version: VERSION.to_owned(), port: endpoint.local_addr()?.port(), id: self.identity.id() };
        log::line(format!("Winbench {VERSION} listens on port {}", here.port));
        if findable {
            tokio::spawn(async move {
                if let Err(e) = find::answer(here).await {
                    log::line(format!("Others can't find this computer by themselves: {e:#}"));
                }
            });
        }
        while let Some(incoming) = endpoint.accept().await {
            let agent = self.clone();
            tokio::spawn(async move {
                let from = incoming.remote_address();
                let met = async { agent.meet(incoming.await?).await };
                if let Err(e) = met.await {
                    log::line(format!("{from}: {e:#}"));
                }
            });
        }
        bail!("the network socket closed")
    }

    async fn meet(self: Arc<Self>, connection: Connection) -> Result<()> {
        let id = caller(&connection)?;
        loop {
            let (mut send, mut receive) = match connection.accept_bi().await {
                Ok(streams) => streams,
                Err(quinn::ConnectionError::ApplicationClosed(_)) => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            // Looked up for each question, so that a computer that was forgotten is refused at once.
            let friend = self.friend(&id);
            let most = if friend.is_some() { wire::LARGE } else { wire::SMALL };
            let ask: Ask = timeout(Duration::from_secs(60), wire::receive(&mut receive, most)).await??;
            let answered = match (ask, friend) {
                (Ask::Pair { name, message }, _) => {
                    self.pair(&id, name, &message, &mut send, &mut receive).await
                }
                (_, None) => Err(anyhow!("this computer is not paired")),
                (Ask::Info, Some(_)) => {
                    let info = self.info();
                    wire::send(&mut send, &Answer::Info(Box::new(info))).await
                }
                (Ask::Run(job), Some(friend)) => self.benchmark(*job, friend, &connection, &mut send).await,
            };
            if let Err(e) = answered {
                log::line(format!("{e:#}"));
                wire::send(&mut send, &Answer::Failed(format!("{e:#}"))).await?;
            }
            send.finish()?;
        }
    }

    fn info(&self) -> Info {
        Info {
            version: VERSION.to_owned(),
            update_waiting: self.update().map(|u| u.version.to_string()),
            chrome: chrome::installed().map(|p| p.display().to_string()),
            locked: machine::locked(),
            paused: self.paused.load(Ordering::Relaxed),
            busy: self.busy().is_some(),
            machine: machine::machine(),
            kept: files::kept(&self.folder),
        }
    }

    async fn pair(
        &self,
        controller: &Id,
        name: String,
        message: &[u8],
        send: &mut SendStream,
        receive: &mut RecvStream,
    ) -> Result<()> {
        let digits = self.state().code.as_mut().and_then(Code::take);
        let digits = digits.context("no code works now. Choose \"Pair a computer\" on the PC to get one")?;
        let half = Half::new(Side::Agent, &digits);
        let answer = half.message.clone();
        let shared = half.finish(message, controller, &self.identity.id())?;
        let proof = shared.prove(Side::Agent)?;
        wire::send(send, &Answer::Pair { name: machine::name(), message: answer, proof }).await?;
        let proof: Vec<u8> =
            timeout(Duration::from_secs(20), wire::receive(receive, wire::SMALL)).await?.context("the code was wrong")?;
        shared.check(Side::Controller, &proof)?;
        let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
        log::line(format!("Paired with {name}"));
        self.add_friend(Friend { name, id: controller.clone(), address: None })?;
        wire::send(send, &Answer::Paired).await
    }

    async fn benchmark(self: &Arc<Self>, job: Job, friend: Friend, connection: &Connection, send: &mut SendStream) -> Result<()> {
        let (place, stop) = self.take(friend.name.clone())?;
        log::line(format!("A benchmark for {} begins", friend.name));
        let (out, mut answers) = mpsc::channel(16);
        let work = run::run(job, connection.clone(), self.folder.join("profiles"), out, stop);
        tokio::pin!(work);
        let report = loop {
            tokio::select! {
                report = &mut work => break report?,
                Some(answer) = answers.recv() => wire::send(send, &answer).await?,
            }
        };
        while let Ok(answer) = answers.try_recv() {
            wire::send(send, &answer).await?;
        }
        drop(place);
        log::line("The benchmark ended");
        wire::send(send, &Answer::Done(Box::new(report))).await
    }
}

struct Place(Arc<Agent>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.state().busy = None;
    }
}

//! Finding agents on the local network. The controller asks every address, and agents answer.

use crate::identity::Id;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    time::{Instant, timeout_at},
};

pub const PORT: u16 = 47811;
/// A question is as long as this, so that an answer is never longer and nobody can use agents to flood others.
const LENGTH: usize = 512;
const QUESTION: &[u8] = b"winbench: who is there? 1";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Here {
    pub name: String,
    pub version: String,
    pub port: u16,
    pub id: Id,
}

fn question() -> Vec<u8> {
    let mut bytes = QUESTION.to_vec();
    bytes.resize(LENGTH, 0);
    bytes
}

fn near(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_loopback(),
    }
}

/// Answer whoever asks, for as long as the agent runs.
pub async fn answer(here: Here) -> Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT)).await.context("could not listen for questions")?;
    let (asked, reply) = (question(), serde_json::to_vec(&here)?);
    let mut bytes = [0; LENGTH + 1];
    loop {
        // Windows reports here that somebody who asked before has gone. That is no reason to stop.
        let Ok((length, from)) = socket.recv_from(&mut bytes).await else { continue };
        if bytes.get(..length) == Some(asked.as_slice()) && near(from.ip()) && reply.len() <= LENGTH {
            let _ = socket.send_to(&reply, from).await;
        }
    }
}

/// Every address that an agent may have: this computer, and all of each small local network.
fn everywhere() -> Result<BTreeSet<Ipv4Addr>> {
    let mut all = BTreeSet::from([Ipv4Addr::LOCALHOST]);
    for interface in if_addrs::get_if_addrs()? {
        let if_addrs::IfAddr::V4(v4) = interface.addr else { continue };
        if v4.ip.is_loopback() || !near(v4.ip.into()) {
            continue;
        }
        all.extend(v4.broadcast);
        let mask = u32::from(v4.netmask);
        if mask.leading_ones() >= 22 {
            let network = u32::from(v4.ip) & mask;
            all.extend((network + 1..network | !mask).map(Ipv4Addr::from));
        }
    }
    Ok(all)
}

/// Ask for some seconds, and give everyone who answered.
pub async fn ask(wait: Duration) -> Result<Vec<(SocketAddr, Here)>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    socket.set_broadcast(true)?;
    let (question, everywhere) = (question(), everywhere()?);
    let end = Instant::now() + wait;
    let mut found: Vec<(SocketAddr, Here)> = Vec::new();
    let mut bytes = [0; LENGTH];
    let mut failed = None;
    // The first packet to an address often only wakes its network up, so ask again.
    for round in 1..=3 {
        for (i, ip) in everywhere.iter().enumerate() {
            if let Err(e) = socket.send_to(&question, (*ip, PORT)).await {
                failed = Some(e);
            }
            // Do not lose packets by sending all of them at once.
            if i % 32 == 31 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        let until = if round == 3 { end } else { (Instant::now() + wait / 3).min(end) };
        while let Ok(got) = timeout_at(until, socket.recv_from(&mut bytes)).await {
            let Ok((length, from)) = got else { continue };
            let Some(Ok(here)) = bytes.get(..length).map(serde_json::from_slice::<Here>) else { continue };
            if !found.iter().any(|(_, other)| other.id == here.id) {
                found.push((SocketAddr::new(from.ip(), here.port), here));
            }
        }
    }
    if found.is_empty()
        && let Some(e) = failed
    {
        crate::log::line(format!(
            "Some addresses could not be asked ({e}). On a Mac, check Privacy & Security > Local Network."
        ));
    }
    Ok(found)
}

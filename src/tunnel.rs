//! The page's way back. The browser asks this computer, and the controller's own server answers,
//! through the connection that the two already have. So the page is on localhost, as WebGPU needs,
//! and the server need not be open to the network.

use anyhow::Result;
use quinn::{Connection, RecvStream, SendStream};
use std::net::{Ipv4Addr, SocketAddr};
use tokio::{
    io::{AsyncWriteExt, copy},
    net::{TcpListener, TcpStream},
};

/// The TCP port, on the PC itself only, of a page whose profile is kept.
const SAME: u16 = 47812;

/// On the agent: a local address whose every connection goes to the controller. It ends when the future is dropped.
/// With `same`, it is the same one each time if that is free, because Chrome keeps what a page saves by its address.
pub async fn listen(same: bool) -> Result<(SocketAddr, TcpListener)> {
    let usual = if same { TcpListener::bind((Ipv4Addr::LOCALHOST, SAME)).await.ok() } else { None };
    let listener = match usual {
        Some(listener) => listener,
        None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?,
    };
    Ok((listener.local_addr()?, listener))
}

pub async fn carry(listener: TcpListener, connection: Connection) -> Result<()> {
    let mut open = tokio::task::JoinSet::new();
    loop {
        let (tcp, _) = listener.accept().await?;
        let (send, receive) = connection.open_bi().await?;
        open.spawn(join(tcp, send, receive));
        while open.try_join_next().is_some() {}
    }
}

/// On the controller: hand every stream that the agent opens to the local server on this port, and to nothing else.
pub async fn serve(connection: Connection, port: u16) -> Result<()> {
    let mut open = tokio::task::JoinSet::new();
    loop {
        let (send, receive) = connection.accept_bi().await?;
        open.spawn(async move {
            // Dropping the streams tells the browser that nobody answers.
            if let Ok(tcp) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
                join(tcp, send, receive).await;
            }
        });
        while open.try_join_next().is_some() {}
    }
}

async fn join(tcp: TcpStream, mut send: SendStream, mut receive: RecvStream) {
    let _ = tcp.set_nodelay(true);
    let (mut from, mut to) = tcp.into_split();
    let out = async {
        let _ = copy(&mut from, &mut send).await;
        let _ = send.finish();
    };
    let back = async {
        let _ = copy(&mut receive, &mut to).await;
        let _ = to.shutdown().await;
    };
    tokio::join!(out, back);
}

//! battleground-link: reach another machine's daemon over iroh (QUIC dialed
//! by public key, through NAT, relayed when it can't go direct) instead of ssh.
//!
//!   battleground-link id               this machine's id (made on first use)
//!   battleground-link allow <id>       let that machine connect to this one
//!   battleground-link serve            accept allowed machines (run on the remote)
//!   battleground-link proxy <id>       stdio ↔ that machine's daemon; use it as a
//!                                      host command, like `ssh host battleground-daemon proxy`
//!   battleground-link socks <id>       a local SOCKS5 proxy whose connections are
//!                                      made from that machine (its localhost,
//!                                      its DNS): for terminal-browser
//!
//! Every stream starts with one header line: `daemon` (the daemon protocol,
//! through `battleground-daemon proxy`, which starts the daemon if needed) or
//! `tcp HOST:PORT`, answered with one byte: 0 connected, 1 failed.

use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointId, SecretKey};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const ALPN: &[u8] = b"battleground/link/1";

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    match (arg(0), arg(1)) {
        (Some("id"), _) => println!("{}", secret_key()?.public()),
        (Some("allow"), Some(id)) => allow(id)?,
        (Some("serve"), _) => serve().await?,
        (Some("proxy"), Some(id)) => proxy(parse_id(id)?).await?,
        (Some("socks"), Some(id)) => {
            let port = match args.iter().position(|a| a == "--port") {
                Some(i) => args.get(i + 1).context("--port needs a number")?.parse()?,
                None => 0,
            };
            socks(parse_id(id)?, port).await?
        }
        _ => {
            eprintln!("usage: battleground-link id | allow <id> | serve | proxy <id> | socks <id> [--port N]");
            std::process::exit(2);
        }
    }
    Ok(())
}

fn parse_id(s: &str) -> Result<EndpointId> {
    EndpointId::from_str(s).map_err(|e| anyhow::anyhow!("bad id {s:?}: {e}"))
}

// ----- keys and the allow list -----

fn dir() -> PathBuf {
    battleground_proto::state_dir()
}

/// This machine's key, made on first use (`link.key`, owner-only).
fn secret_key() -> Result<SecretKey> {
    let path = dir().join("link.key");
    if let Ok(text) = std::fs::read_to_string(&path) {
        return SecretKey::from_str(text.trim()).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()));
    }
    std::fs::create_dir_all(dir())?;
    let key = SecretKey::generate();
    let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&path, hex)?;
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(key)
}

fn allowed() -> Vec<EndpointId> {
    std::fs::read_to_string(dir().join("link-allowed"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter_map(|id| EndpointId::from_str(id).ok())
        .collect()
}

fn allow(id: &str) -> Result<()> {
    let id = parse_id(id)?;
    if allowed().contains(&id) {
        println!("{id} is already allowed");
        return Ok(());
    }
    std::fs::create_dir_all(dir())?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir().join("link-allowed"))?;
    std::io::Write::write_all(&mut f, format!("{id}\n").as_bytes())?;
    println!("allowed {id}");
    Ok(())
}

async fn endpoint(accept: bool) -> Result<Endpoint> {
    let b = Endpoint::builder(presets::N0).secret_key(secret_key()?);
    let b = if accept { b.alpns(vec![ALPN.to_vec()]) } else { b };
    b.bind().await.map_err(|e| anyhow::anyhow!("iroh: {e}"))
}

// ----- serve -----

async fn serve() -> Result<()> {
    let ep = endpoint(true).await?;
    ep.online().await;
    eprintln!("battleground-link serving as {}", ep.id());
    while let Some(incoming) = ep.accept().await {
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => return eprintln!("incoming: {e}"),
            };
            let who = conn.remote_id();
            // Re-read each time, so `allow` takes effect without a restart.
            if !allowed().contains(&who) {
                eprintln!("refused {who} (not in link-allowed)");
                conn.close(1u32.into(), b"not allowed");
                return;
            }
            eprintln!("connected: {who}");
            while let Ok((send, recv)) = conn.accept_bi().await {
                tokio::spawn(async move {
                    if let Err(e) = serve_stream(send, recv).await {
                        eprintln!("stream: {e:#}");
                    }
                });
            }
            eprintln!("disconnected: {who}");
        });
    }
    Ok(())
}

async fn serve_stream(mut send: SendStream, mut recv: RecvStream) -> Result<()> {
    let header = read_line(&mut recv).await?;
    match header.split_once(' ') {
        None if header == "daemon" => {
            let exe = std::env::current_exe()?.with_file_name("battleground-daemon");
            let exe = if exe.exists() { exe } else { "battleground-daemon".into() };
            let mut child = tokio::process::Command::new(exe)
                .arg("proxy")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .context("start battleground-daemon proxy")?;
            let (cin, cout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
            pipe(recv, send, cout, cin).await;
            Ok(())
        }
        Some(("tcp", target)) => match TcpStream::connect(target).await {
            Ok(tcp) => {
                eprintln!("tcp {target}");
                send.write_all(&[0]).await?;
                let (r, w) = tcp.into_split();
                pipe(recv, send, r, w).await;
                Ok(())
            }
            Err(e) => {
                send.write_all(&[1]).await?;
                let _ = send.finish();
                bail!("connect {target}: {e}")
            }
        },
        _ => bail!("unknown stream {header:?}"),
    }
}

/// Copy both ways until either side is done.
async fn pipe(
    mut from_peer: impl AsyncRead + Unpin,
    mut to_peer: SendStream,
    mut from_local: impl AsyncRead + Unpin,
    mut to_local: impl AsyncWrite + Unpin,
) {
    let up = async {
        let _ = tokio::io::copy(&mut from_peer, &mut to_local).await;
        let _ = to_local.shutdown().await;
    };
    let down = async {
        let _ = tokio::io::copy(&mut from_local, &mut to_peer).await;
        let _ = to_peer.finish();
    };
    tokio::join!(up, down);
}

async fn read_line(r: &mut RecvStream) -> Result<String> {
    let mut line = Vec::new();
    loop {
        let mut b = [0u8; 1];
        r.read_exact(&mut b).await.context("stream ended before its header")?;
        if b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
        if line.len() > 512 {
            bail!("header too long");
        }
    }
    Ok(String::from_utf8(line)?)
}

async fn connect(id: EndpointId) -> Result<(Endpoint, Connection)> {
    let ep = endpoint(false).await?;
    let conn = ep.connect(id, ALPN).await.map_err(|e| anyhow::anyhow!("connect to {id}: {e}"))?;
    Ok((ep, conn))
}

// ----- proxy -----

async fn proxy(id: EndpointId) -> Result<()> {
    let (_ep, conn) = connect(id).await?;
    let (mut send, recv) = conn.open_bi().await?;
    send.write_all(b"daemon\n").await?;
    pipe(recv, send, tokio::io::stdin(), tokio::io::stdout()).await;
    conn.close(0u32.into(), b"done");
    Ok(())
}

// ----- socks -----

async fn socks(id: EndpointId, port: u16) -> Result<()> {
    let (_ep, conn) = connect(id).await?;
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    // The port on stdout (first line), so a caller can pass it on.
    println!("{}", listener.local_addr()?.port());
    eprintln!("SOCKS5 on {} → connections made from {id}", listener.local_addr()?);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (tcp, _) = accepted?;
                let conn = conn.clone();
                tokio::spawn(async move {
                    if let Err(e) = socks_client(tcp, conn).await {
                        eprintln!("socks: {e:#}");
                    }
                });
            }
            reason = conn.closed() => bail!("link closed: {reason}"),
        }
    }
}

/// One SOCKS5 client: no auth, CONNECT only. Names are resolved remotely.
async fn socks_client(mut tcp: TcpStream, conn: Connection) -> Result<()> {
    let mut head = [0u8; 2];
    tcp.read_exact(&mut head).await?;
    if head[0] != 5 {
        bail!("not SOCKS5");
    }
    let mut methods = vec![0u8; head[1] as usize];
    tcp.read_exact(&mut methods).await?;
    tcp.write_all(&[5, 0]).await?;
    let mut req = [0u8; 4];
    tcp.read_exact(&mut req).await?;
    if req[1] != 1 {
        tcp.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        bail!("only CONNECT is supported");
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            tcp.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        3 => {
            let mut n = [0u8; 1];
            tcp.read_exact(&mut n).await?;
            let mut name = vec![0u8; n[0] as usize];
            tcp.read_exact(&mut name).await?;
            String::from_utf8(name)?
        }
        4 => {
            let mut a = [0u8; 16];
            tcp.read_exact(&mut a).await?;
            format!("[{}]", std::net::Ipv6Addr::from(a))
        }
        t => bail!("bad address type {t}"),
    };
    let mut p = [0u8; 2];
    tcp.read_exact(&mut p).await?;
    let target = format!("{host}:{}", u16::from_be_bytes(p));

    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(format!("tcp {target}\n").as_bytes()).await?;
    let mut ok = [1u8; 1];
    recv.read_exact(&mut ok).await?;
    if ok[0] != 0 {
        tcp.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        bail!("{target}: refused on the other side");
    }
    tcp.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    let (r, w) = tcp.into_split();
    pipe(recv, send, r, w).await;
    Ok(())
}

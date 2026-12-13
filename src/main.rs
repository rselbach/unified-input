mod discovery;
mod input;
mod lock;
mod pair;
mod paths;
mod session;
mod tls;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod wayland;

// Exercise portal geometry and scroll math on macOS builders too.
#[cfg(all(test, target_os = "macos"))]
#[path = "wayland/barriers.rs"]
mod barriers;
#[cfg(all(test, target_os = "macos"))]
#[path = "wayland/scroll.rs"]
mod scroll;

use anyhow::{Context, Result};
use discovery::Endpoint;
use input::{Platform, Side};
use session::End;
use std::time::Duration;
use tokio::{
    signal::unix::{SignalKind, signal},
    time::sleep,
};

const HELP: &str = "Share a keyboard, mouse and clipboard between two computers.

  unified-input pair    Pair with one computer on this network
  unified-input         Find the paired computer and start sharing";

async fn run(
    endpoint: Endpoint,
    side: Side,
    mut platform: impl Platform,
    mut events: session::Receiver,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    tokio::pin!(stop);
    loop {
        // Discard input while disconnected, but surface platform failures immediately.
        let connect = endpoint.connect();
        tokio::pin!(connect);
        let connection = loop {
            tokio::select! {
                _ = &mut stop => return Ok(()),
                result = &mut connect => break result,
                event = session::event(&mut events) => { event?; }
            }
        };
        match connection {
            Ok(socket) => {
                tracing::info!("peer connected");
                match session::run(&mut platform, &mut events, side, socket, &mut stop).await {
                    Ok(End::Shutdown) => return Ok(()),
                    Ok(End::Disconnected) => {
                        tracing::info!("peer disconnected, waiting to reconnect")
                    }
                    Ok(End::TimedOut) => {
                        tracing::info!("peer stopped responding, waiting to reconnect")
                    }
                    Err(error) if error.is::<session::PlatformStopped>() => return Err(error),
                    Err(error) => tracing::warn!("{error:#}"),
                }
            }
            Err(error) => tracing::warn!("connection failed: {error:#}"),
        }
        if endpoint.dials() {
            tokio::select! {
                _ = &mut stop => return Ok(()),
                _ = sleep(Duration::from_secs(1)) => (),
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let pairing = match (args.next(), args.next()) {
        (None, _) => false,
        (Some(cmd), None) if cmd == "pair" => true,
        (Some(cmd), None) if cmd == "--help" || cmd == "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        (Some(cmd), None) if cmd == "--version" || cmd == "-V" => {
            println!("unified-input {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => anyhow::bail!("{HELP}"),
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let path = paths::identity()?;
    let peer_path = path.with_file_name("peer");
    let state = paths::state()?;
    let _lock = lock::InstanceLock::acquire(&state.join("unified-input.lock"))?;
    let code = pairing.then(pair::prompt).transpose()?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let stop = async {
        tokio::select! {
            _ = interrupt.recv() => (),
            _ = terminate.recv() => (),
        }
    };
    let key = tls::identity(&path).with_context(|| format!("cannot open {}", path.display()))?;
    if let Some(code) = code {
        return tokio::select! {
            _ = stop => Ok(()),
            result = pair::run(key.public_key(), &peer_path, code) => result,
        };
    }
    let pair::Peer { key: peer, side } =
        pair::Peer::load(&peer_path).context("run `unified-input pair` on both computers first")?;
    #[cfg(target_os = "macos")]
    let (platform, events) = macos::start()?;
    #[cfg(target_os = "linux")]
    let (platform, events, worker) = wayland::start(state, false);
    let endpoint = Endpoint::new(&key, peer).await?;
    let session = run(endpoint, side, platform, events, stop);
    #[cfg(target_os = "linux")]
    let session = async {
        tokio::select! { result = worker => result, result = session => result }
    };
    session.await
}

mod discovery;
mod input;
mod lock;
mod pair;
mod paths;
mod position;
mod session;
mod tls;
mod update;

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
use input::Platform;
use position::Position;
use session::End;
use std::time::Duration;
use tokio::{
    signal::unix::{SignalKind, signal},
    time::sleep,
};

const HELP: &str = "Share a keyboard, mouse and clipboard between two computers.

  unified-input pair                     Pair with one computer on this network
  unified-input position                 Show the position saved here
  unified-input position SIDE [OFFSET]   Place the other computer relative to this one
  unified-input position reset           Remove the position saved here
  unified-input                          Find the paired computer and start sharing

Stop sharing and set the position on one computer. For example,
  unified-input position left 50%   Place its top halfway down this desktop

SIDE is left, right, top or bottom. Use signed logical pixels or a whole
percentage of this edge. Positive offsets move the other desktop down
(left/right) or right (top/bottom).
Omit OFFSET to share the full edge. Use 0 to align the tops or left edges.";

async fn run(
    endpoint: Endpoint,
    mut settings: session::Settings,
    mut platform: impl Platform,
    mut events: session::Receiver,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    tokio::pin!(stop);
    loop {
        // Discard input while disconnected, but surface platform failures immediately.
        platform.connection(None);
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
                let protocol = socket.get_ref().1.alpn_protocol();
                settings.legacy = protocol == Some(tls::LEGACY);
                settings.cursor_hints = protocol == Some(tls::PROTOCOL);
                match session::run(&mut platform, &mut events, &mut settings, socket, &mut stop)
                    .await
                {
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
    enum Command {
        Share,
        Pair,
        Show,
        Set(Option<Position>),
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let args: Vec<_> = args
        .iter()
        .map(|a| a.to_str().unwrap_or_default())
        .collect();
    #[cfg(target_os = "macos")]
    if args.as_slice() == ["--app"] {
        return macos::app::main().await;
    }
    if args.as_slice() == ["--updater"] {
        return update::protocol::main().await;
    }
    if let Some((&"update-tool", rest)) = args.split_first() {
        return update::tool::main(rest).await;
    }
    let command = match args.as_slice() {
        [] => Command::Share,
        ["pair"] => Command::Pair,
        ["position"] => Command::Show,
        ["position", "reset"] => Command::Set(None),
        ["--help" | "-h"] | ["position", "--help" | "-h"] => {
            println!("{HELP}");
            return Ok(());
        }
        ["position", side, offset @ ..] if offset.len() <= 1 => {
            Command::Set(Some(Position::parse(side, offset.first().copied())?))
        }
        ["--version" | "-V"] => {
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
    let load = || {
        pair::Peer::load(&peer_path)
            .context("cannot load peer, run `unified-input pair` on both computers first")
    };
    if let Command::Show = command {
        println!("{}", load()?.layout);
        return Ok(());
    }
    let state = paths::state()?;
    let _lock = lock::InstanceLock::acquire(&state.join("unified-input.lock"))?;
    if let Command::Set(position) = command {
        let mut peer = load()?;
        peer.layout.edit(position)?;
        peer.save(&peer_path)?;
        println!("{}", peer.layout);
        return Ok(());
    }
    let code = matches!(command, Command::Pair)
        .then(pair::prompt)
        .transpose()?;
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
    let pair::Peer { key: peer, layout } = load()?;
    #[cfg(target_os = "macos")]
    let (platform, events) = macos::start(None)?;
    #[cfg(target_os = "linux")]
    let (platform, events, worker) = wayland::start(state, false);
    let endpoint = Endpoint::new(&key, peer).await?;
    let session = run(
        endpoint,
        session::Settings::new(layout, peer_path),
        platform,
        events,
        stop,
    );
    #[cfg(target_os = "linux")]
    let session = async {
        tokio::select! { result = worker => result, result = session => result }
    };
    session.await
}

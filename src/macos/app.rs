//! One operation per child. The menu app owns the write end of stdin.
//! Closing it (including on a crash) cancels sharing or an invitation.
use crate::{
    discovery::Endpoint,
    input::{ScreenGeometry, Side},
    lock::InstanceLock,
    pair, paths,
    position::Position,
    session::{Connection, Settings},
    tls,
};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, Write};

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "lowercase")]
enum Request {
    Status,
    Share,
    Invite { side: Side },
    Join { code: String },
    Position { position: Option<Position> },
}

fn send(event: Value) {
    let _ = writeln!(io::stdout().lock(), "{event}");
}

fn connection(local: ScreenGeometry, remote: Option<Connection<'_>>) {
    match remote {
        Some(c) => send(json!({"local":local, "remote":c.screen, "peer":c.peer,
        "layout":c.layout, "monitors":c.monitors, "remoteMonitors":c.remote_monitors,"legacy":c.legacy})),
        None => send(json!({"waiting":true})),
    }
}

pub async fn main() -> Result<()> {
    if let Err(e) = request().await {
        send(json!({"error": format!("{e:#}")}));
        return Err(e);
    }
    Ok(())
}

async fn request() -> Result<()> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let request = serde_json::from_str(&line)?;
    let path = paths::identity()?;
    let file = path.with_file_name("peer");
    let load = || pair::Peer::load(&file).context("Cannot read saved pairing");
    if matches!(request, Request::Status) {
        let layout = file.try_exists()?.then(load).transpose()?.map(|p| p.layout);
        send(json!({"layout":layout}));
        return Ok(());
    }
    let _lock = InstanceLock::acquire(&paths::state()?.join("unified-input.lock"))?;
    if let Request::Position { position } = request {
        let mut peer = load()?;
        peer.layout.edit(position)?;
        peer.save(&file)?;
        send(json!({"layout":peer.layout}));
        return Ok(());
    }

    let (closed, stop) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = io::stdin().read_line(&mut String::new());
        let _ = closed.send(());
    });
    let key = tls::identity(&path)?;
    let (side, code) = match request {
        Request::Share => {
            let peer = load()?;
            send(json!({"layout":peer.layout}));
            #[cfg(not(test))]
            let (platform, events) = super::start(Some(connection))?;
            #[cfg(test)]
            let (platform, events) = test_desktop();
            let endpoint = Endpoint::new(&key, peer.key).await?;
            return crate::run(
                endpoint,
                Settings::new(peer.layout, file),
                platform,
                events,
                async {
                    let _ = stop.await;
                },
            )
            .await;
        }
        Request::Invite { side } => (Some(side), String::new()),
        Request::Join { code } => (None, code),
        _ => unreachable!(),
    };
    tokio::select! {
        _ = stop => Ok(()),
        result = pair::pair(key.public_key(), &file, side, code, |_, code| send(json!({"code":code}))) => {
            result?;
            send(json!({"layout":load()?.layout}));
            Ok(())
        }
    }
}

// macOS/test.sh uses the loopback discovery implementation and never touches
// the user's event tap, cursor, pasteboard or Accessibility permissions.
#[cfg(test)]
fn test_desktop() -> (impl crate::input::Platform, crate::session::Receiver) {
    use crate::input::*;
    struct Desktop {
        _events: Events,
    }
    impl Platform for Desktop {
        fn geometry(&self) -> ScreenGeometry {
            ScreenGeometry {
                x: 0,
                y: 0,
                width: 1440,
                height: 900,
            }
        }
        fn monitors(&self) -> Vec<Monitor> {
            [0, 720]
                .into_iter()
                .map(|x| Monitor {
                    id: x as u32 + 1,
                    bounds: ScreenGeometry {
                        x,
                        width: 720,
                        ..self.geometry()
                    },
                })
                .collect()
        }
        fn connection(&mut self, remote: Option<Connection<'_>>) {
            connection(self.geometry(), remote);
        }
        fn set_edge(&mut self, _: Option<crate::position::Edge>) {}
        fn capture(&mut self) -> bool {
            false
        }
        fn release(&mut self, _: Point) {}
        fn inject(&mut self, _: Input) {}
        fn set_clipboard(&mut self, _: Clipboard) {}
    }
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (Desktop { _events: tx }, rx)
}

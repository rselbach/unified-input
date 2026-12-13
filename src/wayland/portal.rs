use super::barriers::{
    BarrierSpec, Zone, build_barriers, compute_release_position, compute_zones_bounds,
    map_activation_position,
};
use super::{
    Backend, Capture, Event, Input, Result, Side, State, UnboundedReceiver, clipboard, eis,
};
use ashpd::desktop::{
    PersistMode, Session,
    clipboard::{Clipboard, IsClipboardSession},
    input_capture::{self as ic, ActivatedBarrier, Capabilities, InputCapture},
    remote_desktop::{DeviceType, RemoteDesktop, SelectDevicesOptions},
};
use futures_util::StreamExt;
use std::{num::NonZeroU32, path::Path, time::Duration};
use tokio::time::{Instant, sleep_until};

fn save(path: &Path, token: Option<&str>) -> std::io::Result<()> {
    if let Some(token) = token {
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        std::io::Write::write_all(&mut file, token.as_bytes())?;
        file.persist(path)?;
    }
    Ok(())
}

pub(super) async fn run(
    backend: &Backend,
    input: Option<UnboundedReceiver<Input>>,
    capture: UnboundedReceiver<Capture>,
) -> Result {
    // A private bus connection scopes signals and closes the session even if
    // shutdown cancels a pending authorization dialog.
    let connection = zbus::Connection::session().await?;
    let capture_path = backend.path.join("wayland-server.token");
    let desktop_path = backend.path.join("wayland-client.token");
    let portal = InputCapture::with_connection(connection.clone()).await?;
    let caps = Capabilities::Keyboard | Capabilities::Pointer;
    let outgoing = if portal.version() >= 2 {
        let session = portal.create_session2(Default::default()).await?;
        let opts = ic::StartOptions::default()
            .set_capabilities(caps)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(std::fs::read_to_string(&capture_path).ok());
        let response = portal.start(&session, None, opts).await?.response()?;
        if let Err(e) = save(&capture_path, response.restore_token()) {
            tracing::warn!("Cannot save input capture token: {e}");
        }
        session
    } else {
        let opts = ic::CreateSessionOptions::default().set_capabilities(caps);
        portal.create_session(None, opts).await?.0
    };

    // Picking an edge needs only the capture portal. Dropping the private
    // connection ends the activation before the pairing code is published.
    let Some(input) = input else {
        let source = portal.connect_to_eis(&outgoing, Default::default()).await?;
        let closed = outgoing.receive_closed().await?;
        tokio::pin!(closed);
        return tokio::select! {
            _ = closed.next() => Err("Input Capture session closed".into()),
            result = eis::run(source, backend, None) => result,
            result = barriers(backend, &portal, &outgoing, capture) => result,
        };
    };
    // Keep a single clipboard owner, independent of the current input direction.
    let desktop = RemoteDesktop::with_connection(connection.clone()).await?;
    let incoming = desktop.create_session(Default::default()).await?;
    let token = std::fs::read_to_string(&desktop_path).ok();
    let opts = SelectDevicesOptions::default()
        .set_devices(DeviceType::Keyboard | DeviceType::Pointer)
        .set_persist_mode(PersistMode::ExplicitlyRevoked)
        .set_restore_token(token.as_deref());
    desktop.select_devices(&incoming, opts).await?.response()?;
    let clip = clipboard::request(connection, &incoming).await;
    let response = desktop
        .start(&incoming, None, Default::default())
        .await?
        .response()?;
    if let Err(e) = save(&desktop_path, response.restore_token()) {
        tracing::warn!("Cannot save remote desktop token: {e}");
    }
    let source = portal.connect_to_eis(&outgoing, Default::default()).await?;
    let sink = desktop
        .connect_to_eis(&incoming, Default::default())
        .await?;
    let closed = outgoing.receive_closed().await?;
    tokio::pin!(closed);
    tokio::select! {
        _ = closed.next() => Err("Input Capture session closed".into()),
        result = eis::run(source, backend, None) => result,
        result = eis::run(sink, backend, Some(input)) => result,
        result = barriers(backend, &portal, &outgoing, capture) => result,
        result = monitor(backend, &incoming, clip.filter(|_| response.is_clipboard_enabled())) => result,
    }
}

async fn monitor<T: IsClipboardSession>(
    backend: &Backend,
    session: &Session<T>,
    clip: Option<Clipboard>,
) -> Result {
    if clip.is_none() {
        tracing::warn!("Clipboard access unavailable from the Wayland portal");
    }
    let closed = session.receive_closed().await?;
    tokio::pin!(closed);
    tokio::select! {
        _ = closed.next() => (),
        result = clipboard::run(clip, session, backend, backend.clipboard.clone()) => {
            if let Err(e) = result {
                tracing::warn!("Clipboard disabled: {e}");
            }
            closed.next().await;
        }
    }
    Err("Wayland portal session closed".into())
}

async fn configure(
    backend: &Backend,
    portal: &InputCapture,
    session: &Session<InputCapture>,
    sides: &[Side],
) -> Result<Vec<BarrierSpec>> {
    let reply = portal
        .zones(session, Default::default())
        .await?
        .response()?;
    let zones: Vec<_> = reply
        .regions()
        .iter()
        .map(|r| Zone {
            x: r.x_offset(),
            y: r.y_offset(),
            width: r.width(),
            height: r.height(),
        })
        .collect();
    let bounds = compute_zones_bounds(&zones).ok_or("invalid portal zone bounds")?;
    backend.zones.set(bounds);
    let mut specs = build_barriers(&zones, sides);
    let fences: Vec<_> = specs
        .iter()
        .filter_map(|b| {
            Some(ic::Barrier::new(
                NonZeroU32::new(b.id)?,
                (b.x1, b.y1, b.x2, b.y2),
            ))
        })
        .collect();
    let reply = portal
        .set_pointer_barriers(session, &fences, reply.zone_set(), Default::default())
        .await?
        .response()?;
    specs.retain(|b| !reply.failed_barriers().iter().any(|id| id.get() == b.id));
    if !specs.is_empty() {
        portal.enable(session, Default::default()).await?;
    }
    Ok(specs)
}

fn capture_lost(backend: &Backend) {
    if backend.state.replace(State::Local) == State::Remote {
        backend.emit(Event::CaptureLost);
    }
}

async fn barriers(
    backend: &Backend,
    portal: &InputCapture,
    session: &Session<InputCapture>,
    mut commands: UnboundedReceiver<Capture>,
) -> Result {
    let changed = portal.receive_zones_changed().await?;
    let activated = portal.receive_activated().await?;
    let deactivated = portal.receive_deactivated().await?;
    let disabled = portal.receive_disabled().await?;
    tokio::pin!(changed, activated, deactivated, disabled);
    let mut sides = Vec::new();
    let mut specs = Vec::new();
    let mut active = None;
    let mut enabled = false;
    let mut retry = None;
    let mut pending = false;
    let mut check = None;
    loop {
        tokio::select! {
            Some(command) = commands.recv() => match command {
                Capture::Edges(new) if sides != new => {
                    sides = new;
                    pending = true;
                }
                Capture::Edges(_) => (),
                Capture::Release((x, y)) => {
                    let captured = backend.state.get() != State::Local;
                    if !captured && let Some(id) = active.take() {
                        check = None;
                        let pos = compute_release_position(x, y, &specs);
                        let opts = ic::ReleaseOptions::default()
                            .set_activation_id(id)
                            .set_cursor_position(pos);
                        portal.release(session, opts).await?;
                    }
                }
            },
            Some(_) = changed.next() => pending = true,
            Some(e) = activated.next() => {
                active = Some(e.activation_id());
                let id = match e.barrier_id() {
                    Some(ActivatedBarrier::Barrier(id)) => Some(id.get()),
                    _ => None,
                };
                let pos = e.cursor_position().map(|(x, y)| (x.into(), y.into()));

                let (x, y) = map_activation_position(pos, id, &specs, backend.zones.get());
                backend.state.set(State::Activated);
                backend.emit(Event::Position((x, y)));
                // Release if the peer disconnected during activation.
                check = Some(Instant::now() + Duration::from_millis(500));
            }
            Some(e) = deactivated.next() => {
                if active == Some(e.activation_id()) {
                    active = None;
                    check = None;
                    capture_lost(backend);
                }
            }
            Some(_) = disabled.next() => {
                active = None;
                enabled = false;
                check = None;
                capture_lost(backend);
                retry = Some(Instant::now() + Duration::from_secs(1));
            }
            _ = sleep_until(retry.unwrap_or_else(Instant::now)), if retry.is_some() => {
                retry = None;
                pending = true;
            }
            _ = sleep_until(check.unwrap_or_else(Instant::now)), if check.is_some() => {
                check = None;
                if backend.state.get() == State::Activated && let Some(id) = active.take() {
                    backend.state.set(State::Local);
                    let opts = ic::ReleaseOptions::default().set_activation_id(id);
                    portal.release(session, opts).await?;
                }
            }
        }
        if pending && active.is_none() && retry.is_none() {
            if enabled {
                portal.disable(session, Default::default()).await?;
                enabled = false;
                retry = Some(Instant::now() + Duration::from_secs(1));
            } else {
                specs = configure(backend, portal, session, &sides).await?;
                enabled = !specs.is_empty();
                pending = false;
            }
        }
    }
}

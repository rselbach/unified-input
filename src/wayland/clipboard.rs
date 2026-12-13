use super::{Backend, Event, Result};
use crate::input::{CLIPBOARD_LIMIT, Clipboard as Data};
use ashpd::desktop::{
    Session,
    clipboard::{Clipboard, IsClipboardSession, SetSelectionOptions},
};
use futures_util::StreamExt;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::unix::pipe,
    sync::watch,
    time::timeout,
};

const PNG: &str = "image/png";
const TEXT: &[&str] = &["text/plain;charset=utf-8", "text/plain"];

pub(super) async fn request<T: IsClipboardSession>(
    connection: zbus::Connection,
    session: &Session<T>,
) -> Option<Clipboard> {
    let portal = Clipboard::with_connection(connection).await.ok()?;
    portal.request(session, Default::default()).await.ok()?;
    Some(portal)
}

async fn read<T: IsClipboardSession>(
    portal: &Clipboard,
    session: &Session<T>,
    mime: &str,
) -> Result<Data> {
    let fd = portal.selection_read(session, mime).await?;
    let mut reader = pipe::Receiver::from_owned_fd(fd.into())?.take(CLIPBOARD_LIMIT as u64 + 1);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await?;
    if bytes.len() > CLIPBOARD_LIMIT {
        return Err("clipboard too large".into());
    }
    let data = if mime == PNG {
        Data::Png(bytes.into())
    } else {
        Data::Text {
            text: String::from_utf8(bytes)?
                .trim_end_matches('\0')
                .replace("\r\n", "\n"),
            html: None,
        }
    };
    if !data.valid() {
        return Err("unsupported clipboard data".into());
    }
    Ok(data)
}

async fn write<T: IsClipboardSession>(
    portal: &Clipboard,
    session: &Session<T>,
    mime: &str,
    serial: u32,
    data: &Data,
) -> Result {
    let bytes = match data {
        Data::Png(bytes) if mime == PNG => bytes.as_ref(),
        Data::Text { text, .. } if TEXT.contains(&mime) => text.as_bytes(),
        _ => return Err("unsupported clipboard format".into()),
    };
    let fd = portal.selection_write(session, serial).await?;
    pipe::Sender::from_owned_fd(fd.into())?
        .write_all(bytes)
        .await?;
    Ok(())
}

pub(super) async fn run<T: IsClipboardSession>(
    portal: Option<Clipboard>,
    session: &Session<T>,
    backend: &Backend,
    mut changes: watch::Receiver<Option<Data>>,
) -> Result {
    let Some(portal) = portal else {
        return std::future::pending().await;
    };
    let owners = portal.receive_selection_owner_changed::<T>().await?;
    let transfers = portal.receive_selection_transfer::<T>().await?;
    tokio::pin!(owners, transfers);
    let mut offered = None;
    let deadline = Duration::from_secs(5);
    loop {
        tokio::select! {
            result = changes.changed() => {
                result?;
                let Some(data) = changes.borrow_and_update().clone() else { continue };
                let types = match data {
                    Data::Png(_) => &[PNG][..],
                    Data::Text { .. } => TEXT,
                };
                let opts = SetSelectionOptions::default().set_mime_types(types);
                match portal.set_selection(session, opts).await {
                    Ok(()) => offered = Some(data),
                    Err(e) => tracing::warn!("Could not claim clipboard: {e}"),
                }
            }
            Some((_, owner)) = owners.next() => {
                if owner.session_is_owner() == Some(true) { continue; }
                offered = None;
                for mime in std::iter::once(PNG).chain(TEXT.iter().copied()) {
                    if !owner.mime_types().iter().any(|s| s == mime) { continue; }
                    let transfer = read(&portal, session, mime);
                    let Ok(Ok(data)) = timeout(deadline, transfer).await else { continue };
                    if !changes.has_changed().unwrap_or(true) {
                        backend.emit(Event::Clipboard(data));
                    }
                    break;
                }
            }
            Some((_, mime, serial)) = transfers.next() => {
                let success = if let Some(data) = &offered {
                    let transfer = write(&portal, session, &mime, serial, data);
                    matches!(timeout(deadline, transfer).await, Ok(Ok(())))
                } else {
                    false
                };
                portal.selection_write_done(session, serial, success).await?;
            }
        }
    }
}

use crate::input::{CLIPBOARD_LIMIT, Clipboard, Event, Events};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSPasteboard;
use objc2_foundation::{NSData, NSString};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

const TEXT: &str = "public.utf8-plain-text";
const PNG: &str = "public.png";
const HTML: &str = "public.html";

fn read(board: &NSPasteboard) -> Option<Clipboard> {
    let read = |format: &str, limit| {
        board
            .dataForType(&NSString::from_str(format))
            .filter(|data| data.len() <= limit)
            .map(|data| data.to_vec())
    };
    if let Some(bytes) = read(PNG, CLIPBOARD_LIMIT) {
        return Some(Clipboard::Png(bytes.into()));
    }
    let text = String::from_utf8(read(TEXT, CLIPBOARD_LIMIT)?).ok()?;
    let html = read(HTML, CLIPBOARD_LIMIT - text.len()).and_then(|v| String::from_utf8(v).ok());
    Some(Clipboard::Text { text, html })
}

pub struct Pasteboard {
    generation: Arc<Mutex<isize>>,
    stop: mpsc::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl Pasteboard {
    pub fn start(events: Events) -> std::io::Result<Self> {
        let (stop, rx) = mpsc::channel();
        let initial = autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount());
        let generation = Arc::new(Mutex::new(initial));
        let last = generation.clone();
        let worker = thread::Builder::new()
            .name("macos-pasteboard".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(200))
                {
                    autoreleasepool(|_| {
                        let board = NSPasteboard::generalPasteboard();
                        let mut generation = last.lock().unwrap();
                        let before = board.changeCount();
                        if std::mem::replace(&mut *generation, before) == before {
                            return;
                        }
                        drop(generation);
                        if let Some(data) = read(&board)
                            && board.changeCount() == before
                        {
                            let _ = events.send(Event::Clipboard(data));
                        }
                    });
                }
            })?;
        Ok(Self {
            generation,
            stop,
            worker: Some(worker),
        })
    }

    pub fn write(&self, data: Clipboard) {
        autoreleasepool(|_| {
            let board = NSPasteboard::generalPasteboard();
            let write = |format: &str, bytes: &[u8]| {
                board.setData_forType(
                    Some(&NSData::with_bytes(bytes)),
                    &NSString::from_str(format),
                );
            };
            // Suppress only our own ownership change.
            let mut last = self.generation.lock().unwrap();
            *last = board.clearContents();
            match data {
                Clipboard::Text { text, html } => {
                    write(TEXT, text.as_bytes());
                    if let Some(html) = html {
                        write(HTML, html.as_bytes());
                    }
                }
                Clipboard::Png(bytes) => write(PNG, &bytes),
            }
        })
    }
}
impl Drop for Pasteboard {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

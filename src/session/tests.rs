use super::*;
use crate::Endpoint;
use p256::{SecretKey, elliptic_curve::rand_core::OsRng};
use std::future::pending;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TROY: ScreenGeometry = ScreenGeometry {
    x: -100,
    y: 0,
    width: 100,
    height: 50,
};
const ABED: ScreenGeometry = ScreenGeometry {
    x: 0,
    y: -50,
    width: 200,
    height: 100,
};
const PRESS: Input = Input::Key {
    code: 30,
    down: true,
};

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Side(Option<Side>),
    Capture,
    Release(Point),
    Inject(Input),
    Clipboard(Clipboard),
}

struct Desktop {
    geometry: ScreenGeometry,
    actions: mpsc::UnboundedSender<Action>,
    cursor_idle: bool,
}
impl Desktop {
    fn new(geometry: ScreenGeometry) -> (Self, mpsc::UnboundedReceiver<Action>) {
        let (actions, rx) = mpsc::unbounded_channel();
        (
            Self {
                geometry,
                actions,
                cursor_idle: false,
            },
            rx,
        )
    }
    fn record(&self, a: Action) {
        let _ = self.actions.send(a);
    }
}
impl Platform for Desktop {
    fn geometry(&self) -> ScreenGeometry {
        self.geometry
    }
    fn set_edge(&mut self, edge: Option<Edge>) {
        self.record(Action::Side(edge.map(|e| e.side)));
    }
    fn set_cursor_idle(&mut self, idle: bool) {
        self.cursor_idle = idle;
    }
    fn capture(&mut self) -> bool {
        self.record(Action::Capture);
        true
    }
    fn release(&mut self, p: Point) {
        self.record(Action::Release(p));
    }
    fn inject(&mut self, i: Input) {
        self.record(Action::Inject(i));
    }
    fn set_clipboard(&mut self, data: Clipboard) {
        self.record(Action::Clipboard(data));
    }
}

#[tokio::test]
async fn paired_hosts_share_input_and_clipboard_then_recover_after_disconnect() {
    let troy = SecretKey::random(&mut OsRng);
    let abed = SecretKey::random(&mut OsRng);
    let server = Endpoint::new(&troy, abed.public_key()).await.unwrap();
    let (a, mut log_a) = Desktop::new(TROY);
    let (tx_a, rx_a) = mpsc::unbounded_channel();
    let server = tokio::spawn(crate::run(
        server,
        Layout::paired(Side::Right).into(),
        a,
        rx_a,
        pending(),
    ));
    time::timeout(Duration::from_secs(20), async {
        for graceful in [true, false] {
            let (b, mut log_b) = Desktop::new(ABED);
            let (tx_b, rx_b) = mpsc::unbounded_channel();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let client = tokio::spawn(crate::run(
                Endpoint::new(&abed, troy.public_key()).await.unwrap(),
                Layout::paired(Side::Left).into(),
                b,
                rx_b,
                async { stopped.await.unwrap() },
            ));
            assert_eq!(log_a.recv().await, Some(Action::Side(Some(Side::Right))));
            assert_eq!(log_b.recv().await, Some(Action::Side(Some(Side::Left))));
            tx_b.send(Event::Position((0, -49))).unwrap();
            assert_eq!(log_b.recv().await, Some(Action::Capture));
            assert_eq!(
                log_a.recv().await,
                Some(Action::Inject(Input::Enter((-1, 0))))
            );
            tx_b.send(Event::Input(PRESS)).unwrap();
            assert_eq!(log_a.recv().await, Some(Action::Inject(PRESS)));
            tx_b.send(Event::Motion(-12, 0)).unwrap();
            assert_eq!(
                log_a.recv().await,
                Some(Action::Inject(Input::Move((-13, 0))))
            );
            tx_b.send(Event::Motion(13, 0)).unwrap();
            assert_eq!(log_b.recv().await, Some(Action::Release((1, -49))));
            assert_eq!(log_a.recv().await, Some(Action::Inject(Input::Leave)));
            let copy = Clipboard::Text {
                text: "Troy & Abed 🌅".into(),
                html: None,
            };
            tx_a.send(Event::Clipboard(copy.clone())).unwrap();
            assert_eq!(log_b.recv().await, Some(Action::Clipboard(copy)));
            let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
            png.resize(CLIPBOARD_LIMIT, 0);
            let image = Clipboard::Png(png.into());
            tx_b.send(Event::Clipboard(image.clone())).unwrap();
            assert_eq!(log_a.recv().await, Some(Action::Clipboard(image)));

            tx_a.send(Event::Input(PRESS)).unwrap();
            tx_a.send(Event::Position((-2, 10))).unwrap();
            tx_a.send(Event::Position((-1, 10))).unwrap();
            assert_eq!(log_a.recv().await, Some(Action::Capture));
            assert_eq!(
                log_b.recv().await,
                Some(Action::Inject(Input::Enter((0, -29))))
            );
            tx_a.send(Event::Motion(20, 0)).unwrap();
            assert_eq!(
                log_b.recv().await,
                Some(Action::Inject(Input::Move((20, -29))))
            );
            let press = Input::Button {
                button: 1,
                down: true,
            };
            let release = Input::Button {
                button: 1,
                down: false,
            };
            for event in [
                Event::Input(PRESS),
                Event::Input(Input::Wheel(-120, 240)),
                Event::Input(press),
                Event::Motion(-25, 4),
                Event::Input(release),
                Event::Motion(-1, 0),
            ] {
                tx_a.send(event).unwrap();
            }
            for input in [
                PRESS,
                Input::Wheel(-120, 240),
                press,
                Input::Move((0, -25)),
                release,
                Input::Leave,
            ] {
                assert_eq!(log_b.recv().await, Some(Action::Inject(input)));
            }
            assert_eq!(log_a.recv().await, Some(Action::Release((-2, 12))));
            tx_a.send(Event::Position((-1, 0))).unwrap();
            tx_a.send(Event::Input(PRESS)).unwrap();
            assert_eq!(log_a.recv().await, Some(Action::Capture));
            assert_eq!(
                log_b.recv().await,
                Some(Action::Inject(Input::Enter((0, -49))))
            );
            assert_eq!(log_b.recv().await, Some(Action::Inject(PRESS)));
            if graceful {
                stop.send(()).unwrap();
                client.await.unwrap().unwrap();
            } else {
                client.abort();
            }
            assert_eq!(log_b.recv().await, Some(Action::Inject(Input::Leave)));
            assert_eq!(log_a.recv().await, Some(Action::Release(TROY.center())));
            assert_eq!(log_a.recv().await, Some(Action::Side(None)));
        }
    })
    .await
    .unwrap();
    server.abort();
}

#[test]
fn each_edge_maps_to_its_opposite_and_returns_inside() {
    use Side::*;
    for (side, start, enter, back) in [
        (Left, (-100, 0), (199, -49), (-99, 0)),
        (Right, (-1, 49), (0, 49), (-2, 49)),
        (Top, (-100, 0), (1, 49), (-100, 1)),
        (Bottom, (-1, 49), (199, -50), (-1, 48)),
    ] {
        assert_eq!(
            side.distance(TROY, i32::from(start.0), i32::from(start.1)),
            0
        );
        assert_eq!(side.entry(TROY, ABED, start, 0), enter);
        assert_eq!(side.opposite().entry(ABED, TROY, enter, 1), back);
    }
}

#[test]
fn reject_unsolicited_input_and_invalid_displays() {
    let (mut a, mut log) = Desktop::new(TROY);
    let mut session = Session::new(&mut a, Layout::paired(Side::Top));
    session.announced = ScreenGeometry::default();
    assert!(session.receive(Message::Input(0, PRESS)).is_err());
    assert!(
        session
            .receive(Message::Input(2, Input::Enter((0, 0))))
            .is_err()
    );
    assert!(
        session
            .receive(Message::Screen(
                ScreenGeometry { width: 0, ..ABED },
                Layout::paired(Side::Bottom)
            ))
            .is_err()
    );
    assert!(
        session
            .receive(Message::Screen(ABED, Layout::paired(Side::Top)))
            .is_err()
    );
    assert!(log.try_recv().is_err());
    session
        .receive(Message::Screen(ABED, Layout::paired(Side::Bottom)))
        .unwrap();
    // EIS has resumed, but its shape event is still queued behind the pointer.
    assert!(session.local(Event::Position((-1, 0))).is_none());
    session.local(Event::ShapeChanged(TROY));
    assert!(session.local(Event::Position((-1, 0))).is_some());
}

#[tokio::test]
async fn shutdown_sends_tls_close_and_abrupt_eof_discards_partial_input() {
    let troy = SecretKey::random(&mut OsRng);
    let abed = SecretKey::random(&mut OsRng);
    let accept = crate::tls::Pair::new(&troy, abed.public_key())
        .unwrap()
        .server()
        .unwrap();
    let dial = crate::tls::Pair::new(&abed, troy.public_key())
        .unwrap()
        .client()
        .unwrap();
    for graceful in [true, false] {
        let (a, b) = tokio::io::duplex(16384);
        let (socket, mut peer) = tokio::try_join!(
            accept.accept(a),
            dial.connect("greendale".try_into().unwrap(), b)
        )
        .unwrap();
        let (mut desktop, mut log) = Desktop::new(TROY);
        let (_tx, mut events) = mpsc::unbounded_channel();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let mut settings = Settings::from(Layout::paired(Side::Right));
        settings.legacy = true;
        let session = run(&mut desktop, &mut events, &mut settings, socket, async {
            let _ = stopped.await;
        });
        let activity = async {
            let frame =
                postcard::to_stdvec(&Message::Screen(ABED, Layout::paired(Side::Left))).unwrap();
            peer.write_u32(frame.len() as u32).await.unwrap();
            peer.write_all(&frame).await.unwrap();
            peer.flush().await.unwrap();
            assert_eq!(log.recv().await, Some(Action::Side(Some(Side::Right))));
            if graceful {
                stop.send(()).unwrap();
                // rustls reports UnexpectedEof here if we only drop the socket.
                peer.read_to_end(&mut Vec::new()).await.unwrap();
            } else {
                // A complete payload with a longer declared size must never be applied.
                peer.write_u32(frame.len() as u32 + 1).await.unwrap();
                peer.write_all(&frame).await.unwrap();
                peer.flush().await.unwrap();
                peer.get_mut().0.shutdown().await.unwrap();
            }
            assert_eq!(log.recv().await, Some(Action::Side(None)));
        };
        let (result, ()) = time::timeout(Duration::from_secs(2), async {
            tokio::join!(session, activity)
        })
        .await
        .unwrap();
        assert_eq!(
            result.unwrap(),
            if graceful {
                End::Shutdown
            } else {
                End::Disconnected
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_does_not_wait_forever_for_a_blocked_write() {
    let (mut desktop, _) = Desktop::new(TROY);
    let (_tx, mut events) = mpsc::unbounded_channel();
    let (socket, mut peer) = tokio::io::duplex(1);
    let stop = async {
        peer.read_u8().await.unwrap();
    };
    let mut settings = Settings::from(Layout::paired(Side::Right));
    settings.legacy = true;
    let session = run(&mut desktop, &mut events, &mut settings, socket, stop);
    assert_eq!(
        time::timeout(Duration::from_secs(1), session)
            .await
            .unwrap()
            .unwrap(),
        End::Shutdown
    );
}

#[tokio::test(start_paused = true)]
async fn stalled_peer_cannot_hold_capture() {
    let (mut a, mut log) = Desktop::new(TROY);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (socket, mut peer) = tokio::io::duplex(1024);
    let frame = postcard::to_stdvec(&Message::Screen(ABED, Layout::paired(Side::Left))).unwrap();
    peer.write_u32(frame.len() as u32).await.unwrap();
    peer.write_all(&frame).await.unwrap();
    let activity = async {
        assert_eq!(log.recv().await, Some(Action::Side(Some(Side::Right))));
        tx.send(Event::Position((-1, 0))).unwrap();
        assert_eq!(log.recv().await, Some(Action::Capture));
        assert_eq!(log.recv().await, Some(Action::Release(TROY.center())));
    };
    let mut settings = Settings::from(Layout::paired(Side::Right));
    settings.legacy = true;
    let (result, ()) = tokio::join!(
        run(&mut a, &mut rx, &mut settings, socket, pending()),
        activity
    );
    assert_eq!(result.unwrap(), End::TimedOut);
}

#[tokio::test]
async fn reject_oversized_frames_before_reading_payload() {
    let (mut a, _) = Desktop::new(TROY);
    let (_tx, mut rx) = mpsc::unbounded_channel();
    let (socket, mut peer) = tokio::io::duplex(64);
    peer.write_u32(FRAME_LIMIT as u32 + 1).await.unwrap();
    let result = run(
        &mut a,
        &mut rx,
        &mut Layout::paired(Side::Left).into(),
        socket,
        pending(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        result.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::InvalidData
    );
}

#[test]
fn simultaneous_crossings_converge_and_late_frames_are_ignored() {
    let (mut a, mut log_a) = Desktop::new(TROY);
    let (mut b, mut log_b) = Desktop::new(ABED);
    let mut a = Session::new(&mut a, Layout::paired(Side::Right));
    let mut b = Session::new(&mut b, Layout::paired(Side::Left));
    a.receive(Message::Screen(ABED, b.layout)).unwrap();
    b.receive(Message::Screen(TROY, a.layout)).unwrap();
    assert_eq!(log_a.try_recv().unwrap(), Action::Side(Some(Side::Right)));
    assert_eq!(log_b.try_recv().unwrap(), Action::Side(Some(Side::Left)));
    let east = a.local(Event::Position((-1, 0))).unwrap();
    let west = b.local(Event::Position((0, 0))).unwrap();
    let late = b.local(Event::Input(PRESS)).unwrap();
    a.receive(west).unwrap();
    b.receive(east).unwrap();
    a.receive(late).unwrap();
    assert_eq!(a.turn, b.turn);
    assert_eq!(log_a.try_recv().unwrap(), Action::Capture);
    assert!(log_a.try_recv().is_err());
    assert_eq!(log_b.try_recv().unwrap(), Action::Capture);
    assert_eq!(log_b.try_recv().unwrap(), Action::Release(ABED.center()));
    assert_eq!(
        log_b.try_recv().unwrap(),
        Action::Inject(Input::Enter((0, -49)))
    );
    let stale = a.local(Event::Input(PRESS)).unwrap();
    a.receive(b.local(Event::Position((0, 0))).unwrap())
        .unwrap();
    b.receive(stale).unwrap();
    assert_eq!(a.focus, Focus::Receiving);
    assert!(matches!(b.focus, Focus::Sending { .. }));
    assert_eq!(log_a.try_recv().unwrap(), Action::Release(TROY.center()));
    a.receive(b.local(Event::CaptureLost).unwrap()).unwrap();
    assert_eq!(a.focus, Focus::Local);
    assert_eq!(b.focus, Focus::Local);
}

#[tokio::test]
async fn one_host_positions_both_and_only_the_overlap_allows_crossing() {
    let (mut a, mut log_a) = Desktop::new(ScreenGeometry { height: 80, ..TROY });
    let (mut b, mut log_b) = Desktop::new(ABED);
    let (tx_a, mut rx_a) = mpsc::unbounded_channel();
    let (tx_b, mut rx_b) = mpsc::unbounded_channel();
    let (left, right) = tokio::io::duplex(1024);
    let layout = Layout {
        position: Some(crate::position::Position::parse("left", Some("50%")).unwrap()),
        ..Layout::paired(Side::Top)
    };
    let activity = async {
        assert_eq!(log_a.recv().await, Some(Action::Side(Some(Side::Right))));
        assert_eq!(log_b.recv().await, Some(Action::Side(Some(Side::Left))));
        // Abed's top half has no neighbor. The first shared row is y = 0.
        tx_b.send(Event::Position((0, -1))).unwrap();
        tx_b.send(Event::Position((0, 0))).unwrap();
        assert_eq!(log_b.recv().await, Some(Action::Capture));
        assert_eq!(
            log_a.recv().await,
            Some(Action::Inject(Input::Enter((-1, 0))))
        );
        // Troy extends below Abed. Moving right there stays on Troy.
        tx_b.send(Event::Motion(1, 50)).unwrap();
        assert_eq!(
            log_a.recv().await,
            Some(Action::Inject(Input::Move((-1, 50))))
        );
        tx_b.send(Event::Motion(1, -1)).unwrap();
        assert_eq!(log_b.recv().await, Some(Action::Release((1, 49))));
        assert_eq!(log_a.recv().await, Some(Action::Inject(Input::Leave)));

        tx_a.send(Event::Position((-1, 50))).unwrap();
        tx_a.send(Event::Position((-1, 22))).unwrap();
        assert_eq!(log_a.recv().await, Some(Action::Capture));
        assert_eq!(
            log_b.recv().await,
            Some(Action::Inject(Input::Enter((0, 22))))
        );
        tx_a.send(Event::Motion(-1, 0)).unwrap();
        assert_eq!(log_a.recv().await, Some(Action::Release((-2, 22))));
        assert_eq!(log_b.recv().await, Some(Action::Inject(Input::Leave)));
    };
    let mut local = Layout::paired(Side::Bottom).into();
    let mut remote = layout.into();
    time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            result = run(&mut a, &mut rx_a, &mut local, left, pending()) => panic!("{result:?}"),
            result = run(&mut b, &mut rx_b, &mut remote, right, pending()) => panic!("{result:?}"),
            _ = activity => (),
        }
    })
    .await
    .unwrap();
}

#[test]
fn resizing_recalculates_offsets_and_releases_capture_if_overlap_disappears() {
    let (mut a, mut log) = Desktop::new(TROY);
    let mut session = Session::new(&mut a, Layout::paired(Side::Right));
    let mut peer = Layout::paired(Side::Left);
    peer.position = Some(crate::position::Position::parse("left", Some("-25%")).unwrap());
    session.receive(Message::Screen(ABED, peer)).unwrap();
    assert_eq!(log.try_recv().unwrap(), Action::Side(Some(Side::Right)));
    assert!(session.local(Event::Position((-1, 24))).is_none());
    assert!(matches!(
        session.local(Event::Position((-1, 25))),
        Some(Message::Input(_, Input::Enter((0, -50))))
    ));
    session
        .receive(Message::Screen(
            ScreenGeometry {
                height: 200,
                ..ABED
            },
            peer,
        ))
        .unwrap();
    assert_eq!(log.try_recv().unwrap(), Action::Capture);
    assert_eq!(log.try_recv().unwrap(), Action::Release(TROY.center()));
    assert_eq!(log.try_recv().unwrap(), Action::Side(None));
    assert!(session.local(Event::Position((-1, 49))).is_none());
    session.platform.geometry.height = 51;
    session.local(Event::ShapeChanged(session.platform.geometry));
    assert!(session.local(Event::Position((-1, 49))).is_none());
    assert!(matches!(
        session.local(Event::Position((-1, 50))),
        Some(Message::Input(_, Input::Enter((0, -50))))
    ));
}

#[test]
fn selected_monitors_route_only_the_chosen_edge_in_both_directions() {
    let mut local = Layout::paired(Side::Right);
    let mut position = crate::position::Position::parse("right", Some("0")).unwrap();
    position.monitors = Some([2, 3]);
    local.edit(Some(position)).unwrap();
    let (mut desktop, mut log) = Desktop::new(TROY);
    let mut session = Session::new(&mut desktop, local);
    session.legacy = false;
    session.monitors = vec![
        Monitor {
            id: 1,
            bounds: ScreenGeometry { height: 25, ..TROY },
        },
        Monitor {
            id: 2,
            bounds: ScreenGeometry {
                y: 25,
                height: 25,
                ..TROY
            },
        },
    ];
    let peer = Layout::paired(Side::Left);
    let remote = vec![
        Monitor {
            id: 3,
            bounds: ScreenGeometry { height: 50, ..ABED },
        },
        Monitor {
            id: 4,
            bounds: ScreenGeometry {
                y: 0,
                height: 50,
                ..ABED
            },
        },
    ];
    session
        .receive(Message::Desktop(ABED, peer, remote.clone()))
        .unwrap();
    assert_eq!(log.try_recv().unwrap(), Action::Side(Some(Side::Right)));
    assert!(session.local(Event::Position((-1, 24))).is_none());
    assert!(matches!(
        session.local(Event::Position((-1, 26))),
        Some(Message::Input(_, Input::Enter((0, -49))))
    ));
    assert_eq!(log.try_recv().unwrap(), Action::Capture);
    assert!(matches!(
        session.local(Event::Motion(-1, 5)),
        Some(Message::Input(_, Input::Leave))
    ));
    assert_eq!(log.try_recv().unwrap(), Action::Release((-2, 31)));
    let (here, there) = session.edges.unwrap();
    let flipped = peer.merge(local);
    assert_eq!(
        flipped
            .shared_edges(ABED, TROY, &remote, &session.monitors)
            .unwrap(),
        (there, here)
    );
    session.local(Event::Position((-1, 26)));
    assert_eq!(log.try_recv().unwrap(), Action::Capture);
    session
        .receive(Message::Desktop(ABED, peer, vec![remote[1]]))
        .unwrap();
    assert_eq!(log.try_recv().unwrap(), Action::Release(TROY.center()));
    assert_eq!(log.try_recv().unwrap(), Action::Side(None));
    assert!(session.local(Event::Position((-1, 26))).is_none());
}

#[test]
fn both_writers_converge_and_reset_cannot_resurrect_old_positions() {
    let mut troy = Layout::paired(Side::Right);
    let mut abed = Layout::paired(Side::Left);
    troy.edit(Some(
        crate::position::Position::parse("top", Some("35%")).unwrap(),
    ))
    .unwrap();
    abed.edit(Some(
        crate::position::Position::parse("bottom", None).unwrap(),
    ))
    .unwrap();
    let winner = troy.merge(abed);
    assert_eq!(winner, abed.merge(troy).flipped());
    let mut other = winner.flipped();
    other
        .edit(Some(
            crate::position::Position::parse("left", None).unwrap(),
        ))
        .unwrap();
    assert_eq!(other.position, None);
    assert_eq!(winner.merge(other), other.flipped());
    assert_eq!(other.merge(winner), other);
    assert_eq!(other.revision, 2);
}

#[test]
fn legacy_screen_frames_keep_the_original_wire_format() {
    let mut layout = Layout::paired(Side::Right);
    layout
        .edit(Some(
            crate::position::Position::parse("top", Some("-25%")).unwrap(),
        ))
        .unwrap();
    let frame = postcard::to_stdvec(&Message::Screen(TROY, layout)).unwrap();
    let old = postcard::to_stdvec(&(
        0u8,
        TROY,
        Side::Right,
        Some((Side::Top, Some(crate::position::Offset::Percent(-25)))),
    ))
    .unwrap();
    assert_eq!(frame, old);
    let Message::Screen(_, decoded) = postcard::from_bytes(&old).unwrap() else {
        panic!()
    };
    assert_eq!(decoded.position, layout.position);
    assert_eq!(decoded.revision, 0);
}

#[cfg(target_os = "macos")]
#[test]
fn cursor_follows_handoffs_and_local_mouse_wake_without_stealing_focus() {
    let (mut troy, _) = Desktop::new(TROY);
    let (mut abed, _) = Desktop::new(ABED);
    let mut a = Session::new(&mut troy, Layout::paired(Side::Right));
    let mut b = Session::new(&mut abed, Layout::paired(Side::Left));
    a.legacy = false;
    b.legacy = false;
    a.cursor_hints = true;
    b.cursor_hints = true;
    a.receive(b.announcement()).unwrap();
    b.receive(a.announcement()).unwrap();
    b.receive(a.local(Event::Position((-1, 5))).unwrap())
        .unwrap();
    assert!(!b.platform.cursor_idle);
    b.receive(a.local(Event::Motion(-1, 0)).unwrap()).unwrap();
    assert!(b.platform.cursor_idle);
    let wake = b.local(Event::LocalPointer).unwrap();
    assert!(!b.platform.cursor_idle);
    a.receive(wake).unwrap();
    assert!(a.platform.cursor_idle);
    assert_eq!(a.focus, Focus::Local);
    assert_eq!(b.focus, Focus::Local);
    let late = a.local(Event::LocalPointer).unwrap();
    b.receive(a.local(Event::Position((-1, 10))).unwrap())
        .unwrap();
    b.receive(late).unwrap();
    assert_eq!(b.focus, Focus::Receiving);
    assert!(!b.platform.cursor_idle);
    b.receive(a.local(Event::Motion(-1, 0)).unwrap()).unwrap();
    assert!(b.platform.cursor_idle);
    drop(b);
    assert!(!abed.cursor_idle);
}

#[cfg(target_os = "macos")]
#[test]
fn older_peer_wakes_locally_without_a_new_wire_message() {
    let (mut desktop, _) = Desktop::new(TROY);
    let mut session = Session::new(&mut desktop, Layout::paired(Side::Right));
    session
        .receive(Message::Screen(ABED, Layout::paired(Side::Left)))
        .unwrap();
    session
        .receive(Message::Input(2, Input::Enter((-1, 4))))
        .unwrap();
    session.receive(Message::Input(2, Input::Leave)).unwrap();
    assert!(session.platform.cursor_idle);
    assert!(session.local(Event::LocalPointer).is_none());
    assert!(!session.platform.cursor_idle);
    session
        .receive(Message::Input(4, Input::Enter((-1, 6))))
        .unwrap();
    session.reset();
    assert!(!session.platform.cursor_idle);
}

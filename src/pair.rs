//! The one-time code authenticates the exchange of pinned keys and screen edges.
use crate::{
    discovery::{self, Advertisement},
    input::Side,
    position::Layout,
};
use anyhow::{Context, Result, anyhow, ensure};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::Aead};
use p256::{PublicKey, elliptic_curve::sec1::ToEncodedPoint};
use rand::{Rng, rngs::OsRng};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::{fs, io::Write, path::Path, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

const INVITE: &str = "pair-1";
const EXPIRY: Duration = Duration::from_secs(120);

#[derive(Debug, PartialEq)]
pub struct Peer {
    pub key: PublicKey,
    pub layout: Layout,
}

impl Peer {
    // One postcard enum byte followed by a compressed SEC1 public key.
    fn encode(&self) -> Result<Vec<u8>> {
        let mut bytes = postcard::to_stdvec(&self.layout.paired)?;
        bytes.extend_from_slice(self.key.to_encoded_point(true).as_bytes());
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() == 34, "invalid peer record");
        let (side, key) = postcard::take_from_bytes(bytes)?;
        let key = PublicKey::from_sec1_bytes(key).map_err(|_| anyhow!("invalid peer key"))?;
        Ok(Self {
            key,
            layout: Layout::paired(side),
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        // Pairing still exchanges exactly 34 bytes. Only the local file can
        // carry an optional position after the original record.
        let bytes = fs::read(path)?;
        let (record, extra) = bytes.split_at_checked(34).context("invalid peer record")?;
        let mut peer = Self::decode(record)?;
        if let Some(bytes) = extra.strip_prefix(&[255]) {
            let (layout, tail) = postcard::take_from_bytes::<Layout>(bytes)?;
            ensure!(
                tail.is_empty() && layout.paired == peer.layout.paired,
                "invalid layout record"
            );
            peer.layout = layout;
        } else if !extra.is_empty() {
            let (position, tail) =
                postcard::take_from_bytes::<crate::position::LegacyPosition>(extra)?;
            ensure!(tail.is_empty(), "invalid saved position");
            peer.layout.position = Some(position.into());
        }
        if let Some(position) = peer.layout.position {
            position.validate()?;
        }
        Ok(peer)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut file =
            tempfile::NamedTempFile::new_in(path.parent().context("missing peer directory")?)?;
        file.write_all(&self.encode()?)?;
        if self.layout != Layout::paired(self.layout.paired) {
            // No legacy position can start with 255 (the first byte is a Side).
            file.write_all(&[255])?;
            file.write_all(&postcard::to_stdvec(&self.layout)?)?;
        }
        file.persist(path)?;
        Ok(())
    }
}

pub fn prompt() -> Result<String> {
    eprint!("Enter the other computer's six-digit code, or press Return to show a code here: ");
    let mut line = String::new();
    ensure!(
        std::io::stdin().read_line(&mut line)? > 0,
        "pairing cancelled"
    );
    let code = line.trim();
    ensure!(
        code.is_empty() || code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()),
        "expected six digits"
    );
    Ok(code.to_owned())
}

pub async fn run(key: PublicKey, path: &Path, code: String) -> Result<()> {
    let side = if code.is_empty() {
        eprintln!("Move the pointer to the middle of the screen edge facing the other computer.");
        #[cfg(target_os = "macos")]
        let edge = crate::macos::choose_side();
        #[cfg(target_os = "linux")]
        let edge = crate::wayland::choose_side(crate::paths::state()?);
        Some(timeout(EXPIRY, edge).await.context("no edge selected")??)
    } else {
        None
    };
    pair(key, path, side, code, |side, code| {
        eprintln!("Other computer on the {side:?}. Enter {code} there within two minutes.");
    })
    .await?;
    eprintln!("Paired. Run unified-input on both computers.");
    Ok(())
}

pub async fn pair(
    key: PublicKey,
    path: &Path,
    side: Option<Side>,
    code: String,
    show: impl FnOnce(Side, &str),
) -> Result<()> {
    ensure!(
        side.is_some() || code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()),
        "expected six digits"
    );
    let connect = async {
        let (tcp, code) = if let Some(side) = side {
            let service = Advertisement::publish(INVITE).await?;
            let code = format!("{:06}", OsRng.gen_range(0..1_000_000));
            show(side, &code);
            (service.accept().await?, code)
        } else {
            // Stop browsing before using the code. A second attempt needs a new invitation.
            (
                discovery::find(INVITE, |tcp| std::future::ready(Ok(tcp))).await?,
                code,
            )
        };
        timeout(Duration::from_secs(10), exchange(tcp, &code, key, side)).await?
    };
    let peer = timeout(EXPIRY, connect)
        .await
        .context("pairing expired")?
        .context("pairing failed, start again with a new code")?;
    peer.save(path)
}

async fn exchange(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    code: &str,
    local: PublicKey,
    side: Option<Side>,
) -> Result<Peer> {
    let password = Password::new(code.as_bytes());
    let a = Identity::new(b"unified-input/pair/1/invite");
    let b = Identity::new(b"unified-input/pair/1/join");
    let (state, hello) = if side.is_some() {
        Spake2::<Ed25519Group>::start_a(&password, &a, &b)
    } else {
        Spake2::<Ed25519Group>::start_b(&password, &a, &b)
    };
    stream.write_all(&hello).await?;
    let mut reply = [0; 33];
    stream.read_exact(&mut reply).await?;
    let secret = state
        .finish(&reply)
        .map_err(|_| anyhow!("invalid pairing message"))?;
    let cipher =
        ChaCha20Poly1305::new_from_slice(&secret).map_err(|_| anyhow!("invalid pairing key"))?;

    // Each fresh SPAKE2 key is used for three distinct messages.
    const OFFER: u8 = 0;
    const REPLY: u8 = 1;
    const ACK: u8 = 2;
    let seal = |kind, bytes: &[u8]| {
        cipher
            .encrypt(&[kind; 12].into(), bytes)
            .map_err(|_| anyhow!("cannot seal pairing message"))
    };
    let open = |kind, bytes: &[u8]| {
        cipher
            .decrypt(&[kind; 12].into(), bytes)
            .map_err(|_| anyhow!("incorrect code or damaged pairing message"))
    };
    if let Some(side) = side {
        let record = Peer {
            key: local,
            layout: Layout::paired(side),
        }
        .encode()?;
        stream.write_all(&seal(OFFER, &record)?).await?;
    }
    let mut packet = [0; 34 + 16];
    stream.read_exact(&mut packet).await?;
    let record = open(if side.is_some() { REPLY } else { OFFER }, &packet)?;
    let other = Peer::decode(&record)?;
    ensure!(other.key != local, "both computers have the same identity");
    let edge = other.layout.paired.opposite();
    if let Some(side) = side {
        ensure!(side == edge, "inconsistent screen positions");
        stream.write_all(&seal(ACK, &[])?).await?;
    } else {
        let record = Peer {
            key: local,
            layout: Layout::paired(edge),
        }
        .encode()?;
        stream.write_all(&seal(REPLY, &record)?).await?;
        let mut ack = [0; 16];
        stream.read_exact(&mut ack).await?;
        open(ACK, &ack)?;
    }
    Ok(Peer {
        key: other.key,
        layout: Layout::paired(edge),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::ScreenGeometry;
    use p256::SecretKey;
    use tokio::io::duplex;

    fn key() -> PublicKey {
        SecretKey::random(&mut OsRng).public_key()
    }

    #[test]
    fn position_changes_preserve_the_original_pair_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("abed");
        let mut original = vec![0]; // Original Side::Left record
        original.extend_from_slice(key().to_encoded_point(true).as_bytes());
        fs::write(&path, &original).unwrap();
        let mut peer = Peer::load(&path).unwrap();
        assert_eq!(peer.layout, Layout::paired(Side::Left));
        peer.layout.position =
            Some(crate::position::Position::parse("bottom", Some("-25%")).unwrap());
        peer.save(&path).unwrap();
        assert_eq!(Peer::load(&path).unwrap(), peer);
        assert!(fs::read(&path).unwrap().starts_with(&original));
        peer.layout.position = None;
        peer.save(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn edge_selection_ignores_corners_and_interior() {
        let g = ScreenGeometry {
            x: -100,
            y: 0,
            width: 100,
            height: 80,
        };
        for (point, edge) in [
            ((-100, 10), Side::Left),
            ((-1, 20), Side::Right),
            ((-6, 0), Side::Top),
            ((-90, 79), Side::Bottom),
        ] {
            assert_eq!(Side::at(g, point), Some(edge));
        }
        for point in [(-100, 0), (-1, 79), g.center()] {
            assert_eq!(Side::at(g, point), None);
        }
    }

    #[tokio::test]
    async fn discover_pair_and_remember_opposite_edges() {
        let (troy, abed) = (key(), key());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("abed");
        let service = Advertisement::publish(INVITE).await.unwrap();
        let invite = async {
            let tcp = service.accept().await?;
            exchange(tcp, "012345", troy, Some(Side::Top)).await
        };
        let (peer, ()) = timeout(Duration::from_secs(15), async {
            tokio::try_join!(invite, run(abed, &path, "012345".into()))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            peer,
            Peer {
                key: abed,
                layout: Layout::paired(Side::Top)
            }
        );
        assert_eq!(
            Peer::load(&path).unwrap(),
            Peer {
                key: troy,
                layout: Layout::paired(Side::Bottom)
            }
        );
        let original = fs::read(&path).unwrap();
        let wrong = async {
            let tcp = service.accept().await.unwrap();
            exchange(tcp, "654321", troy, Some(Side::Left)).await
        };
        let (a, b) = timeout(Duration::from_secs(15), async {
            tokio::join!(wrong, run(abed, &path, "012345".into()))
        })
        .await
        .unwrap();
        assert!(a.is_err() && b.is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[tokio::test]
    async fn a_lost_reply_prevents_both_peers_from_finishing() {
        let (a, mut left) = duplex(128);
        let (mut right, b) = duplex(128);
        let relay = async move {
            let mut hello = [0; 33];
            right.read_exact(&mut hello).await.unwrap();
            left.write_all(&hello).await.unwrap();
            let mut offer = [0; 33 + 50];
            left.read_exact(&mut offer).await.unwrap();
            right.write_all(&offer).await.unwrap();
            right.read_exact(&mut [0; 50]).await.unwrap();
            // Disconnect after the joiner has written its reply.
        };
        let (a, b, ()) = tokio::join!(
            exchange(a, "012345", key(), Some(Side::Right)),
            exchange(b, "012345", key(), None),
            relay,
        );
        assert!(a.is_err() && b.is_err());
    }

    #[tokio::test]
    async fn reject_self_pairing() {
        let troy = key();
        let (a, b) = duplex(128);
        let (a, b) = tokio::join!(
            exchange(a, "012345", troy, Some(Side::Right)),
            exchange(b, "012345", troy, None)
        );
        assert!(a.is_err() && b.is_err());
    }
}

//! DNS-SD locates a socket. Only the pinned TLS keys authorize sharing.
use crate::tls;
use anyhow::{Result, ensure};
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use p256::{
    PublicKey, SecretKey,
    elliptic_curve::rand_core::{OsRng, RngCore},
};
use sha2::{Digest, Sha256};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

const SERVICE: &str = "_unified-input._tcp.local.";
const TIMEOUT: Duration = Duration::from_secs(5);

struct Discovery(ServiceDaemon);

impl Discovery {
    fn start() -> Result<Self> {
        let daemon = Self(ServiceDaemon::new()?);
        #[cfg(test)]
        {
            daemon.0.disable_interface(IfKind::All)?;
            daemon.0.enable_interface(IfKind::LoopbackV4)?;
        }
        #[cfg(not(test))]
        daemon
            .0
            .disable_interface(vec![IfKind::IPv6, IfKind::LoopbackV4])?;
        Ok(daemon)
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        // Shutdown sends goodbye records on the daemon thread.
        if let Ok(done) = self.0.shutdown() {
            let _ = done.recv_timeout(Duration::from_millis(250));
        }
    }
}

pub struct Advertisement {
    _daemon: Discovery,
    listener: TcpListener,
}

impl Advertisement {
    pub async fn publish(id: &str) -> Result<Self> {
        let bind = if cfg!(test) {
            Ipv4Addr::LOCALHOST
        } else {
            Ipv4Addr::UNSPECIFIED
        };
        let listener = TcpListener::bind((bind, 0)).await?;
        let daemon = Discovery::start()?;
        let name = format!("ui-{:016x}", OsRng.next_u64());
        let info = ServiceInfo::new(
            SERVICE,
            &name,
            &format!("{name}.local."),
            "",
            listener.local_addr()?.port(),
            &[("id", id)][..],
        )?
        .enable_addr_auto();
        daemon.0.register(info)?;
        Ok(Self {
            _daemon: daemon,
            listener,
        })
    }

    pub async fn accept(&self) -> Result<TcpStream> {
        let (tcp, _) = self.listener.accept().await?;
        tcp.set_nodelay(true)?;
        Ok(tcp)
    }
}

pub async fn find<T, F: Future<Output = Result<T>>>(
    id: &str,
    verify: impl Fn(TcpStream) -> F,
) -> Result<T> {
    let daemon = Discovery::start()?;
    let events = daemon.0.browse(SERVICE)?;
    let mut retry = None;
    loop {
        // After a failed candidate, allow other answers before refreshing DNS.
        let event = match retry {
            Some(deadline) => timeout_at(deadline, events.recv_async()).await??,
            None => events.recv_async().await?,
        };
        let ServiceEvent::ServiceResolved(info) = event else {
            continue;
        };
        if info.get_property_val_str("id") != Some(id) {
            continue;
        }
        for ip in info.get_addresses_v4() {
            if ip.is_loopback() != cfg!(test) || ip.is_multicast() || ip.is_unspecified() {
                continue;
            }
            let connect = async {
                let tcp = TcpStream::connect((ip, info.get_port())).await?;
                tcp.set_nodelay(true)?;
                verify(tcp).await
            };
            if let Ok(Ok(peer)) = timeout(TIMEOUT, connect).await {
                return Ok(peer);
            }
            retry = Some(Instant::now() + TIMEOUT);
        }
    }
}

pub enum Endpoint {
    Listen(Advertisement, TlsAcceptor),
    Browse(String, TlsConnector),
}

impl Endpoint {
    pub async fn new(key: &SecretKey, peer: PublicKey) -> Result<Self> {
        let pair = tls::Pair::new(key, peer)?;
        let local = tls::display(key.public_key());
        let remote = tls::display(peer);
        let mut keys = [local.as_str(), remote.as_str()];
        keys.sort_unstable();
        let id = hex::encode(Sha256::digest(keys.concat()));
        // Exactly one host initiates, independently of screen positions.
        if local < remote {
            Ok(Self::Browse(id, pair.client()?))
        } else {
            Ok(Self::Listen(
                Advertisement::publish(&id).await?,
                pair.server()?,
            ))
        }
    }

    pub fn dials(&self) -> bool {
        matches!(self, Self::Browse(..))
    }

    pub async fn connect(&self) -> Result<TlsStream<TcpStream>> {
        let socket: TlsStream<_> = match self {
            Self::Listen(service, tls) => {
                let tcp = service.accept().await?;
                timeout(TIMEOUT, tls.accept(tcp)).await??.into()
            }
            Self::Browse(id, tls) => {
                find(id, |tcp| async move {
                    let name = tcp.peer_addr()?.ip().into();
                    Ok(tls.connect(name, tcp).await?.into())
                })
                .await?
            }
        };
        ensure!(
            matches!(
                socket.get_ref().1.alpn_protocol(),
                Some(tls::PROTOCOL | tls::DISPLAYS | tls::LEGACY)
            ),
            "incompatible peer"
        );
        Ok(socket)
    }
}

#[cfg(test)]
#[tokio::test]
async fn a_bad_first_answer_does_not_hide_the_paired_peer() {
    let troy = SecretKey::random(&mut OsRng);
    let abed = SecretKey::random(&mut OsRng);
    let id = &tls::display(troy.public_key());
    let client = tls::Pair::new(&troy, abed.public_key())
        .unwrap()
        .client()
        .unwrap();
    let tls = tls::Pair::new(&abed, troy.public_key())
        .unwrap()
        .server()
        .unwrap();
    let browser = Endpoint::Browse(id.clone(), client);
    let stale = Advertisement::publish(id).await.unwrap();
    let respond = async {
        drop(stale.accept().await.unwrap());
        let peer = Endpoint::Listen(Advertisement::publish(id).await.unwrap(), tls);
        peer.connect().await
    };
    timeout(Duration::from_secs(15), async {
        tokio::try_join!(browser.connect(), respond).unwrap();
    })
    .await
    .unwrap();
}

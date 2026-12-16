//! The server's sockets.
//!
//! **All networks** (no interfaces chosen): dual-stack wildcard TCP and UDP
//! sockets, plus a UDP socket bound to each of the machine's own addresses.
//! A Mac on both Ethernet and Wi-Fi has two addresses on the same network;
//! replies from the wildcard socket would leave from whichever one the
//! routing table prefers, and clients ignore voice that comes from an
//! address other than the one they sent to. A socket bound to the address
//! the client used always answers from it.
//!
//! **Chosen interfaces** (e.g. only `en0`): no wildcard sockets. A TCP
//! listener and a UDP socket are bound to each address of those interfaces
//! only, so the server cannot be reached through the others.
//!
//! Addresses come and go (DHCP, a cable plugged in, rotating IPv6 privacy
//! addresses), so the list is rescanned every few seconds.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio_rustls::TlsAcceptor;

use crate::state::Inner;
use crate::{conn, udp};

const RESCAN: Duration = Duration::from_secs(5);

pub struct Sockets {
    me: Weak<Sockets>,
    port: u16,
    /// Interface names to serve on; empty means all.
    only: Vec<String>,
    bound: Mutex<HashMap<IpAddr, Vec<AbortHandle>>>,
    /// Address reuse for the per-address sockets: needed to share the port
    /// with the wildcard sockets, or to rebind a fixed port after a restart.
    /// Chosen interfaces on a port picked by `free_port` go without, so they
    /// cannot take over a port another server got in the meantime.
    reuse: bool,
    shared: Arc<Mutex<Inner>>,
    acceptor: TlsAcceptor,
    shutdown: watch::Receiver<bool>,
}

/// One local address the server may use.
struct Local {
    ip: IpAddr,
    interface: String,
}

impl Sockets {
    /// Starts serving. `wildcard` is given for all-networks mode. Must be
    /// called inside the server's runtime. Returns the first bind error
    /// when chosen interfaces have addresses but none could be bound.
    pub fn start(
        port: u16,
        only: Vec<String>,
        wildcard: Option<(TcpListener, UdpSocket)>,
        shared: Arc<Mutex<Inner>>,
        acceptor: TlsAcceptor,
        shutdown: watch::Receiver<bool>,
        reuse: bool,
    ) -> Result<Arc<Self>, std::io::Error> {
        let reuse = reuse || wildcard.is_some();
        let me = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            port,
            only,
            bound: Mutex::default(),
            reuse,
            shared,
            acceptor,
            shutdown,
        });
        if let Some((tcp, sock)) = wildcard {
            tokio::spawn(me.clone().accept_loop(tcp));
            tokio::spawn(udp::run(Arc::new(sock), me.shared.clone(), me.shutdown.clone()));
        }
        if let Some(e) = me.scan() {
            if !me.only.is_empty() && me.bound.lock().unwrap().is_empty() {
                return Err(e);
            }
        }
        let weak = Arc::downgrade(&me);
        let mut stop = me.shutdown.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(RESCAN);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = stop.changed() => return,
                }
                let Some(me) = weak.upgrade() else { return };
                me.scan();
            }
        });
        Ok(me)
    }

    /// The addresses currently served (all-networks mode: those with their
    /// own UDP socket; the wildcard sockets serve the rest).
    pub fn addresses(&self) -> Vec<IpAddr> {
        let mut v: Vec<IpAddr> = self.bound.lock().unwrap().keys().copied().collect();
        v.sort();
        v
    }

    fn locals(&self) -> std::io::Result<Vec<Local>> {
        Ok(if_addrs::get_if_addrs()?
            .into_iter()
            .map(|i| Local { ip: i.ip().to_canonical(), interface: i.name })
            .filter(|l| self.only.is_empty() || self.only.contains(&l.interface))
            .filter(|l| usable(l.ip))
            .collect())
    }

    /// Binds new addresses and closes sockets for addresses that went away.
    /// Returns the last bind error, if any.
    fn scan(&self) -> Option<std::io::Error> {
        let locals = match self.locals() {
            Ok(l) => l,
            Err(e) => {
                tracing::debug!("listing local addresses: {e}");
                return Some(e);
            }
        };
        self.bound.lock().unwrap().retain(|ip, tasks| {
            let keep = locals.iter().any(|l| l.ip == *ip);
            if !keep {
                tracing::info!(%ip, "address gone; closed");
                tasks.iter().for_each(AbortHandle::abort);
            }
            keep
        });
        let mut err = None;
        for l in locals {
            if let Err(e) = self.bind_address(l.ip) {
                tracing::debug!(ip = %l.ip, interface = l.interface, "bind: {e}");
                err = Some(e);
            }
        }
        err
    }

    /// Called for each accepted connection with the address the client
    /// connected to: in all-networks mode it gets its own UDP socket now,
    /// not at the next rescan.
    pub fn ensure(&self, ip: IpAddr) {
        let ip = ip.to_canonical();
        if usable(ip) {
            let _ = self.bind_address(ip);
        }
    }

    fn bind_address(&self, ip: IpAddr) -> std::io::Result<()> {
        let mut bound = self.bound.lock().unwrap();
        if bound.contains_key(&ip) {
            return Ok(());
        }
        let addr = SocketAddr::new(ip, self.port);
        let mut tasks = Vec::new();
        // With chosen interfaces there is no wildcard listener: TCP too.
        if !self.only.is_empty() {
            let tcp = bind_tcp(addr, self.reuse)?;
            let me = self.me.upgrade().expect("sockets alive");
            tasks.push(tokio::spawn(me.accept_loop(tcp)).abort_handle());
        }
        let sock = match bind_udp(addr, self.reuse) {
            Ok(s) => s,
            Err(e) => {
                tasks.iter().for_each(AbortHandle::abort);
                return Err(e);
            }
        };
        tasks.push(tokio::spawn(udp::run(Arc::new(sock), self.shared.clone(), self.shutdown.clone())).abort_handle());
        tracing::info!(%ip, "listening");
        bound.insert(ip, tasks);
        Ok(())
    }

    async fn accept_loop(self: Arc<Self>, listener: TcpListener) {
        let mut stop = self.shutdown.clone();
        loop {
            let (tcp, _) = tokio::select! {
                r = listener.accept() => match r {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!("accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
                _ = stop.changed() => return,
            };
            tokio::spawn(conn::handle(
                tcp,
                self.acceptor.clone(),
                self.shared.clone(),
                self.clone(),
                self.shutdown.clone(),
            ));
        }
    }
}

/// Link-local IPv6 needs a scope id to bind, and the wildcard socket
/// serves it; unspecified addresses are not addresses.
fn usable(ip: IpAddr) -> bool {
    !ip.is_unspecified() && !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local())
}

fn new_socket(addr: SocketAddr, ty: Type, proto: Protocol, reuse: bool) -> std::io::Result<Socket> {
    let s = Socket::new(Domain::for_address(addr), ty, Some(proto))?;
    s.set_reuse_address(reuse)?;
    if addr.is_ipv6() {
        s.set_only_v6(true)?;
    }
    Ok(s)
}

fn bind_tcp(addr: SocketAddr, reuse: bool) -> std::io::Result<TcpListener> {
    let s = new_socket(addr, Type::STREAM, Protocol::TCP, reuse)?;
    s.bind(&addr.into())?;
    s.listen(128)?;
    s.set_nonblocking(true)?;
    TcpListener::from_std(s.into())
}

fn bind_udp(addr: SocketAddr, reuse: bool) -> std::io::Result<UdpSocket> {
    let s = new_socket(addr, Type::DGRAM, Protocol::UDP, reuse)?;
    s.bind(&addr.into())?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

/// A free port for when port 0 is asked for (tests). macOS will put a
/// wildcard listener on a port another program holds on 127.0.0.1 only,
/// and that program then answers loopback connections. Taking the port on
/// both loopback addresses first, without address reuse, makes sure nobody
/// holds it there. A clash returns AddrInUse; the caller picks again.
pub fn free_port() -> std::io::Result<u16> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let probe = |addr: SocketAddr| -> std::io::Result<Socket> {
        let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
        if addr.is_ipv6() {
            s.set_only_v6(true)?;
        }
        s.bind(&addr.into())?;
        Ok(s)
    };
    let v4 = probe((Ipv4Addr::LOCALHOST, 0).into())?;
    let port = v4.local_addr()?.as_socket().map(|a| a.port()).unwrap_or(0);
    let _v6 = probe((Ipv6Addr::LOCALHOST, port).into())?;
    Ok(port)
}

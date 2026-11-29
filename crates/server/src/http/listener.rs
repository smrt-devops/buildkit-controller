//! TLS accept loop with a per-connection serving cert from a watch channel (hot swap).

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use hyper::server::conn::{http1, http2};
use hyper::service::{Service as _, service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{Error, ServerConfig};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use buildkit_controller_api::dto::ErrorCode;

use super::api::{ApiError, Peer};
use crate::edge::{HandshakeSlot, Handshakes, PeerSlot, PerPeer, accept_tls, tune_socket};
use crate::net::ProxyProtocol;
use crate::runtime::listen::canonical;

/// Serving cert material: `None` until the first valid cert is loaded.
pub type ServingCerts = watch::Receiver<Option<Arc<CertifiedKey>>>;

/// HTTP/2 ping cadence and the wait for its ack before closing.
const H2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const H2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Concurrent HTTP/2 streams per connection. A gateway opens another
/// connection once its tunnels fill one.
const H2_MAX_STREAMS: u32 = 64;
/// HTTP/2 receive windows. A stream's window is what a peer can make the
/// server hold unread on that stream, an unauthenticated tunnel included, so
/// it matches the tunnel's message cap (64 KiB: the HTTP/2 protocol default of 65,535, and one sixteenth of hyper's 1 MiB). On the
/// in-cluster gateway hop that still moves about 64 MB/s per tunnel at a 1 ms
/// round trip, and it is above any API request head and most bodies. The connection's window is shared by every stream, and a
/// tunnel the edge reads slowly keeps up to a stream window of it. The connection
/// window is therefore `H2_MAX_STREAMS` stream windows (about 4 MiB per gateway
/// connection): even when every stream on the connection is stalled, none of them
/// uses the window another needs, so slow readers never stall a gateway connection.
const H2_STREAM_WINDOW: u32 = 64 * 1024;
const H2_CONN_WINDOW: u32 = H2_MAX_STREAMS * H2_STREAM_WINDOW;
/// Request head bound (HTTP/1 buffer, HTTP/2 header list); the token alone may be 16 KiB.
const MAX_HEADER_BYTES: u32 = 64 * 1024;

/// Per-listener bounds.
///
/// A connection that has not sent its first request (still in TCP, the PROXY
/// header, TLS, or idle after TLS) holds a handshake slot. Over either cap a
/// new connection closes the oldest such connection it competes with, in all
/// or from its address, so connections that stall cannot lock out new
/// clients. The first request moves the connection to an established slot,
/// under the same two caps, which it keeps until it closes; a request that
/// finds no established slot is answered 503 and the connection stays
/// evictable.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// `api.maxConnections`: connections before their first request, and
    /// connections past it, each.
    pub max_connections: usize,
    /// `api.maxConnectionsPerIp`: the same per client address (an IPv6
    /// address counts as its /56, see [`crate::net::client_group`]). 0
    /// disables the cap.
    pub max_connections_per_ip: usize,
    /// TLS handshake; the `ClientHello` is due within 2 s of it.
    pub handshake_timeout: Duration,
    /// Time with no request open (TLS done to the first request, and HTTP/2
    /// between streams) before the connection is closed.
    pub idle_timeout: Duration,
    /// HTTP/1 request head, also the keep-alive idle bound between requests.
    pub header_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: 4096,
            max_connections_per_ip: 128,
            handshake_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(10),
            header_timeout: Duration::from_secs(10),
        }
    }
}

#[derive(Debug)]
struct OneCert(Arc<CertifiedKey>);

impl ResolvesServerCert for OneCert {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

/// TLS 1.2 + 1.3, no client auth, ALPN `h2`, `http/1.1`.
pub fn server_config(key: Arc<CertifiedKey>) -> Result<Arc<ServerConfig>, Error> {
    let mut c =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(OneCert(key)));
    c.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

/// The `ServerConfig` for the current key, rebuilt only when the key changes.
struct Configs {
    certs: ServingCerts,
    built: Option<(Arc<CertifiedKey>, Arc<ServerConfig>)>,
}

impl Configs {
    fn current(&mut self) -> Option<Arc<ServerConfig>> {
        let key = self.certs.borrow_and_update().clone()?;
        if let Some((k, c)) = &self.built
            && Arc::ptr_eq(k, &key)
        {
            return Some(Arc::clone(c));
        }
        match server_config(Arc::clone(&key)) {
            Ok(c) => {
                self.built = Some((key, Arc::clone(&c)));
                Some(c)
            }
            Err(e) => {
                warn!(error = %e, "building the API TLS config");
                self.built.as_ref().map(|(_, c)| Arc::clone(c))
            }
        }
    }
}

/// Serve `app` on `listener` until `shutdown`, then stop accepting and let open
/// connections finish (see [`drive`] for how each protocol closes).
pub async fn serve(
    listener: TcpListener,
    app: Router,
    certs: ServingCerts,
    limits: Limits,
    shutdown: CancellationToken,
) {
    serve_with_proxy(listener, app, certs, limits, ProxyProtocol::off(), shutdown).await;
}

/// [`serve`] behind a gateway: a connection from a source `proxy` trusts must
/// open with a PROXY header, whose source address then stands for the client
/// in `max_connections_per_ip`, the [`Peer`] extension (logs, the per-address
/// review cap) and the debug logs here. The header read holds a handshake
/// slot, not yet counted against any address, and is bounded by the header
/// timeout.
pub async fn serve_with_proxy(
    listener: TcpListener,
    app: Router,
    certs: ServingCerts,
    limits: Limits,
    proxy: ProxyProtocol,
    shutdown: CancellationToken,
) {
    let mut configs = Configs { certs, built: None };
    let budget = Budget::new(limits);
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            accepted = listener.accept() => {
                let (tcp, peer) = match accepted {
                    Ok((tcp, peer)) => (tcp, canonical(peer)),
                    Err(e) => {
                        debug!(error = %e, "accept");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Some(tls) = configs.current() else {
                    debug!(remote = %peer, "no serving cert yet; closing");
                    continue;
                };
                let (slot, evicted) = budget.handshakes.take(());
                if evicted.is_some() {
                    debug!(remote = %peer, "API connection limit reached; closed the oldest connection with no request yet");
                }
                let (app, stop) = (app.clone(), shutdown.clone());
                let (proxy, budget) = (proxy.clone(), budget.clone());
                conns.spawn(async move {
                    // From here on `peer` is the client: the PROXY source behind a
                    // trusted gateway, else the socket's peer.
                    let header = tokio::select! {
                        () = slot.evicted.cancelled() => return,
                        c = client(tcp, peer, &proxy) => c,
                    };
                    let Some((tcp, peer)) = header else { return };
                    let group = crate::net::client_group(peer.ip());
                    if budget.handshakes.assign(&slot, group).is_some() {
                        debug!(peer = %peer, "API per-address connection limit reached; closed that address's oldest connection with no request yet");
                    }
                    let admission = Arc::new(Admission::new(slot, peer, group, budget));
                    connection(tcp, peer, tls, app, limits, admission, stop).await;
                });
            }
        }
    }
    // Close the socket now, so a new connection is refused rather than left in the backlog.
    drop(listener);
    while conns.join_next().await.is_some() {}
}

/// The connection and its client address, or `None` when a trusted source
/// sent no valid PROXY header (the connection is then closed).
async fn client(
    mut tcp: TcpStream,
    peer: SocketAddr,
    proxy: &ProxyProtocol,
) -> Option<(TcpStream, SocketAddr)> {
    match proxy.client(&mut tcp, peer).await {
        Ok(c) => {
            if let Some(via) = c.origin.via() {
                debug!(peer = %c.addr, via = %via, "API PROXY header accepted");
            }
            Some((tcp, c.addr))
        }
        Err(e) => {
            debug!(via = %peer, reason = e.label(), error = %e, "API PROXY header refused; closing");
            None
        }
    }
}

/// The listener's connection budgets (see [`Limits`]).
#[derive(Clone)]
struct Budget {
    /// Connections before their first request; a newer one evicts the oldest.
    handshakes: Handshakes<()>,
    /// Connections past their first request, in all and per address.
    established: Arc<Semaphore>,
    per_peer: PerPeer,
}

impl Budget {
    fn new(limits: Limits) -> Self {
        Self {
            handshakes: Handshakes::new(limits.max_connections, limits.max_connections_per_ip),
            established: Arc::new(Semaphore::new(limits.max_connections.max(1))),
            per_peer: PerPeer::new(limits.max_connections_per_ip),
        }
    }
}

/// One connection's place in the [`Budget`]: a handshake slot until its first
/// request is admitted, then an established slot until it closes.
struct Admission {
    /// Fires when a newer connection takes the handshake slot.
    evicted: CancellationToken,
    stage: Mutex<Stage>,
    /// The client address, for logs.
    peer: SocketAddr,
    /// The client address as the caps count it.
    group: IpAddr,
    budget: Budget,
}

enum Stage {
    Pending(#[expect(dead_code, reason = "held for its drop")] HandshakeSlot<()>),
    Established(
        #[expect(dead_code, reason = "held for its drop")] OwnedSemaphorePermit,
        #[expect(dead_code, reason = "held for its drop")] PeerSlot,
    ),
}

impl Admission {
    /// `slot` already counted against `group`, the caps' unit for `peer`.
    fn new(slot: HandshakeSlot<()>, peer: SocketAddr, group: IpAddr, budget: Budget) -> Self {
        Self {
            evicted: slot.evicted.clone(),
            stage: Mutex::new(Stage::Pending(slot)),
            peer,
            group,
            budget,
        }
    }

    fn stage(&self) -> std::sync::MutexGuard<'_, Stage> {
        self.stage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the connection has not had a request admitted yet, so it may
    /// still be evicted.
    fn is_pending(&self) -> bool {
        matches!(*self.stage(), Stage::Pending(_))
    }

    /// Admits a request: true once the connection holds an established slot,
    /// taking one on its first admitted request (which frees its handshake
    /// slot). False when it was evicted or no established slot is free.
    fn admit(&self) -> bool {
        let mut stage = self.stage();
        if matches!(*stage, Stage::Established(..)) {
            return true;
        }
        if self.evicted.is_cancelled() {
            return false;
        }
        let Ok(permit) = Arc::clone(&self.budget.established).try_acquire_owned() else {
            return false;
        };
        let Some(slot) = self.budget.per_peer.try_take(self.group) else {
            return false;
        };
        *stage = Stage::Established(permit, slot);
        true
    }
}

/// The answer to a request that found no established slot. Over HTTP/1 the
/// connection then closes; over HTTP/2 it stays, evictable, for a retry.
fn over_capacity(h2: bool) -> Response {
    let mut r = ApiError::new(
        ErrorCode::NotReady,
        "the API connection limit is reached; retry shortly",
    )
    .into_response();
    let h = r.headers_mut();
    h.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    if !h2 {
        h.insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    r
}

/// The TLS handshake (`ClientHello` within 2 s, all of it within the
/// handshake timeout) under the connection's handshake slot. `None` once the
/// connection failed, timed out or was evicted.
async fn handshake(
    tcp: TcpStream,
    tls: Arc<ServerConfig>,
    limits: Limits,
    admission: &Admission,
) -> Option<tokio_rustls::server::TlsStream<TcpStream>> {
    let peer = admission.peer;
    if let Err(e) = tune_socket(&tcp) {
        debug!(error = %e, "socket options");
    }
    tokio::select! {
        () = admission.evicted.cancelled() => {
            debug!(peer = %peer, "API connection evicted by a newer one during TLS");
            None
        }
        r = accept_tls(tcp, tls, limits.handshake_timeout) => match r {
            Ok(s) => Some(s),
            Err(Some(e)) => {
                debug!(peer = %peer, error = %e, "TLS handshake");
                None
            }
            Err(None) => {
                debug!(peer = %peer, "TLS handshake timed out");
                None
            }
        },
    }
}

async fn connection(
    tcp: TcpStream,
    peer: SocketAddr,
    tls: Arc<ServerConfig>,
    app: Router,
    limits: Limits,
    admission: Arc<Admission>,
    shutdown: CancellationToken,
) {
    let Some(stream) = handshake(tcp, tls, limits, &admission).await else {
        return;
    };
    // The protocol comes from ALPN, so there is no sniffing phase without a deadline.
    let h2 = stream.get_ref().1.alpn_protocol() == Some(b"h2");
    let flight = Arc::new(InFlight::default());
    let mut app = app.layer(axum::Extension(Peer(peer)));
    if h2 {
        app = app.layer(axum::Extension(KeepOpen(Arc::clone(&flight))));
    }
    let inner = TowerToHyperService::new(app);
    let svc = {
        let (flight, stop) = (Arc::clone(&flight), shutdown.clone());
        let admission = Arc::clone(&admission);
        service_fn(move |req| {
            let call = admission
                .admit()
                .then(|| (InFlight::start(&flight), inner.call(req)));
            let stop = stop.clone();
            async move {
                let Some((active, call)) = call else {
                    debug!(peer = %peer, "API established connection limit reached; answering 503");
                    return Ok(over_capacity(h2));
                };
                let mut resp = call.await;
                // HTTP/1 only: HTTP/2 forbids the header and closes with GOAWAY.
                // A `101` hands the connection to the edge and keeps its own.
                if !h2
                    && stop.is_cancelled()
                    && let Ok(r) = &mut resp
                    && r.status() != StatusCode::SWITCHING_PROTOCOLS
                {
                    r.headers_mut()
                        .insert(header::CONNECTION, HeaderValue::from_static("close"));
                }
                drop(active);
                resp
            }
        })
    };
    let io = TokioIo::new(stream);
    if h2 {
        let mut conn = Box::pin(
            http2::Builder::new(TokioExecutor::new())
                .timer(TokioTimer::new())
                .keep_alive_interval(Some(H2_KEEPALIVE_INTERVAL))
                .keep_alive_timeout(H2_KEEPALIVE_TIMEOUT)
                .max_concurrent_streams(H2_MAX_STREAMS)
                .max_header_list_size(MAX_HEADER_BYTES)
                .initial_stream_window_size(H2_STREAM_WINDOW)
                .initial_connection_window_size(H2_CONN_WINDOW)
                // `CONNECT /v1/tunnel` with `:protocol` `websocket` (RFC 8441).
                .enable_connect_protocol()
                .serve_connection(io, svc),
        );
        let close = http2::Connection::graceful_shutdown;
        let exit = drive(
            conn.as_mut(),
            close,
            &flight,
            &admission,
            limits,
            shutdown,
            true,
        )
        .await;
        if exit == Exit::Tunnels {
            // The API is done with the connection, but the tunnels on it
            // belong to the edge and drain with it, as an HTTP/1.1 tunnel's
            // socket does. The connection, GOAWAY already sent, lives on
            // until they end, then closes as an idle one does.
            debug!(peer = %peer, "API drained; the connection stays for its tunnels");
            tokio::spawn(async move {
                let never = CancellationToken::new();
                drive(
                    conn.as_mut(),
                    close,
                    &flight,
                    &admission,
                    limits,
                    never,
                    true,
                )
                .await;
            });
        }
    } else {
        let conn = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(limits.header_timeout)
            .max_buf_size(MAX_HEADER_BYTES as usize)
            .serve_connection(io, svc)
            // `GET /v1/tunnel`: the future ends at the `101`, which frees this
            // connection's API slots while the edge keeps the socket.
            .with_upgrades();
        tokio::pin!(conn);
        drive(
            conn.as_mut(),
            http1::UpgradeableConnection::graceful_shutdown,
            &flight,
            &admission,
            limits,
            shutdown,
            false,
        )
        .await;
    }
}

/// Requests open on one connection, counted from the service call until its future
/// resolves (response head ready) or is dropped (stream reset). Body delivery
/// is not counted, so a peer that never opens its flow-control window cannot
/// hold the connection. The server cuts an undelivered 201 and retires its grant.
///
/// HTTP/2 tunnels are counted apart: a tunnel stream is not a request once its
/// `200` is out, but the connection must stay open while it lives.
#[derive(Default)]
struct InFlight {
    open: AtomicUsize,
    tunnels: AtomicUsize,
    /// Signalled each time `open` or `tunnels` falls to zero.
    idle: Notify,
}

impl InFlight {
    fn start(this: &Arc<Self>) -> Active {
        this.open.fetch_add(1, Ordering::AcqRel);
        Active {
            flight: Arc::clone(this),
            tunnel: false,
        }
    }

    /// No request and no tunnel open.
    fn is_idle(&self) -> bool {
        self.open.load(Ordering::Acquire) == 0 && self.tunnels.load(Ordering::Acquire) == 0
    }

    /// No request open, but a tunnel is.
    fn only_tunnels(&self) -> bool {
        self.open.load(Ordering::Acquire) == 0 && self.tunnels.load(Ordering::Acquire) > 0
    }
}

/// The request extension on an HTTP/2 connection that lets a tunnel stream
/// keep the connection open after its `200`.
#[derive(Clone)]
pub(crate) struct KeepOpen(Arc<InFlight>);

impl KeepOpen {
    /// Counts one tunnel on the connection until the guard is dropped.
    pub(crate) fn hold(&self) -> Active {
        self.0.tunnels.fetch_add(1, Ordering::AcqRel);
        Active {
            flight: Arc::clone(&self.0),
            tunnel: true,
        }
    }
}

/// One open request or tunnel; dropping it may make the connection idle.
pub(crate) struct Active {
    flight: Arc<InFlight>,
    tunnel: bool,
}

impl Drop for Active {
    fn drop(&mut self) {
        let f = &self.flight;
        let count = if self.tunnel { &f.tunnels } else { &f.open };
        if count.fetch_sub(1, Ordering::AcqRel) == 1 {
            f.idle.notify_one();
        }
    }
}

/// Why [`drive`] returned.
#[derive(Debug, PartialEq, Eq)]
enum Exit {
    /// The connection ended, or the caller is to drop it.
    Closed,
    /// After shutdown no request is open, only HTTP/2 tunnels: the caller
    /// keeps the connection running for them.
    Tunnels,
}

/// Run `conn`, drain it on `shutdown`, and bound the time it may spend with no
/// request or tunnel open. The bound is `idle_timeout` from the end of the TLS
/// handshake, re-armed each time the last open request or tunnel ends. On
/// expiry the server asks the connection to close (HTTP/2 GOAWAY, so a stream
/// that raced in still completes). If the connection is still idle one more
/// `idle_timeout` later, the server drops it. This function never bounds an
/// open request, because a POST waits up to 20 s for its allocation and a GET
/// up to 25 s.
///
/// On `shutdown` an HTTP/2 connection gets GOAWAY at once, and is dropped once
/// it has had no request open for `idle_timeout`. An HTTP/1 connection keeps
/// running, its responses carry `Connection: close` from then on, and the idle
/// bound closes it if no request comes. So a request already on the wire gets
/// an answer, not a reset: a waiting allocation answers at once with its state.
/// Once no request is open after `shutdown` but HTTP/2 tunnels are, this
/// returns [`Exit::Tunnels`] with the connection still running.
///
/// `close` asks the connection to close gracefully. An HTTP/1 connection whose
/// request upgraded (`/v1/tunnel`) ends at the `101`.
async fn drive<C, E>(
    mut conn: Pin<&mut C>,
    close: fn(Pin<&mut C>),
    flight: &InFlight,
    admission: &Admission,
    limits: Limits,
    shutdown: CancellationToken,
    h2: bool,
) -> Exit
where
    C: Future<Output = Result<(), E>>,
    E: std::fmt::Display,
{
    let peer = admission.peer;
    let deadline = tokio::time::sleep(limits.idle_timeout);
    tokio::pin!(deadline);
    let mut closing = false;
    let mut stopped = false;
    loop {
        tokio::select! {
            // An elapsed deadline must not beat a request that just finished.
            // `notified()` re-arms it first.
            biased;
            r = conn.as_mut() => {
                if let Err(e) = r {
                    debug!(peer = %peer, error = %e, "connection");
                }
                return Exit::Closed;
            }
            // Until its first request is admitted a newer connection may take
            // this one's slot. The connection arm above runs first, so a request
            // already read is admitted before this can fire.
            () = admission.evicted.cancelled(), if admission.is_pending() => {
                if admission.is_pending() {
                    debug!(peer = %peer, "API connection with no request evicted by a newer one; closing");
                    return Exit::Closed;
                }
            }
            () = flight.idle.notified() => {
                deadline.as_mut().reset(Instant::now() + limits.idle_timeout);
                if stopped && flight.only_tunnels() {
                    return Exit::Tunnels;
                }
            }
            () = &mut deadline, if flight.is_idle() => {
                if !flight.is_idle() {
                    continue;
                }
                if closing {
                    debug!(peer = %peer, "still idle after asking to close; dropping");
                    return Exit::Closed;
                }
                debug!(peer = %peer, "no request open before the deadline; closing");
                close(conn.as_mut());
                closing = true;
                deadline.as_mut().reset(Instant::now() + limits.idle_timeout);
            }
            () = shutdown.cancelled(), if !stopped => {
                stopped = true;
                if h2 && !closing {
                    // GOAWAY, then the idle bound drops the connection, so a
                    // response body the peer never reads cannot hold it open.
                    close(conn.as_mut());
                    closing = true;
                    deadline.as_mut().reset(Instant::now() + limits.idle_timeout);
                }
                if flight.only_tunnels() {
                    return Exit::Tunnels;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::{Future, poll_fn};
    use std::pin::pin;
    use std::task::Poll;

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    /// A connection's admission holding a fresh handshake slot.
    fn admission(limits: Limits) -> Admission {
        let budget = Budget::new(limits);
        let (slot, _) = budget.handshakes.take(());
        let peer: SocketAddr = ([127, 0, 0, 1], 1).into();
        Admission::new(slot, peer, peer.ip(), budget)
    }

    /// `serve` on 127.0.0.1 with a self-signed cert for `api.test` and one
    /// route, `GET /ok`.
    async fn spawn(limits: Limits) -> (SocketAddr, CertificateDer<'static>, CancellationToken) {
        let provider = rustls::crypto::ring::default_provider();
        let c = rcgen::generate_simple_self_signed(vec!["api.test".to_owned()]).unwrap();
        let cert = c.cert.der().clone();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()));
        let signer = provider.key_provider.load_private_key(key).unwrap();
        let (tx, rx) = watch::channel(Some(Arc::new(CertifiedKey::new(
            vec![cert.clone()],
            signer,
        ))));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = Router::new().route("/ok", axum::routing::get(|| async { "ok" }));
        let stop = CancellationToken::new();
        tokio::spawn({
            let stop = stop.clone();
            async move {
                serve(l, app, rx, limits, stop).await;
                drop(tx);
            }
        });
        (addr, cert, stop)
    }

    async fn tls(
        addr: SocketAddr,
        trust: &CertificateDer<'static>,
    ) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(trust.clone()).unwrap();
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let tcp = TcpStream::connect(addr).await?;
        tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(ServerName::try_from("api.test").unwrap(), tcp)
            .await
    }

    /// One keep-alive `GET /ok` on `s`: the response head.
    async fn get(s: &mut tokio_rustls::client::TlsStream<TcpStream>) -> std::io::Result<String> {
        s.write_all(b"GET /ok HTTP/1.1\r\nhost: api.test\r\n\r\n")
            .await?;
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if s.read(&mut b).await? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            head.push(b[0]);
        }
        let head = String::from_utf8_lossy(&head).to_lowercase();
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .map_or(0, |v| v.trim().parse().unwrap());
        s.read_exact(&mut vec![0u8; len]).await?;
        Ok(head)
    }

    async fn closed_within(s: &mut TcpStream, d: Duration) -> bool {
        tokio::time::timeout(d, async {
            let mut b = [0u8; 64];
            while matches!(s.read(&mut b).await, Ok(n) if n > 0) {}
        })
        .await
        .is_ok()
    }

    /// Connections that send nothing cannot fill the listener: a new client
    /// evicts the oldest, in all and from one address. They used to hold
    /// their slots for the 10 s handshake timeout while every new connection
    /// was refused.
    #[tokio::test]
    async fn silent_connections_cannot_lock_out_a_new_client() {
        for limits in [
            Limits {
                max_connections: 8,
                max_connections_per_ip: 0,
                ..Limits::default()
            },
            Limits {
                max_connections: 64,
                max_connections_per_ip: 4,
                ..Limits::default()
            },
        ] {
            let (addr, cert, stop) = spawn(limits).await;
            let mut silent = Vec::new();
            for _ in 0..8 {
                silent.push(TcpStream::connect(addr).await.unwrap());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            let served = tokio::time::timeout(Duration::from_secs(1), async {
                get(&mut tls(addr, &cert).await?).await
            })
            .await;
            let head = served
                .unwrap_or_else(|_| panic!("{limits:?}: locked out"))
                .unwrap();
            assert!(head.starts_with("http/1.1 200"), "{head}");
            stop.cancel();
        }
    }

    /// A connection that sends no `ClientHello` is closed after 2 s, not at
    /// the 10 s handshake timeout.
    #[tokio::test]
    async fn a_silent_connection_is_closed_at_the_client_hello_deadline() {
        let (addr, _cert, stop) = spawn(Limits::default()).await;
        let mut s = TcpStream::connect(addr).await.unwrap();
        let start = Instant::now();
        assert!(closed_within(&mut s, Duration::from_secs(4)).await);
        assert!(start.elapsed() >= Duration::from_millis(1500));
        stop.cancel();
    }

    /// A connection past TLS that has sent no request is still evictable.
    #[tokio::test]
    async fn an_idle_connection_after_tls_is_evicted_by_a_newer_one() {
        let limits = Limits {
            max_connections: 1,
            ..Limits::default()
        };
        let (addr, cert, stop) = spawn(limits).await;
        let mut idle = tls(addr, &cert).await.unwrap();
        let mut fresh = tls(addr, &cert).await.unwrap();
        let head = get(&mut fresh).await.unwrap();
        assert!(head.starts_with("http/1.1 200"), "{head}");
        let mut b = [0u8; 1];
        let gone = tokio::time::timeout(Duration::from_secs(1), idle.read(&mut b)).await;
        assert!(
            matches!(gone, Ok(Ok(0) | Err(_))),
            "the idle one was closed: {gone:?}"
        );
        stop.cancel();
    }

    /// A connection that has had a request is never evicted. A newer one
    /// gets 503 while every established slot is held, and is served once one
    /// frees.
    #[tokio::test]
    async fn established_connections_keep_their_slots_and_a_new_request_gets_503() {
        let limits = Limits {
            max_connections: 1,
            ..Limits::default()
        };
        let (addr, cert, stop) = spawn(limits).await;
        let mut held = tls(addr, &cert).await.unwrap();
        assert!(get(&mut held).await.unwrap().starts_with("http/1.1 200"));
        let mut late = tls(addr, &cert).await.unwrap();
        let refused = get(&mut late).await.unwrap();
        assert!(refused.starts_with("http/1.1 503"), "{refused}");
        assert!(refused.contains("retry-after: 1"), "{refused}");
        assert!(refused.contains("connection: close"), "{refused}");
        assert!(get(&mut held).await.unwrap().starts_with("http/1.1 200"));
        drop(held);
        let again = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(mut s) = tls(addr, &cert).await
                    && let Ok(h) = get(&mut s).await
                    && h.starts_with("http/1.1 200")
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(again.is_ok(), "served once the slot freed");
        stop.cancel();
    }

    /// After shutdown an HTTP/2 stream whose response body the peer never
    /// accepts (a zero flow-control window) cannot hold the connection open.
    #[tokio::test]
    async fn shutdown_drops_an_h2_connection_stuck_on_a_response_body() {
        let idle = Duration::from_millis(100);
        let limits = Limits {
            idle_timeout: idle,
            ..Limits::default()
        };
        let (server, client) = tokio::io::duplex(64 * 1024);
        let flight = Arc::new(InFlight::default());
        let svc = {
            let flight = Arc::clone(&flight);
            service_fn(move |_: hyper::Request<hyper::body::Incoming>| {
                let active = InFlight::start(&flight);
                async move {
                    drop(active);
                    Ok::<_, std::convert::Infallible>(hyper::Response::new("x".repeat(4096)))
                }
            })
        };
        let conn = http2::Builder::new(TokioExecutor::new())
            .timer(TokioTimer::new())
            .serve_connection(TokioIo::new(server), svc);
        let admission = admission(limits);
        let stop = CancellationToken::new();
        let driven = tokio::spawn({
            let (flight, stop) = (Arc::clone(&flight), stop.clone());
            async move {
                let conn = std::pin::pin!(conn);
                drive(
                    conn,
                    http2::Connection::graceful_shutdown,
                    &flight,
                    &admission,
                    limits,
                    stop,
                    true,
                )
                .await;
            }
        });

        let (mut send, conn) = hyper::client::conn::http2::Builder::new(TokioExecutor::new())
            .initial_stream_window_size(0)
            .handshake::<_, String>(TokioIo::new(client))
            .await
            .unwrap();
        tokio::spawn(async move { drop(conn.await) });
        let resp = send
            .send_request(hyper::Request::new(String::new()))
            .await
            .unwrap();
        assert_eq!(resp.status(), hyper::StatusCode::OK);

        stop.cancel();
        tokio::time::timeout(idle * 20, driven)
            .await
            .expect("the connection outlived shutdown")
            .unwrap();
        drop(resp);
    }

    /// A request that resolves just as the idle deadline elapses must re-arm
    /// the deadline, not lose the race to it and close the connection. `drive`
    /// is polled by hand so that, on the poll under test, the deadline timer
    /// has fired and the idle notification is pending, so both arms are ready, and
    /// an unbiased `select!` picks the deadline in about half of the rounds.
    #[tokio::test(start_paused = true)]
    async fn finished_request_beats_an_elapsed_idle_deadline() {
        let idle = Duration::from_millis(100);
        let limits = Limits {
            idle_timeout: idle,
            ..Limits::default()
        };
        for round in 0..32 {
            let flight = InFlight::default();
            let flight = Arc::new(flight);
            let (server, _client) = tokio::io::duplex(1024);
            let svc = service_fn(|_: hyper::Request<hyper::body::Incoming>| async {
                Ok::<_, std::convert::Infallible>(hyper::Response::new(String::new()))
            });
            let conn = http1::Builder::new().serve_connection(TokioIo::new(server), svc);
            let conn = pin!(conn);
            let admission = admission(limits);
            let mut drive = pin!(drive(
                conn,
                http1::Connection::graceful_shutdown,
                &flight,
                &admission,
                limits,
                CancellationToken::new(),
                false
            ));
            let poll_once = async |d: &mut std::pin::Pin<&mut dyn Future<Output = Exit>>| {
                poll_fn(|cx| Poll::Ready(d.as_mut().poll(cx).is_ready())).await
            };
            let mut d: std::pin::Pin<&mut dyn Future<Output = Exit>> = drive.as_mut();
            assert!(!poll_once(&mut d).await);
            // A request opens and finishes while `drive` is not running...
            drop(InFlight::start(&flight));
            // ...and the deadline elapses (the runtime fires timers on park).
            tokio::time::sleep(idle * 2).await;
            assert!(
                !poll_once(&mut d).await,
                "round {round}: closed after the request"
            );
            // The fresh bound still holds, so the idle connection closes.
            let mut closed = false;
            for _ in 0..8 {
                tokio::time::sleep(idle * 2).await;
                closed = poll_once(&mut d).await;
                if closed {
                    break;
                }
            }
            assert!(closed, "round {round}: never closed");
        }
    }
}

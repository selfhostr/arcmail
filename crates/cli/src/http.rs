//! L'écoute HTTP, bornée : un client muet, qui ne lit pas ou trop nombreux n'épuise ni les
//! descripteurs de fichiers ni la mémoire du serveur. `axum::serve` n'offre aucune de ces bornes.

use axum::{
    Router,
    extract::{ConnectInfo, Request},
};
use hyper::{
    body::Incoming,
    server::conn::http1,
    service::{Service, service_fn},
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{
    io::{self, IoSlice},
    net::SocketAddr,
    pin::{Pin, pin},
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::Sleep,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Au-delà, les nouvelles connexions attendent. Sous la limite habituelle de 1024
    /// descripteurs par processus, dont le moteur a besoin aussi.
    pub connections: usize,
    /// Pour recevoir des en-têtes complets, attente entre deux requêtes comprise.
    pub headers: Duration,
    /// Sans qu'un seul octet de la réponse ne parte.
    pub stall: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 512,
            headers: Duration::from_secs(30),
            stall: Duration::from_secs(60),
        }
    }
}

/// Connexions réservées à l'administration, prises sur le total.
const ADMINISTRATION: usize = 64;

impl Limits {
    /// Chaque port a ses places : la consultation, peut-être ouverte à tous, ne peut pas prendre
    /// celles de l'administration. Leur somme reste celle d'un processus.
    pub fn consultation() -> Self {
        let all = Self::default();
        Self {
            connections: all.connections - ADMINISTRATION,
            ..all
        }
    }

    pub fn administration() -> Self {
        Self {
            connections: ADMINISTRATION,
            ..Self::default()
        }
    }
}

/// Répond jusqu'à `stop`, puis laisse finir les requêtes en cours.
pub async fn serve(listener: TcpListener, router: Router, limits: Limits, stop: CancellationToken) {
    let places = Arc::new(Semaphore::new(limits.connections));
    loop {
        let next = async {
            let place = Arc::clone(&places).acquire_owned().await;
            (place, listener.accept().await)
        };
        let (place, accepted) = tokio::select! {
            () = stop.cancelled() => break,
            next = next => next,
        };
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(e) => {
                // Client déjà reparti, ou plus de descripteurs : inutile de tourner à vide.
                tracing::warn!(error = %e, "connexion refusée");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let (router, stop) = (router.clone(), stop.clone());
        tokio::spawn(async move {
            let _place = place;
            if let Err(e) = connection(stream, peer, router, limits, stop).await {
                tracing::debug!(error = %e, "connexion interrompue");
            }
        });
    }
    drop(listener);
    // Toutes les places rendues : plus aucune connexion.
    let all = u32::try_from(limits.connections).unwrap_or(u32::MAX);
    let _ = places.acquire_many(all).await;
}

async fn connection(
    stream: TcpStream,
    peer: SocketAddr,
    router: Router,
    limits: Limits,
    stop: CancellationToken,
) -> hyper::Result<()> {
    let router = TowerToHyperService::new(router);
    let service = service_fn(move |mut request: Request<Incoming>| {
        request.extensions_mut().insert(ConnectInfo(peer));
        router.call(request)
    });
    let stream = Patient {
        stream,
        stall: limits.stall,
        late: None,
    };
    let served = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(limits.headers)
        .serve_connection(TokioIo::new(stream), service);
    let mut served = pin!(served);
    tokio::select! {
        result = served.as_mut() => return result,
        () = stop.cancelled() => served.as_mut().graceful_shutdown(),
    }
    served.await
}

/// Une connexion dont l'écriture échoue quand le client ne lit plus rien depuis `stall`.
struct Patient {
    stream: TcpStream,
    stall: Duration,
    late: Option<Pin<Box<Sleep>>>,
}

impl Patient {
    fn written(
        &mut self,
        context: &mut Context<'_>,
        result: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if result.is_ready() {
            self.late = None;
            return result;
        }
        let stall = self.stall;
        let late = self
            .late
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(stall)));
        ready!(late.as_mut().poll(context));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl AsyncRead for Patient {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for Patient {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.stream).poll_write(context, data);
        self.written(context, result)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.stream).poll_write_vectored(context, data);
        self.written(context, result)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::ConnectInfo, routing::get};
    use futures::{StreamExt, stream};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        sync::mpsc,
        time::timeout,
    };

    const SHORT: Duration = Duration::from_millis(200);
    const LONG: Duration = Duration::from_secs(5);
    const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n";

    /// Prévient quand la réponse est abandonnée.
    struct Signal(mpsc::UnboundedSender<()>);

    impl Drop for Signal {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    async fn start(router: Router, limits: Limits) -> (SocketAddr, CancellationToken) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        tokio::spawn(serve(listener, router, limits, stop.clone()));
        (address, stop)
    }

    fn hello() -> Router {
        Router::new().route(
            "/",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        )
    }

    async fn answer(stream: &mut TcpStream) -> String {
        let mut buffer = [0; 1024];
        let n = timeout(SHORT, stream.read(&mut buffer)).await;
        n.map_or_else(
            |_| String::new(),
            |n| String::from_utf8_lossy(&buffer[..n.unwrap()]).into_owned(),
        )
    }

    #[tokio::test]
    async fn requests_are_answered_until_the_end() {
        let (address, stop) = start(hello(), Limits::default()).await;
        let mut client = TcpStream::connect(address).await.unwrap();
        for _ in 0..2 {
            client.write_all(REQUEST).await.unwrap();
            let text = answer(&mut client).await;
            assert!(text.starts_with("HTTP/1.1 200") && text.ends_with("127.0.0.1"));
        }
        stop.cancel();
        let mut rest = Vec::new();
        let closed = timeout(LONG, client.read_to_end(&mut rest)).await;
        assert_eq!(closed.unwrap().unwrap(), 0);
        assert!(TcpStream::connect(address).await.is_err());
    }

    #[tokio::test]
    async fn a_silent_client_is_disconnected() {
        let limits = Limits {
            headers: SHORT,
            ..Default::default()
        };
        let (address, _stop) = start(hello(), limits).await;
        for start in [&b""[..], b"GET / HTTP/1.1\r\nHost:"] {
            let mut client = TcpStream::connect(address).await.unwrap();
            client.write_all(start).await.unwrap();
            let mut rest = Vec::new();
            let closed = timeout(LONG, client.read_to_end(&mut rest)).await;
            assert!(closed.is_ok(), "connexion muette gardée");
        }
    }

    #[tokio::test]
    async fn a_client_that_stops_reading_is_disconnected() {
        let (sender, mut ended) = mpsc::unbounded_channel();
        let endless = Router::new().route(
            "/",
            get(move || async move {
                let signal = Signal(sender);
                let chunk = move |_| {
                    let _held = &signal;
                    Ok::<_, io::Error>(vec![0u8; 64 << 10])
                };
                Body::from_stream(stream::repeat(()).map(chunk))
            }),
        );
        let limits = Limits {
            stall: SHORT,
            ..Default::default()
        };
        let (address, _stop) = start(endless, limits).await;
        let mut client = TcpStream::connect(address).await.unwrap();
        client.write_all(REQUEST).await.unwrap();
        let end = timeout(LONG, ended.recv()).await;
        assert_eq!(end, Ok(Some(())), "réponse non lue gardée");
    }

    #[tokio::test]
    async fn connections_are_capped() {
        let limits = Limits {
            connections: 1,
            ..Default::default()
        };
        let (address, _stop) = start(hello(), limits).await;
        let mut first = TcpStream::connect(address).await.unwrap();
        first.write_all(REQUEST).await.unwrap();
        assert!(answer(&mut first).await.starts_with("HTTP/1.1 200"));
        let mut second = TcpStream::connect(address).await.unwrap();
        second.write_all(REQUEST).await.unwrap();
        assert_eq!(answer(&mut second).await, "");
        drop(first);
        assert!(answer(&mut second).await.starts_with("HTTP/1.1 200"));
    }
}

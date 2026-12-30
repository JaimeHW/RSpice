//! The connection of a live session on the desktop.
//!
//! It goes the way the account's requests go: through the system's proxy, when
//! there is one, and trusting the certificates that the system trusts.

use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt as _, StreamExt as _};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::proxy::{SocksV4, SocksV5, Tunnel};
use hyper_util::client::proxy::matcher::Matcher;
use hyper_util::rt::TokioIo;
use rspice_cloud_client::contract::LIVE_SESSION_PROTOCOL;
use rustls_platform_verifier::ConfigVerifierExt as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::{Uri, header::SEC_WEBSOCKET_PROTOCOL};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Bytes, Message};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt as _;

/// The way to the server: a plain connection, or one through a proxy.
trait Way: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Way for T {}

type Socket = WebSocketStream<MaybeTlsStream<Box<dyn Way>>>;

pub(super) struct Writer(SplitSink<Socket, Message>);
pub(super) struct Reader(SplitStream<Socket>);

pub(super) enum Incoming {
    Message(Bytes),
    Closed { code: Option<u16>, reason: String },
}

pub(super) async fn sleep(time: Duration) {
    tokio::time::sleep(time).await;
}

pub(super) async fn connect(
    api_origin: &str,
    endpoint: &str,
    ticket: &str,
) -> Option<(Writer, Reader)> {
    let tls = Arc::new(rustls::ClientConfig::with_platform_verifier().ok()?);
    let way = reach(api_origin, &Matcher::from_system(), &tls).await?;
    let address = api_origin.replacen("http", "ws", 1) + endpoint;
    let mut request = address.into_client_request().ok()?;
    request.headers_mut().insert(
        SEC_WEBSOCKET_PROTOCOL,
        format!("{LIVE_SESSION_PROTOCOL}, {ticket}").parse().ok()?,
    );
    let (socket, response) = tokio_tungstenite::client_async_tls_with_config(
        request,
        way,
        None,
        Some(Connector::Rustls(tls)),
    )
    .await
    .inspect_err(|error| log::info!("live session: {error}"))
    .ok()?;
    if response.headers().get(SEC_WEBSOCKET_PROTOCOL)? != LIVE_SESSION_PROTOCOL {
        return None;
    }
    let (writer, reader) = socket.split();
    Some((Writer(writer), Reader(reader)))
}

/// Reach the server through the proxy that `proxies` names for it. A server
/// without TLS is one on this computer, which no proxy stands in front of.
async fn reach(
    api_origin: &str,
    proxies: &Matcher,
    tls: &Arc<rustls::ClientConfig>,
) -> Option<Box<dyn Way>> {
    let server: Uri = api_origin.parse().ok()?;
    let mut direct = HttpConnector::new();
    direct.enforce_http(false);
    let proxy = proxies
        .intercept(&server)
        .filter(|_| server.scheme_str() == Some("https"));
    let Some(proxy) = proxy else {
        return Some(Box::new(direct.oneshot(server).await.ok()?.into_inner()));
    };
    let address = proxy.uri().clone();
    let (user, password) = proxy
        .raw_auth()
        .map_or(("", ""), |(user, password)| (user, password));
    match address.scheme_str() {
        Some("socks4" | "socks4a") => {
            let mut way = SocksV4::new(address, direct);
            Some(Box::new(way_to(&mut way, server).await?.into_inner()))
        }
        Some("socks5" | "socks5h") => {
            let mut way = SocksV5::new(address, direct);
            if !user.is_empty() {
                way = way.with_auth(user.to_owned(), password.to_owned());
            }
            Some(Box::new(way_to(&mut way, server).await?.into_inner()))
        }
        _ => {
            let to_proxy = hyper_rustls::HttpsConnectorBuilder::new()
                .with_tls_config(rustls::ClientConfig::clone(tls))
                .https_or_http()
                .enable_http1()
                .wrap_connector(direct);
            let mut way = Tunnel::new(address, to_proxy);
            if let Some(credentials) = proxy.basic_auth() {
                way = way.with_auth(credentials.clone());
            }
            Some(Box::new(TokioIo::new(way_to(&mut way, server).await?)))
        }
    }
}

async fn way_to<W: tower::Service<Uri>>(way: &mut W, server: Uri) -> Option<W::Response>
where
    W::Error: std::fmt::Display,
{
    way.oneshot(server)
        .await
        .inspect_err(|error| log::info!("live session: the proxy gave no way: {error}"))
        .ok()
}

impl Writer {
    /// Whether the connection took the message.
    pub(super) async fn send(&mut self, message: Vec<u8>) -> bool {
        self.0.send(Message::Binary(message.into())).await.is_ok()
    }
}

impl Reader {
    pub(super) async fn next(&mut self) -> Incoming {
        loop {
            match self.0.next().await {
                Some(Ok(Message::Binary(message))) => return Incoming::Message(message),
                Some(Ok(Message::Close(frame))) => {
                    return Incoming::Closed {
                        code: frame.as_ref().map(|frame| frame.code.into()),
                        reason: frame.map_or_else(String::new, |frame| frame.reason.to_string()),
                    };
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => {
                    return Incoming::Closed {
                        code: None,
                        reason: String::new(),
                    };
                }
            }
        }
    }
}

/// Close the connection with `code` and wait until the server has heard it.
pub(super) async fn close(mut writer: Writer, mut reader: Reader, code: u16) {
    let close = CloseFrame {
        code: code.into(),
        reason: "".into(),
    };
    if writer.0.send(Message::Close(Some(close))).await.is_ok() {
        while let Incoming::Message(_) = reader.next().await {}
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;

    /// The server is reached through the system's proxy, which is asked for a
    /// tunnel to the server itself and given the credentials set for it.
    #[test]
    fn a_session_connects_through_the_proxy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let proxy = format!(
            "http://user:pass@{}",
            listener.local_addr().expect("address")
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).expect("request");
                request.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\n\r\n")
                .expect("tunnel");
            stream.read_to_end(&mut request).expect("tunnelled bytes");
            String::from_utf8(request)
                .expect("text")
                .to_ascii_lowercase()
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let tls = Arc::new(rustls::ClientConfig::with_platform_verifier().expect("trust"));
            let proxies = Matcher::builder().https(proxy).build();
            let mut way = reach("https://api.rspice.app", &proxies, &tls)
                .await
                .expect("tunnel");
            tokio::io::AsyncWriteExt::write_all(&mut way, b"to the server")
                .await
                .expect("tunnelled bytes");
        });
        let request = server.join().expect("proxy");
        assert!(
            request.starts_with("connect api.rspice.app:443 "),
            "{request}"
        );
        assert!(
            request.contains("proxy-authorization: basic dxnlcjpwyxnz\r\n"),
            "{request}"
        );
        assert!(request.ends_with("\r\n\r\nto the server"), "{request}");
    }
}

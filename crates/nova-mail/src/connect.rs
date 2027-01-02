//! 连到邮箱的服务器。先直连；不行再走系统里设置的代理，在国内用 Gmail 时需要。

use std::{io, net::SocketAddr, time::Duration};

use lettre::transport::smtp::client::AsyncTokioStream;
use nova_core::tr;
use nova_providers::{Url, system_proxy};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    net::TcpStream,
    time::timeout,
};

const CONNECT: Duration = Duration::from_secs(10);

pub(crate) trait Stream:
    AsyncRead + AsyncWrite + Send + Sync + Unpin + std::fmt::Debug
{
}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin + std::fmt::Debug> Stream for T {}

/// 收信和发信共用的连接。
#[derive(Debug)]
pub(crate) struct Line(Box<dyn Stream>);

impl AsyncRead for Line {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut *self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Line {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut *self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut *self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut *self.0).poll_shutdown(cx)
    }
}

impl AsyncTokioStream for Line {
    fn peer_addr(&self) -> io::Result<SocketAddr> {
        // 只用来写日志。
        Ok(SocketAddr::from(([0, 0, 0, 0], 0)))
    }
}

/// `secure` 时一连上就加密，证书不对就失败。
pub(crate) async fn connect(host: &str, port: u16, secure: bool) -> Result<Line, String> {
    let direct = timeout(CONNECT, TcpStream::connect((host, port))).await;
    let stream = match direct {
        Ok(Ok(stream)) => stream,
        _ => match through_proxy(host, port).await {
            Some(stream) => stream,
            None => {
                return Err(format!(
                    "{} ({host}:{port})",
                    tr(
                        "连不上邮箱的服务器。请检查网络；Gmail 在国内要打开 VPN",
                        "Cannot reach the mail server. Check your network"
                    )
                ));
            }
        },
    };
    if !secure {
        return Ok(Line(Box::new(stream)));
    }
    let failed = |error: &dyn std::fmt::Display| {
        format!(
            "{}: {error}",
            tr(
                "和邮箱服务器的加密连接没有建立，为了安全没有继续",
                "No secure connection to the mail server, so nothing was sent"
            )
        )
    };
    let tls = tokio_native_tls::native_tls::TlsConnector::new().map_err(|e| failed(&e))?;
    let tls = tokio_native_tls::TlsConnector::from(tls);
    match timeout(CONNECT, tls.connect(host, stream)).await {
        Ok(Ok(stream)) => Ok(Line(Box::new(stream))),
        Ok(Err(error)) => Err(failed(&error)),
        Err(_) => Err(failed(&tr("等了太久", "it took too long"))),
    }
}

/// 让 HTTP 代理接通一条线。Clash 之类的软件都支持。
async fn through_proxy(host: &str, port: u16) -> Option<TcpStream> {
    let url = Url::parse(&format!("https://{host}/")).ok()?;
    let (scheme, (proxy, proxy_port)) = system_proxy(&url)?;
    if !scheme.starts_with("http://") {
        return None;
    }
    let work = async {
        let mut stream = TcpStream::connect((proxy.as_str(), proxy_port))
            .await
            .ok()?;
        let ask = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n");
        stream.write_all(ask.as_bytes()).await.ok()?;
        // 一个字节一个字节读，免得把后面的内容也读走。
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.ok()?);
            if head.len() > 8192 {
                return None;
            }
        }
        let status = head.split(|byte| *byte == b' ').nth(1)?;
        (status == b"200").then_some(stream)
    };
    timeout(CONNECT, work).await.ok()?
}

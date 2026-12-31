// SPDX-License-Identifier: GPL-2.0-or-later

//! Where a socket is: `tcp:HOST:PORT` on every host, or a Unix socket
//! (`unix:PATH` or a bare path) where the host has them.
//!
//! `e200-sim serve` listens at the first with `--tcp HOST:PORT` and at the
//! second with `--unix PATH`.

use std::fmt;
use std::io;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::str::FromStr;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

/// The two directions of a connection, whatever carries it.
pub type ReadHalf = Box<dyn AsyncRead + Send + Unpin>;
pub type WriteHalf = Box<dyn AsyncWrite + Send + Unpin>;

/// Windows takes 2 s to report that nothing listens on a local port.
const ATTEMPT: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(try_from = "String")]
pub enum Address {
    /// `HOST:PORT`
    Tcp(String),
    Unix(PathBuf),
}

impl FromStr for Address {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        if let Some(addr) = text.strip_prefix("tcp:") {
            let port = addr.rsplit_once(':').map(|(_, port)| port.parse::<u16>());
            return match port {
                Some(Ok(_)) => Ok(Self::Tcp(addr.to_string())),
                _ => Err(format!("{text}: expected tcp:HOST:PORT")),
            };
        }
        let path = text.strip_prefix("unix:").unwrap_or(text);
        if path.is_empty() {
            return Err("expected tcp:HOST:PORT or the path of a Unix socket".into());
        }
        if cfg!(not(unix)) {
            return Err(format!(
                "{path}: Unix sockets are not supported on this host; use tcp:HOST:PORT"
            ));
        }
        Ok(Self::Unix(path.into()))
    }
}

impl From<&Address> for Address {
    fn from(address: &Address) -> Self {
        address.clone()
    }
}

impl TryFrom<String> for Address {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(addr) => write!(f, "tcp:{addr}"),
            Self::Unix(path) => write!(f, "unix:{}", path.display()),
        }
    }
}

/// A connection of either kind.
pub enum Stream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
}

/// A connection that blocks its thread.
pub trait Blocking: Read + Write {}
impl<T: Read + Write> Blocking for T {}

impl Stream {
    fn tcp(stream: TcpStream) -> io::Result<Self> {
        // Lockstep sends one short line and waits for the answer.
        stream.set_nodelay(true)?;
        Ok(Self::Tcp(stream))
    }

    pub fn split(self) -> (ReadHalf, WriteHalf) {
        match self {
            Self::Tcp(stream) => {
                let (read, write) = stream.into_split();
                (Box::new(read), Box::new(write))
            }
            #[cfg(unix)]
            Self::Unix(stream) => {
                let (read, write) = stream.into_split();
                (Box::new(read), Box::new(write))
            }
        }
    }

    /// For the end of a session, where no runtime may be left to wait on.
    /// `timeout` bounds each read and each write.
    pub(crate) fn into_blocking(self, timeout: Duration) -> io::Result<Box<dyn Blocking>> {
        Ok(match self {
            Self::Tcp(stream) => {
                let stream = stream.into_std()?;
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(timeout))?;
                stream.set_write_timeout(Some(timeout))?;
                Box::new(stream)
            }
            #[cfg(unix)]
            Self::Unix(stream) => {
                let stream = stream.into_std()?;
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(timeout))?;
                stream.set_write_timeout(Some(timeout))?;
                Box::new(stream)
            }
        })
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_read(cx, buf),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_write(cx, buf),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_flush(cx),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_shutdown(cx),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

// Implements: SRS135
impl Address {
    /// One attempt; the caller decides how long to go on trying.
    pub async fn connect(&self) -> io::Result<Stream> {
        match self {
            Self::Tcp(addr) => {
                let stream = tokio::time::timeout(ATTEMPT, TcpStream::connect(addr))
                    .await
                    .map_err(|_| io::Error::from(io::ErrorKind::ConnectionRefused))??;
                Stream::tcp(stream)
            }
            #[cfg(unix)]
            Self::Unix(path) => Ok(Stream::Unix(tokio::net::UnixStream::connect(path).await?)),
            #[cfg(not(unix))]
            Self::Unix(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

/// A server that accepts either kind.
pub enum Listener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener, PathBuf),
}

// Implements: SRS136
impl Listener {
    pub async fn bind(at: &Address) -> io::Result<Self> {
        match at {
            Address::Tcp(addr) => {
                let listener = TcpListener::bind(addr).await?;
                // There is no password: whoever connects drives the board.
                if !listener.local_addr()?.ip().is_loopback() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{at} is not a loopback address"),
                    ));
                }
                Ok(Self::Tcp(listener))
            }
            #[cfg(unix)]
            Address::Unix(path) => {
                use std::os::unix::fs::FileTypeExt;
                // Only a socket left by an earlier run, never another file.
                if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
                    std::fs::remove_file(path)?;
                }
                let listener = tokio::net::UnixListener::bind(path)?;
                Ok(Self::Unix(listener, path.clone()))
            }
            #[cfg(not(unix))]
            Address::Unix(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    /// Where it listens, with the port the host chose for port 0.
    pub fn address(&self) -> io::Result<Address> {
        Ok(match self {
            Self::Tcp(listener) => Address::Tcp(listener.local_addr()?.to_string()),
            #[cfg(unix)]
            Self::Unix(_, path) => Address::Unix(path.clone()),
        })
    }

    pub async fn accept(&self) -> io::Result<(ReadHalf, WriteHalf)> {
        match self {
            Self::Tcp(listener) => Ok(Stream::tcp(listener.accept().await?.0)?.split()),
            #[cfg(unix)]
            Self::Unix(listener, _) => Ok(Stream::Unix(listener.accept().await?.0).split()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_text_round_trips() {
        let e: Address = "tcp:127.0.0.1:5744".parse().unwrap();
        assert_eq!(e, Address::Tcp("127.0.0.1:5744".into()));
        assert_eq!(e.to_string(), "tcp:127.0.0.1:5744");
        for bad in [
            "tcp:",
            "tcp:127.0.0.1",
            "tcp:127.0.0.1:x",
            "tcp:h:70000",
            "",
        ] {
            assert!(bad.parse::<Address>().is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_is_a_unix_socket() {
        for text in ["unix:/tmp/a,b.sock", "/tmp/a,b.sock"] {
            let e: Address = text.parse().unwrap();
            assert_eq!(e, Address::Unix("/tmp/a,b.sock".into()));
            assert_eq!(e.to_string(), "unix:/tmp/a,b.sock");
        }
    }

    #[cfg(not(unix))]
    #[test]
    fn a_path_is_refused_with_the_way_out() {
        let e = "/tmp/sil.sock".parse::<Address>().unwrap_err();
        assert!(e.contains("use tcp:HOST:PORT"), "{e}");
    }

    // Verifies: SRS136
    // Verifies: STD136
    #[tokio::test]
    async fn only_loopback_is_served() {
        let any: Address = "tcp:0.0.0.0:0".parse().unwrap();
        let e = Listener::bind(&any).await.err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    }

    /// A line crosses in both directions, whatever carries it.
    async fn round_trip(at: &Address) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = Listener::bind(at).await.unwrap();
        let to = listener.address().unwrap();
        let server = tokio::spawn(async move {
            let (mut read, mut write) = listener.accept().await.unwrap();
            let mut buf = [0u8; 3];
            read.read_exact(&mut buf).await.unwrap();
            write.write_all(&buf).await.unwrap();
        });
        let (mut read, mut write) = to.connect().await.unwrap().split();
        write.write_all(b"abc").await.unwrap();
        let mut got = Vec::new();
        read.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"abc");
        server.await.unwrap();
    }

    // Verifies: SRS135
    // Verifies: STD135
    #[tokio::test]
    async fn tcp_carries_both_directions() {
        round_trip(&"tcp:127.0.0.1:0".parse().unwrap()).await;
    }

    // Verifies: SRS135
    // Verifies: STD135
    #[cfg(unix)]
    #[tokio::test]
    async fn a_unix_socket_carries_both_directions_and_is_reused() {
        let path = std::env::temp_dir().join(format!("qsi-address-{}.sock", std::process::id()));
        let at = Address::Unix(path.clone());
        round_trip(&at).await;
        // The socket file of the first run is still there.
        round_trip(&at).await;
        std::fs::remove_file(&path).unwrap();
        // Any other file stays.
        std::fs::write(&path, "keep").unwrap();
        assert!(Listener::bind(&at).await.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
        std::fs::remove_file(&path).unwrap();
    }
}

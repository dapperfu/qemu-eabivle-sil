// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! Where a socket is: `tcp:HOST:PORT` on every host, or a Unix socket
//! (`unix:PATH` or a bare path) where the host has them.
//!
//! The text form is the one QEMU takes in `sil=` and `-qmp`, so one string
//! configures both ends.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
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

fn split_tcp(stream: TcpStream) -> io::Result<(ReadHalf, WriteHalf)> {
    // Lockstep sends one short line and waits for the answer.
    stream.set_nodelay(true)?;
    let (read, write) = stream.into_split();
    Ok((Box::new(read), Box::new(write)))
}

#[cfg(unix)]
fn split_unix(stream: tokio::net::UnixStream) -> (ReadHalf, WriteHalf) {
    let (read, write) = stream.into_split();
    (Box::new(read), Box::new(write))
}

// Implements: SRS109
impl Address {
    /// One attempt; the caller decides how long to go on trying.
    pub async fn connect(&self) -> io::Result<(ReadHalf, WriteHalf)> {
        match self {
            Self::Tcp(addr) => {
                let stream = tokio::time::timeout(ATTEMPT, TcpStream::connect(addr))
                    .await
                    .map_err(|_| io::Error::from(io::ErrorKind::ConnectionRefused))??;
                split_tcp(stream)
            }
            #[cfg(unix)]
            Self::Unix(path) => Ok(split_unix(tokio::net::UnixStream::connect(path).await?)),
            #[cfg(not(unix))]
            Self::Unix(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    /// `N` different local TCP addresses for a QEMU about to be started.
    /// All are held until all are known, so they differ.
    pub fn free_tcp<const N: usize>() -> io::Result<[Self; N]> {
        let held = (0..N)
            .map(|_| std::net::TcpListener::bind(("127.0.0.1", 0)))
            .collect::<io::Result<Vec<_>>>()?;
        let mut out = Vec::with_capacity(N);
        for listener in &held {
            out.push(Self::Tcp(listener.local_addr()?.to_string()));
        }
        Ok(out.try_into().expect("N addresses"))
    }

    /// The value of a QEMU option that listens here, such as `sil=` or the
    /// start of `-qmp`. QEMU reads a doubled comma as one.
    pub fn qemu_value(&self) -> String {
        self.to_string().replace(',', ",,")
    }
}

/// A server that accepts either kind.
pub enum Listener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener, PathBuf),
}

// Implements: SRS110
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
            Self::Tcp(listener) => split_tcp(listener.accept().await?.0),
            #[cfg(unix)]
            Self::Unix(listener, _) => Ok(split_unix(listener.accept().await?.0)),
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
            assert_eq!(e.qemu_value(), "unix:/tmp/a,,b.sock");
        }
    }

    #[cfg(not(unix))]
    #[test]
    fn a_path_is_refused_with_the_way_out() {
        let e = "/tmp/sil.sock".parse::<Address>().unwrap_err();
        assert!(e.contains("use tcp:HOST:PORT"), "{e}");
    }

    #[test]
    fn free_addresses_differ() {
        let [a, b] = Address::free_tcp().unwrap();
        assert_ne!(a, b);
    }

    // Verifies: SRS110
    // Verifies: STD110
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
        let (mut read, mut write) = to.connect().await.unwrap();
        write.write_all(b"abc").await.unwrap();
        let mut got = Vec::new();
        read.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"abc");
        server.await.unwrap();
    }

    // Verifies: SRS109
    // Verifies: STD109
    #[tokio::test]
    async fn tcp_carries_both_directions() {
        round_trip(&"tcp:127.0.0.1:0".parse().unwrap()).await;
    }

    // Verifies: SRS109
    // Verifies: STD109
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

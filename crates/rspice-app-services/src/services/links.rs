//! Links handed to the RSpice that runs.
//!
//! The system opens a link with a new start of RSpice. When a window is open
//! already, that start hands the link to it and ends. A window takes links on
//! an address of this computer, from whoever knows the key that it wrote in
//! the record beside the preferences.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use uuid::Uuid;

/// How long either side waits for the other.
const PATIENCE: Duration = Duration::from_secs(2);
/// More than any link has.
const LONGEST: u64 = 4096;

/// Where a window takes links.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Door {
    port: u16,
    key: Uuid,
    /// The process that a new start lets come to the front.
    pub process: u32,
}

impl Door {
    /// Take links from now on, and give each to `take`.
    pub fn open(take: impl Fn(String) + Send + 'static) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let door = Self {
            port: listener.local_addr()?.port(),
            key: Uuid::new_v4(),
            process: std::process::id(),
        };
        let key = door.key;
        std::thread::Builder::new()
            .name("rspice-links".to_owned())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    if let Ok(link) = taken(&stream, key) {
                        take(link);
                    }
                }
            })?;
        Ok(door)
    }

    /// Hand `link` to the window behind the door. False when it does not
    /// answer.
    pub fn hand(&self, link: &str) -> bool {
        let handed = || -> io::Result<bool> {
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
            let mut stream = TcpStream::connect_timeout(&address, PATIENCE)?;
            stream.set_read_timeout(Some(PATIENCE))?;
            stream.write_all(format!("{}\n{link}\n", self.key).as_bytes())?;
            let mut answer = String::new();
            BufReader::new(stream.take(LONGEST)).read_line(&mut answer)?;
            Ok(answer.trim_end() == self.process.to_string())
        };
        handed().unwrap_or(false)
    }
}

/// The link that `stream` brings, when it knows the key.
fn taken(stream: &TcpStream, key: Uuid) -> io::Result<String> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let mut lines = BufReader::new(stream.take(LONGEST)).lines();
    let mut line = || {
        lines
            .next()
            .unwrap_or(Err(io::ErrorKind::UnexpectedEof.into()))
    };
    if line()? != key.to_string() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let link = line()?;
    writeln!(&mut &*stream, "{}", std::process::id())?;
    Ok(link)
}

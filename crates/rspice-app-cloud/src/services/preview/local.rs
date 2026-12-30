//! The preview at an address of this computer, for the browser that is
//! installed on it.

use std::io::{self, BufRead as _, BufReader, Read as _, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use rspice_publication::page;

use super::{Draft, Shown};

/// How long a preview answers that nobody closes.
const OPEN: Duration = Duration::from_secs(30 * 60);
/// How long a browser may take for one request.
const PATIENCE: Duration = Duration::from_secs(20);
/// The longest request that is read.
const MOST_ASKED: u64 = 16 * 1024;

/// A page that this computer shows until this is dropped.
pub struct Preview {
    url: String,
    closed: Arc<AtomicBool>,
    /// Gone with the preview, which ends the wait of the thread that closes
    /// it.
    _open: mpsc::Sender<()>,
}

impl Preview {
    /// Show `draft` at an address of this computer.
    pub fn show(draft: Draft) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let shown = Arc::new(Shown::new(draft, ""));
        let url = format!("http://{address}{}", shown.address());
        let closed = Arc::new(AtomicBool::new(false));
        let (open, ended) = mpsc::channel();
        let ends = Arc::clone(&closed);
        std::thread::Builder::new()
            .name("rspice-preview-end".to_owned())
            .spawn(move || {
                let _ = ended.recv_timeout(OPEN);
                ends.store(true, Ordering::Release);
                // The listener waits for a visitor, so one tells it.
                let _ = TcpStream::connect(address);
            })?;
        let ends = Arc::clone(&closed);
        std::thread::Builder::new()
            .name("rspice-preview".to_owned())
            .spawn(move || {
                for visitor in listener.incoming() {
                    if ends.load(Ordering::Acquire) {
                        return;
                    }
                    let Ok(visitor) = visitor else { continue };
                    let shown = Arc::clone(&shown);
                    let answered = std::thread::Builder::new()
                        .name("rspice-preview-answer".to_owned())
                        .spawn(move || answer(&shown, address, visitor));
                    if let Err(error) = answered {
                        log::warn!("the preview of a page did not answer: {error}");
                    }
                }
            })?;
        Ok(Self {
            url,
            closed,
            _open: open,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether the address still answers.
    pub fn is_open(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
    }
}

/// Answer one request, and close the connection.
fn answer(shown: &Shown, address: SocketAddr, mut visitor: TcpStream) -> io::Result<()> {
    visitor.set_read_timeout(Some(PATIENCE))?;
    visitor.set_write_timeout(Some(PATIENCE))?;
    let asked = read_request(&visitor)?;
    let file = asked
        .filter(|asked| asked.host == address.to_string())
        .and_then(|asked| shown.file(&asked.path));
    let Some(file) = file else {
        return visitor.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    };
    let mut head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
         Content-Security-Policy: {}\r\nX-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\nCache-Control: no-store\r\n\
         Connection: close\r\n",
        file.content_type,
        file.bytes.len(),
        page::POLICY,
    );
    if file.gzip {
        head.push_str("Content-Encoding: gzip\r\n");
    }
    if file.file_name.is_some() {
        // The page names the file that it saves.
        head.push_str("Content-Disposition: attachment\r\n");
    }
    head.push_str("\r\n");
    visitor.write_all(head.as_bytes())?;
    visitor.write_all(&file.bytes)
}

struct Asked {
    path: String,
    host: String,
}

/// The address that a browser asks for. Nothing when it asks for something
/// that a preview does not have.
fn read_request(visitor: &TcpStream) -> io::Result<Option<Asked>> {
    let mut lines = BufReader::new(visitor.take(MOST_ASKED)).lines();
    let Some(first) = lines.next().transpose()? else {
        return Ok(None);
    };
    let mut host = String::new();
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("host")
        {
            value.trim().clone_into(&mut host);
        }
    }
    let mut words = first.split(' ');
    let path = match (words.next(), words.next()) {
        (Some("GET"), Some(address)) => address.split('?').next().unwrap_or_default().to_owned(),
        _ => return Ok(None),
    };
    Ok(Some(Asked { path, host }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_publication::format::{FileKind, Page};
    use rspice_publication::pack::Packer;
    use rspice_publication::page::Version;

    fn draft() -> Draft {
        let mut packer = Packer::new();
        let text = packer.add(FileKind::Text, b"R1 in out 1k").unwrap();
        let mut page: Page = serde_json::from_value(serde_json::json!({
            "format": rspice_publication::format::FORMAT,
            "app_version": "1",
            "title": "Divider",
            "author": "Ada",
            "licence": "all-rights-reserved",
            "opens": {},
            "store": [],
            "parts": [],
        }))
        .expect("a page");
        page.texts = serde_json::from_value(serde_json::json!([
            { "name": "Netlist", "language": "spice", "file": text }
        ]))
        .expect("a text");
        Draft {
            packed: Arc::new(packer.finish(page).expect("a page")),
            slug: "divider-1a2b".to_owned(),
            version: Version {
                number: 1,
                published: 0,
                changes: String::new(),
                removed: false,
            },
            listed: false,
            origin: "https://share.rspice.app".to_owned(),
        }
    }

    fn ask(url: &str, host: Option<&str>) -> io::Result<String> {
        let rest = url.strip_prefix("http://").expect("an address");
        let (address, path) = rest.split_at(rest.find('/').expect("a path"));
        let mut stream = TcpStream::connect(address)?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\n\r\n",
            host.unwrap_or(address)
        )?;
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer)?;
        Ok(String::from_utf8_lossy(&answer).into_owned())
    }

    #[test]
    fn a_preview_answers_only_to_its_key_and_until_it_is_closed() {
        let preview = Preview::show(draft()).expect("the preview opens");
        let url = preview.url().to_owned();
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        assert!(ask(&url, None).unwrap().contains("Divider, by Ada"));
        assert!(
            ask(&format!("{url}/v1/f/0"), None)
                .unwrap()
                .ends_with("R1 in out 1k")
        );

        let host = url[..url[7..].find('/').unwrap() + 7].to_owned();
        for wrong in [
            format!("{host}/divider-1a2b"),
            format!("{host}/{}/divider-1a2b", uuid::Uuid::new_v4().simple()),
            format!("{host}/_page/x/main.js"),
            format!("{url}/v2/f/0"),
        ] {
            assert!(
                ask(&wrong, None).unwrap().starts_with("HTTP/1.1 404"),
                "{wrong}"
            );
        }
        // Another site that has its name lead to this computer.
        assert!(
            ask(&url, Some("example.com"))
                .unwrap()
                .starts_with("HTTP/1.1 404")
        );

        drop(preview);
        for _ in 0..200 {
            if ask(&url, None).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the address still answers");
    }
}

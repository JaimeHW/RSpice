//! A page that somebody published: its link, and the project on it.
//!
//! Anyone can publish a page, so nothing in the project is trusted. It passes
//! the checks of an opened file, and what it says of the computer it was made
//! on is taken out of it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use rspice_app_publish::LONGEST_PROJECT;
use rspice_app_services::io::ProjectSnapshot;
use rspice_publication::check::{MAX_DESCRIPTION_BYTES, check, valid_slug};
use rspice_publication::format::{BasedOn, FORMAT, Page};

/// What a link to a page starts with that RSpice opens.
pub const SCHEME: &str = "rspice://share/";

/// The link of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    slug: String,
    /// The newest version, when the link names none.
    version: Option<u32>,
}

impl Link {
    /// Read `text` as a link to a page on `origin`: the address of the page
    /// in a browser, with or without its scheme, or the link that opens
    /// RSpice.
    pub fn parse(text: &str, origin: &str) -> Option<Self> {
        let text = text.trim();
        let host = origin.split_once("://").map_or(origin, |(_, host)| host);
        let starts = [SCHEME.to_owned(), format!("{origin}/"), format!("{host}/")];
        let path = starts.iter().find_map(|start| {
            let given = text.get(..start.len())?;
            given
                .eq_ignore_ascii_case(start)
                .then(|| &text[start.len()..])
        })?;
        let path = path.split(['?', '#']).next()?;
        let mut parts = path.trim_end_matches('/').split('/');
        let slug = parts.next().filter(|slug| valid_slug(slug))?.to_owned();
        let version = match parts.next() {
            None => None,
            Some(version) => Some(version_number(version)?),
        };
        parts.next().is_none().then_some(Self { slug, version })
    }

    /// The address of the page in a browser.
    pub fn url(&self, origin: &str) -> String {
        match self.version {
            Some(version) => format!("{origin}/{}/v{version}", self.slug),
            None => format!("{origin}/{}", self.slug),
        }
    }
}

/// The number in `v3`.
fn version_number(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('v')?;
    let is_plain = digits.bytes().all(|byte| byte.is_ascii_digit()) && !digits.starts_with('0');
    is_plain.then(|| digits.parse().ok()).flatten()
}

/// The project of a page, ready to be opened.
#[derive(Debug)]
pub struct SharedProject {
    pub project: ProjectSnapshot,
    /// The address of the version it is from.
    pub url: String,
}

/// Why the project of a page was not opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    NotFound,
    /// The page, or this version of it, is not published any more.
    Gone,
    /// The author left the project out.
    NoProject,
    /// A newer RSpice made the page.
    Newer,
    NoConnection,
    TooLarge,
    /// The project does not open, and why.
    Unreadable(String),
}

/// How far the download is.
#[derive(Debug, Default)]
pub struct Load {
    title: OnceLock<String>,
    read: AtomicU64,
    of: AtomicU64,
    stopped: AtomicBool,
}

impl Load {
    /// The title of the page, once it is known.
    pub fn title(&self) -> Option<&str> {
        self.title.get().map(String::as_str)
    }

    /// The bytes that are here, and how many there are.
    pub fn progress(&self) -> (u64, u64) {
        (
            self.read.load(Ordering::Relaxed),
            self.of.load(Ordering::Relaxed),
        )
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

/// Download the project of the page `link` on `origin`, and check it.
pub(crate) async fn load(
    link: Link,
    origin: String,
    load: Arc<Load>,
) -> Result<SharedProject, Refused> {
    let description = format!("{}/page.json", link.url(&origin));
    let answer = get(&description, &origin, MAX_DESCRIPTION_BYTES as u64, &load).await?;
    // The answer to a link without a version comes from the newest one.
    let base = (answer.url.strip_suffix("/page.json")).ok_or(Refused::NotFound)?;
    let found = Link::parse(base, &origin)
        .filter(|found| found.slug == link.slug && found.version.is_some())
        .ok_or(Refused::NotFound)?;
    let page = read_description(&answer.body)?;
    let _ = load.title.set(page.title.clone());
    let index = page.project.ok_or(Refused::NoProject)?;
    let file = (page.store.get(index as usize)).ok_or(Refused::NoProject)?;
    if u64::from(file.size) > LONGEST_PROJECT {
        return Err(Refused::TooLarge);
    }
    load.read.store(0, Ordering::Relaxed);
    load.of.store(file.length.into(), Ordering::Relaxed);
    let url = found.url(&origin);
    let file = get(
        &format!("{url}/f/{index}"),
        &origin,
        file.size.into(),
        &load,
    )
    .await?;
    super::publishing::let_draw().await;
    let based_on = BasedOn {
        title: page.title,
        author: page.author,
        slug: found.slug,
    };
    let project = open(file.body, based_on)?;
    Ok(SharedProject { project, url })
}

fn read_description(bytes: &[u8]) -> Result<Page, Refused> {
    #[derive(serde::Deserialize)]
    struct Version {
        format: u32,
    }
    let unreadable = |error: String| Refused::Unreadable(error);
    let version: Version =
        serde_json::from_slice(bytes).map_err(|error| unreadable(error.to_string()))?;
    if version.format > FORMAT {
        return Err(Refused::Newer);
    }
    let page = serde_json::from_slice(bytes).map_err(|error| unreadable(error.to_string()))?;
    check(&page).map_err(|error| unreadable(error.to_string()))?;
    Ok(page)
}

/// Read the project file of a page as an opened file is read. What it names
/// on a computer is taken out, so that opening it reads and writes nothing
/// there.
pub fn open(bytes: Vec<u8>, based_on: BasedOn) -> Result<ProjectSnapshot, Refused> {
    let text = String::from_utf8(bytes)
        .map_err(|_| Refused::Unreadable("it is not a project file".to_owned()))?;
    let mut project = rspice_app_services::io::project_io::load_project_text(&text, None)
        .map_err(|error| Refused::Unreadable(error.to_string()))?;
    drop(text);
    (project.file.leave_this_computer()).map_err(|error| Refused::Unreadable(error.to_string()))?;
    project.file.workspace.publication.based_on = Some(based_on);
    Ok(project)
}

struct Answered {
    /// The address that answered.
    url: String,
    body: Vec<u8>,
}

fn refusal(status: u16) -> Option<Refused> {
    match status {
        200 => None,
        404 => Some(Refused::NotFound),
        410 => Some(Refused::Gone),
        _ => Some(Refused::NoConnection),
    }
}

/// Fetch a file of a page, of at most `limit` bytes when it is unpacked. The
/// server leads from a page to its newest version, and nowhere else.
#[cfg(not(target_arch = "wasm32"))]
async fn get(url: &str, origin: &str, limit: u64, load: &Load) -> Result<Answered, Refused> {
    use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, LOCATION};
    use std::time::Duration;

    let lost = |error: reqwest::Error| {
        log::warn!("a published page could not be loaded: {error}");
        Refused::NoConnection
    };
    let mut client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(30))
        .user_agent(concat!("rspice/", env!("CARGO_PKG_VERSION")));
    if origin.starts_with("http://") {
        // The system's proxy cannot reach a server on this computer.
        client = client.no_proxy();
    }
    let client = client.build().map_err(lost)?;
    let ask = |url: &str| client.get(url).header(ACCEPT_ENCODING, "gzip").send();
    let mut url = url.to_owned();
    let mut response = ask(&url).await.map_err(lost)?;
    if response.status().is_redirection() {
        let to = response.headers().get(LOCATION);
        let to = to.and_then(|to| to.to_str().ok()).unwrap_or_default();
        if !to.starts_with('/') || to.starts_with("//") {
            return Err(Refused::NotFound);
        }
        url = format!("{origin}{to}");
        response = ask(&url).await.map_err(lost)?;
    }
    if let Some(refused) = refusal(response.status().as_u16()) {
        return Err(refused);
    }
    let packed = (response.headers().get(CONTENT_ENCODING)).is_some_and(|how| how == "gzip");
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(lost)? {
        if load.is_stopped() {
            return Err(Refused::NoConnection);
        }
        body.extend_from_slice(&chunk);
        if body.len() as u64 > limit {
            return Err(Refused::TooLarge);
        }
        load.read.store(body.len() as u64, Ordering::Relaxed);
    }
    if packed {
        let limit = usize::try_from(limit).map_err(|_| Refused::TooLarge)?;
        body = rspice_publication::pack::unpack(&body, limit)
            .map_err(|error| Refused::Unreadable(error.to_string()))?;
    }
    Ok(Answered { url, body })
}

/// [`get`] through the browser, which unpacks what it is sent.
#[cfg(target_arch = "wasm32")]
async fn get(url: &str, _origin: &str, limit: u64, load: &Load) -> Result<Answered, Refused> {
    use futures_util::StreamExt as _;
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen_futures::JsFuture;

    let lost = |_: wasm_bindgen::JsValue| Refused::NoConnection;
    let controller = web_sys::AbortController::new().map_err(lost)?;
    let init = web_sys::RequestInit::new();
    init.set_mode(web_sys::RequestMode::Cors);
    init.set_credentials(web_sys::RequestCredentials::Omit);
    init.set_referrer_policy(web_sys::ReferrerPolicy::NoReferrer);
    init.set_signal(Some(&controller.signal()));
    let window = web_sys::window().ok_or(Refused::NoConnection)?;
    let response = JsFuture::from(window.fetch_with_str_and_init(url, &init))
        .await
        .map_err(lost)?
        .unchecked_into::<web_sys::Response>();
    if let Some(refused) = refusal(response.status()) {
        return Err(refused);
    }
    let url = response.url();
    let mut body = Vec::new();
    if let Some(stream) = response.body() {
        let mut stream = wasm_streams::ReadableStream::from_raw(stream).into_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(lost)?.unchecked_into::<js_sys::Uint8Array>();
            let start = body.len();
            let length = start + chunk.length() as usize;
            if load.is_stopped() {
                controller.abort();
                return Err(Refused::NoConnection);
            }
            if length as u64 > limit {
                controller.abort();
                return Err(Refused::TooLarge);
            }
            body.resize(length, 0);
            chunk.copy_to(&mut body[start..]);
            // The size on the page is the packed one.
            let of = load.of.load(Ordering::Relaxed);
            let read = (length as u64).saturating_mul(of) / limit.max(1);
            load.read.store(read, Ordering::Relaxed);
        }
    }
    Ok(Answered { url, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://share.rspice.app";

    #[test]
    fn a_link_names_a_page_and_perhaps_a_version() {
        let page = |version| {
            Some(Link {
                slug: "23456789abcd".to_owned(),
                version,
            })
        };
        for (text, version) in [
            ("https://share.rspice.app/23456789abcd", None),
            (" HTTPS://Share.RSpice.app/23456789abcd/\n", None),
            ("share.rspice.app/23456789abcd/v12?embed#x", Some(12)),
            ("rspice://share/23456789abcd/v3", Some(3)),
            ("rspice://share/23456789abcd/v3/", Some(3)),
        ] {
            assert_eq!(Link::parse(text, ORIGIN), page(version), "{text}");
        }
        for text in [
            "",
            "23456789abcd",
            "https://share.rspice.app/",
            "https://share.rspice.app.other.test/23456789abcd",
            "https://share.rspice.app@other.test/23456789abcd",
            "http://share.rspice.app/23456789abcd",
            "https://share.rspice.app/23456789abcd/v0",
            "https://share.rspice.app/23456789abcd/v+3",
            "https://share.rspice.app/23456789abcd/v3/f/0",
            "https://share.rspice.app/../23456789abcd",
            "rspice://open/23456789abcd",
            "rspice://share/23456789abcD",
            "rspice://share/C:/secret",
        ] {
            assert_eq!(Link::parse(text, ORIGIN), None, "{text}");
        }
    }
}

//! A page before it is published, drawn by the page's own program and shown
//! only to its author. Nothing of it goes to a server: a browser on this
//! computer asks RSpice for it, and the browser version of RSpice answers
//! from its memory.

#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(not(target_arch = "wasm32"))]
mod local;

#[cfg(target_arch = "wasm32")]
pub use browser::Preview;
#[cfg(not(target_arch = "wasm32"))]
pub use local::Preview;

use std::borrow::Cow;
use std::sync::Arc;

use rspice_publication::format::FileKind;
use rspice_publication::pack::Packed;
use rspice_publication::page::{self, Front, Version};

/// A page to show, and what will be known of it once it is published.
pub struct Draft {
    pub packed: Arc<Packed>,
    pub slug: String,
    pub version: Version,
    pub listed: bool,
    /// Where published pages are.
    pub origin: String,
}

/// A page that is shown.
struct Shown {
    draft: Draft,
    /// The beginning of every address that is answered. It holds a random
    /// key, so no other page and no other person can ask for the preview.
    root: String,
}

/// What an address holds.
struct File<'a> {
    content_type: &'static str,
    bytes: Cow<'a, [u8]>,
    /// The bytes are packed with gzip.
    gzip: bool,
    /// Set for a file that a browser saves instead of showing.
    file_name: Option<String>,
}

impl<'a> File<'a> {
    fn plain(content_type: &'static str, bytes: impl Into<Cow<'a, [u8]>>) -> Self {
        Self {
            content_type,
            bytes: bytes.into(),
            gzip: false,
            file_name: None,
        }
    }
}

impl Shown {
    fn new(draft: Draft, before: &str) -> Self {
        Self {
            draft,
            root: format!("{before}/{}", uuid::Uuid::new_v4().simple()),
        }
    }

    /// The page's own address, from the root of its host.
    fn address(&self) -> String {
        format!("{}/{}", self.root, self.draft.slug)
    }

    /// What `path` holds, as the server of published pages answers it.
    fn file(&self, path: &str) -> Option<File<'_>> {
        let path = path.strip_prefix(&self.root)?.strip_prefix('/')?;
        let packed = &self.draft.packed;
        if path == self.draft.slug {
            return Some(File::plain(
                "text/html; charset=utf-8",
                self.html().into_bytes(),
            ));
        }
        if let Some(asset) = path.strip_prefix("_page/") {
            let (_, name) = asset.split_once('/')?;
            let asset = page::assets().find(|asset| asset.name == name)?;
            return Some(File::plain(asset.content_type, asset.bytes));
        }
        let version = format!("{}/v{}/", self.draft.slug, self.draft.version.number);
        let path = path.strip_prefix(&version)?;
        if path == "page.json" {
            return Some(File {
                gzip: true,
                ..File::plain("application/json", packed.description.as_slice())
            });
        }
        let (stored, bytes) = packed.stored(path.strip_prefix("f/")?.parse().ok()?)?;
        Some(File {
            content_type: match stored.kind {
                FileKind::Json => "application/json",
                FileKind::Text => "text/plain; charset=utf-8",
                FileKind::Png => "image/png",
                FileKind::Numbers | FileKind::Project => "application/octet-stream",
            },
            bytes: bytes.into(),
            gzip: stored.gzip,
            file_name: (stored.kind == FileKind::Project)
                .then(|| format!("{}.rspiceproj", packed.page.title.trim())),
        })
    }

    fn html(&self) -> String {
        let draft = &self.draft;
        let front = Front {
            page: &draft.packed.page,
            slug: &draft.slug,
            version: draft.version.number,
            versions: std::slice::from_ref(&draft.version),
            listed: draft.listed,
            embed: false,
            origin: &draft.origin,
        };
        page::preview(&front, &self.root)
    }
}

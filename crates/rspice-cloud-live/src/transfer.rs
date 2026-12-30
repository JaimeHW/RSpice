//! Fetching documents and large changes in pieces.

use std::{fmt, sync::Arc};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use sha2::{Digest as _, Sha256};

use crate::message::{Item, Want};

/// Content of at most this size travels with the news of it.
pub const INLINE_BYTES: usize = 32 * 1024;
pub const PIECE_BYTES: usize = 256 * 1024;
/// Requests an app leaves open at a time. Each is for `PIECE_BYTES` at most,
/// so no more than 1 MiB is ever on its way to anybody.
pub const PIECES_ON_THE_WAY: usize = 4;

/// The bytes of a document or a change.
pub type Content = Arc<[u8]>;

/// SHA-256 of content.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct Digest([u8; 32]);

impl Digest {
    #[must_use]
    pub fn of(content: &[u8]) -> Self {
        Self(Sha256::digest(content).into())
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let mut bytes = [0; 32];
        let pairs = text.as_bytes().chunks_exact(2);
        if text.len() != 64 || !text.is_ascii() {
            return Err(D::Error::custom("a digest has 64 characters"));
        }
        for (byte, pair) in bytes.iter_mut().zip(pairs) {
            *byte = std::str::from_utf8(pair)
                .ok()
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| D::Error::custom("a digest is hexadecimal"))?;
        }
        Ok(Self(bytes))
    }
}

/// The piece at `offset` of `content`, or `None` beyond its end.
pub(crate) fn piece(content: &[u8], offset: u64) -> Option<&[u8]> {
    let rest = content.get(usize::try_from(offset).ok()?..)?;
    Some(&rest[..rest.len().min(PIECE_BYTES)])
}

struct Wanted {
    item: Item,
    digest: Digest,
    size: u64,
    /// Lower comes first.
    rank: u8,
    /// Pieces are asked for in order and arrive in order.
    received: Vec<u8>,
    hash: Sha256,
    asked: u64,
}

/// What one app fetches from another.
#[derive(Default)]
pub(crate) struct Fetcher {
    wanted: Vec<Wanted>,
    /// The pieces of each request that is still open.
    open: Vec<Vec<Want>>,
}

/// What a piece led to.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Arrived {
    /// Nothing yet.
    Part,
    Complete(Content),
    /// All bytes arrived, and they are not what was asked for.
    Damaged,
}

impl Fetcher {
    /// Fetch `item` in the state `digest`. What was received of that same state
    /// is kept, and what was received of another is dropped.
    pub fn want(&mut self, item: Item, digest: Digest, size: u64, rank: u8) {
        if let Some(wanted) = self.find(&item) {
            if wanted.digest == digest {
                wanted.rank = rank;
                return;
            }
            self.forget(&item);
        }
        self.wanted.push(Wanted {
            item,
            digest,
            size,
            rank,
            received: Vec::new(),
            hash: Sha256::new(),
            asked: 0,
        });
    }

    fn find(&mut self, item: &Item) -> Option<&mut Wanted> {
        self.wanted.iter_mut().find(|wanted| wanted.item == *item)
    }

    pub fn forget(&mut self, item: &Item) {
        self.wanted.retain(|wanted| wanted.item != *item);
    }

    /// Forget a document and all changes to it.
    pub fn forget_document(&mut self, document: &str) {
        self.wanted
            .retain(|wanted| wanted.item.document != document);
    }

    /// Bytes received and bytes in all, of a whole document.
    pub fn progress(&self, document: &str) -> Option<(u64, u64)> {
        self.wanted
            .iter()
            .find(|wanted| wanted.item.document == document && wanted.item.change.is_none())
            .map(|wanted| (wanted.received.len() as u64, wanted.size))
    }

    /// Nothing that was asked for will come any more: the connection is a new
    /// one. What was received stays.
    pub fn start_over(&mut self) {
        self.open.clear();
        for wanted in &mut self.wanted {
            wanted.asked = wanted.received.len() as u64;
        }
    }

    /// The requests to send now. Small items share one.
    pub fn requests(&mut self) -> Vec<Vec<Want>> {
        let mut requests = Vec::new();
        self.wanted.sort_by_key(|wanted| wanted.rank);
        while self.open.len() < PIECES_ON_THE_WAY {
            let mut request = Vec::new();
            let mut room = PIECE_BYTES as u64;
            for wanted in &mut self.wanted {
                loop {
                    let left = wanted.size - wanted.asked;
                    let length = left.min(PIECE_BYTES as u64);
                    // Empty content takes one empty piece.
                    let done = left == 0 && (wanted.size > 0 || wanted.asked_empty(&self.open));
                    if done || length > room || contains(&request, wanted) {
                        break;
                    }
                    request.push(Want {
                        item: wanted.item.clone(),
                        digest: wanted.digest,
                        offset: wanted.asked,
                    });
                    wanted.asked += length;
                    room -= length;
                }
            }
            if request.is_empty() {
                break;
            }
            self.open.push(request.clone());
            requests.push(request);
        }
        requests
    }

    fn close(&mut self, want: &Want) {
        for request in &mut self.open {
            request.retain(|open| open != want);
        }
        self.open.retain(|request| !request.is_empty());
    }

    /// Take a piece in. `None` if nobody waits for it.
    pub fn receive(&mut self, want: &Want, bytes: &[u8]) -> Option<Arrived> {
        self.close(want);
        let wanted = self.find(&want.item)?;
        if wanted.digest != want.digest || wanted.received.len() as u64 != want.offset {
            return None;
        }
        let expected = (wanted.size - want.offset).min(PIECE_BYTES as u64);
        if bytes.len() as u64 != expected {
            self.forget(&want.item);
            return Some(Arrived::Damaged);
        }
        wanted.received.extend_from_slice(bytes);
        wanted.hash.update(bytes);
        if (wanted.received.len() as u64) < wanted.size {
            return Some(Arrived::Part);
        }
        let digest = Digest(wanted.hash.clone().finalize().into());
        let content: Content = std::mem::take(&mut wanted.received).into();
        let whole = digest == wanted.digest;
        self.forget(&want.item);
        Some(if whole {
            Arrived::Complete(content)
        } else {
            Arrived::Damaged
        })
    }

    /// The other app no longer has that.
    pub fn not_there(&mut self, want: &Want) {
        self.close(want);
        self.wanted
            .retain(|wanted| wanted.item != want.item || wanted.digest != want.digest);
    }
}

fn contains(request: &[Want], wanted: &Wanted) -> bool {
    wanted.size == 0 && request.iter().any(|want| want.item == wanted.item)
}

impl Wanted {
    fn asked_empty(&self, open: &[Vec<Want>]) -> bool {
        open.iter().any(|request| contains(request, self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(document: &str) -> Item {
        Item {
            document: document.to_owned(),
            change: None,
        }
    }

    fn answer(source: &[u8], want: &Want) -> Vec<u8> {
        piece(source, want.offset)
            .expect("a piece in range")
            .to_vec()
    }

    #[test]
    fn a_large_document_comes_in_four_open_pieces_and_goes_on_after_a_reconnect() {
        let source: Vec<u8> = (0..PIECE_BYTES * 6 + 10).map(|n| (n % 251) as u8).collect();
        let digest = Digest::of(&source);
        let mut fetcher = Fetcher::default();
        fetcher.want(whole("result"), digest, source.len() as u64, 0);
        let first = fetcher.requests();
        assert_eq!(first.len(), PIECES_ON_THE_WAY);
        assert!(fetcher.requests().is_empty(), "four at a time");
        for request in &first[..2] {
            let bytes = answer(&source, &request[0]);
            assert_eq!(fetcher.receive(&request[0], &bytes), Some(Arrived::Part));
        }
        assert_eq!(fetcher.requests().len(), 2);

        // The connection breaks. The two pieces that arrived are not asked for
        // again.
        fetcher.start_over();
        let mut requests = fetcher.requests();
        assert_eq!(requests[0][0].offset, 2 * PIECE_BYTES as u64);
        let mut complete = None;
        while let Some(request) = requests.pop_front_request() {
            let bytes = answer(&source, &request[0]);
            if let Some(Arrived::Complete(content)) = fetcher.receive(&request[0], &bytes) {
                complete = Some(content);
            }
            requests.extend(fetcher.requests());
        }
        assert_eq!(complete.as_deref(), Some(source.as_slice()));
    }

    trait PopFront {
        fn pop_front_request(&mut self) -> Option<Vec<Want>>;
    }
    impl PopFront for Vec<Vec<Want>> {
        fn pop_front_request(&mut self) -> Option<Vec<Want>> {
            (!self.is_empty()).then(|| self.remove(0))
        }
    }

    #[test]
    fn small_documents_share_a_request_and_empty_ones_arrive_too() {
        let mut fetcher = Fetcher::default();
        for n in 0..400_u32 {
            let content = vec![b'x'; 10_000 + n as usize];
            fetcher.want(
                whole(&format!("sheet/{n}")),
                Digest::of(&content),
                content.len() as u64,
                1,
            );
        }
        fetcher.want(whole("empty"), Digest::of(b""), 0, 0);
        let requests = fetcher.requests();
        assert_eq!(requests.len(), PIECES_ON_THE_WAY);
        assert!(requests[0].len() > 20, "{} in one", requests[0].len());
        assert_eq!(
            requests[0][0].item.document, "empty",
            "the lowest rank first"
        );
        assert_eq!(
            fetcher.receive(&requests[0][0], b""),
            Some(Arrived::Complete(Vec::new().into()))
        );
    }

    #[test]
    fn a_newer_state_drops_the_older_and_wrong_bytes_are_noticed() {
        let mut fetcher = Fetcher::default();
        fetcher.want(whole("sheet"), Digest::of(b"old"), 3, 0);
        let old = fetcher.requests().remove(0).remove(0);
        fetcher.want(whole("sheet"), Digest::of(b"new!"), 4, 0);
        assert_eq!(fetcher.receive(&old, b"old"), None, "nobody waits for it");
        let new = fetcher.requests().remove(0).remove(0);
        assert_eq!(fetcher.receive(&new, b"new?"), Some(Arrived::Damaged));
        assert!(fetcher.requests().is_empty());
    }
}

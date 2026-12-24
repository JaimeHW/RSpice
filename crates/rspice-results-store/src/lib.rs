//! The results store: one segment per run, appended while the run solves and read on demand.
//!
//! A segment is a 64-byte superblock followed by self-delimiting, checksummed frames: the schema,
//! the run's metadata, chunks of rows stored column by column with per-bucket min/max summaries,
//! event changes, coarser summary levels, a backward chain of index frames and a closing `END`.
//! Memory while writing is one chunk's buffers and one index's entries whatever the run's length;
//! a reader opens any prefix a crash left behind by scanning forward from the last durable index.
//!
//! The crate depends on `std`, `lz4_flex`, `crc32fast` and `sha2`, on the engine base crate for
//! the result sink trait [`StoreSink`] implements, and on the host's free-space query for the
//! disk watch [`WatchedSink`]. It does all I/O through [`SegmentIo`], so
//! the same code writes a file, a buffer in memory, or a browser's origin-private file system.

mod codec;
mod digest;
mod error;
mod events;
mod format;
mod io;
#[cfg(any(unix, windows))]
mod lock;
mod manifest;
#[cfg(any(target_arch = "wasm32", test))]
mod opfs;
#[cfg(any(unix, windows))]
mod place;
mod reader;
mod run_writer;
mod schema;
mod sink;
mod summary;
mod tile;
#[cfg(any(unix, windows))]
mod verify;
mod watch;
mod writer;

#[cfg(test)]
mod tests;

pub use digest::{ColumnDigest, Digest, kept_segment_name};
pub use error::StoreError;
pub use events::{EventChange, EventValue, Logic};
#[cfg(any(unix, windows))]
pub use io::FileIo;
pub use io::{MemoryIo, SegmentIo};
#[cfg(any(unix, windows))]
pub use lock::StoreLock;
pub use manifest::{Manifest, Member};
#[cfg(any(unix, windows))]
pub use manifest::{StagedManifest, StoreDir};
#[cfg(target_arch = "wasm32")]
pub use opfs::{OpfsIo, OpfsStoreDir, SyncAccessHandle};
#[cfg(any(unix, windows))]
pub use place::{PlaceError, PlaceWays, Placed, place_segment, remove_unkept_segments};
pub use reader::{EventSpan, HeldChunk, SegmentReader, SegmentState};
pub use run_writer::{RunIo, RunWriter};
pub use schema::{Axis, RunMeta, Schema, Signal, SignalKind};
pub use sink::{StoreSink, sink_stop};
pub use tile::{BlockCache, BlockKey, NoBlockCache, Tile, pixel_of};
#[cfg(any(unix, windows))]
pub use verify::{check_segment, segment_verified, verify_segment};
#[cfg(any(unix, windows))]
pub use watch::volume_free_space;
pub use watch::{
    CLOSING_RESERVE, DiskGuard, FreeSpace, SpaceWarning, Stopped, StorageBudget, WatchedIo,
    WatchedSink, available_bytes,
};
pub use writer::{RunStatus, SegmentWriter, StopReason, StoreReceipt};

//! Packed checkpoint files use the same picker ownership and bounded mailbox.
use super::*;

#[derive(Debug, Clone)]
pub struct OpenedBinaryFile {
    pub name: String,
    pub bytes: Vec<u8>,
    /// The folder the file is in, where there is one to read beside it: a
    /// browser's pick is the file alone.
    pub folder: Option<std::path::PathBuf>,
}

pub fn open_binary_file(
    ctx: &Context,
    id: Id,
    kind: FileKind,
    max_bytes: usize,
) -> Result<(), String> {
    let mailbox = claim::<OpenedBinaryFile>(ctx, id, kind)?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        let outcome = match chosen_source(kind) {
            Some(path) => read_bounded_bytes(&path, kind, max_bytes).map(|bytes| {
                Some(OpenedBinaryFile {
                    name: chosen_name(&path, kind),
                    bytes,
                    folder: path.parent().map(Path::to_path_buf),
                })
            }),
            None => Ok(None),
        };
        deliver(ctx, &mailbox, outcome);
    }
    #[cfg(target_arch = "wasm32")]
    {
        let repaint = ctx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let outcome = match crate::io::native_window::AsyncFileDialog::new()
                .add_filter(kind.label, kind.extensions)
                .pick_file()
                .await
            {
                Some(file) => read_browser_file(&file, kind, max_bytes).await.map(Some),
                None => Ok(None),
            };
            deliver(&repaint, &mailbox, outcome);
        });
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
async fn read_browser_file(
    file: &crate::io::native_window::FileHandle,
    kind: FileKind,
    max_bytes: usize,
) -> Result<OpenedBinaryFile, String> {
    let size = file.inner().size();
    if !size.is_finite() || size < 0.0 || size > max_bytes as f64 {
        return Err(format!(
            "{} exceeds the {max_bytes} byte limit.",
            kind.subject
        ));
    }
    // File is immutable. Inspect its size before allocating, and handle a read
    // rejection instead of leaving a picker mailbox pending indefinitely.
    let buffer = wasm_bindgen_futures::JsFuture::from(file.inner().array_buffer())
        .await
        .map_err(|_| format!("{} could not be read by the browser.", kind.subject))?;
    let bytes = js_sys::Uint8Array::new(&buffer);
    if bytes.length() as usize > max_bytes {
        return Err(format!(
            "{} exceeds the {max_bytes} byte limit.",
            kind.subject
        ));
    }
    Ok(OpenedBinaryFile {
        name: file.file_name(),
        bytes: bytes.to_vec(),
        folder: None,
    })
}

pub fn take_opened_binary(ctx: &Context, id: Id) -> Option<Outcome<OpenedBinaryFile>> {
    take(ctx, id)
}

/// A file the reader picked to read as bytes, before it is read.
///
/// On the desktop it is the picked path, read by [`PickedBinary::read`]
/// wherever the caller can wait for the disk, so a large file, or one on a
/// slow share, is never read on a frame. The browser hands the page a file's
/// bytes only by reading them, so there the pick holds the bytes already read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedBinary {
    name: String,
    held: Held,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Held {
    #[cfg(not(target_arch = "wasm32"))]
    Path {
        path: std::path::PathBuf,
        kind: FileKind,
        max_bytes: usize,
    },
    #[cfg(target_arch = "wasm32")]
    Bytes(Vec<u8>),
}

impl PickedBinary {
    /// The picked file's own name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The picked file's bytes, bounded at the ceiling the pick was made
    /// with: on the desktop read from its path now, so never on a frame.
    pub fn read(self) -> Result<OpenedBinaryFile, String> {
        match self.held {
            #[cfg(not(target_arch = "wasm32"))]
            Held::Path {
                path,
                kind,
                max_bytes,
            } => read_bounded_bytes(&path, kind, max_bytes).map(|bytes| OpenedBinaryFile {
                name: self.name,
                bytes,
                folder: path.parent().map(Path::to_path_buf),
            }),
            #[cfg(target_arch = "wasm32")]
            Held::Bytes(bytes) => Ok(OpenedBinaryFile {
                name: self.name,
                bytes,
                folder: None,
            }),
        }
    }
}

/// Ask the reader for a file to read as bytes, and leave the reading to the
/// caller: collect the pick with [`take_picked_binary`] under the same `id`
/// and read it with [`PickedBinary::read`] where the wait does not hold a
/// frame. The browser's pick is read before it is delivered, as
/// [`open_binary_file`] reads it.
pub fn pick_binary_file(
    ctx: &Context,
    id: Id,
    kind: FileKind,
    max_bytes: usize,
) -> Result<(), String> {
    let mailbox = claim::<PickedBinary>(ctx, id, kind)?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        let picked = chosen_source(kind).map(|path| PickedBinary {
            name: chosen_name(&path, kind),
            held: Held::Path {
                path,
                kind,
                max_bytes,
            },
        });
        deliver(ctx, &mailbox, Ok(picked));
    }
    #[cfg(target_arch = "wasm32")]
    {
        let repaint = ctx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let outcome = match crate::io::native_window::AsyncFileDialog::new()
                .add_filter(kind.label, kind.extensions)
                .pick_file()
                .await
            {
                Some(file) => read_browser_file(&file, kind, max_bytes).await.map(|file| {
                    Some(PickedBinary {
                        name: file.name,
                        held: Held::Bytes(file.bytes),
                    })
                }),
                None => Ok(None),
            };
            deliver(&repaint, &mailbox, outcome);
        });
    }
    Ok(())
}

/// Take the pick a [`pick_binary_file`] started under `id`, if one has
/// arrived.
pub fn take_picked_binary(ctx: &Context, id: Id) -> Option<Outcome<PickedBinary>> {
    take(ctx, id)
}

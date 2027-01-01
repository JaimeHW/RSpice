//! Project files read with their exact identity: a buffer already in
//! memory, or a stream parsed as it is read.

use crate::file::{finish_decoding, keep_segments_beside};
use crate::{DecodedProject, ProjectFile, ProjectIoError, decode_project_text};
use rspice_vocabulary::product::ContentDigest;
use serde::Deserialize as _;
use sha2::{Digest as _, Sha256};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

/// Bytes already in memory and their identity. Neither can be replaced
/// after capture, so parsing and canonical admission describe the same
/// snapshot.
#[derive(Debug)]
pub struct ProjectBytes {
    bytes: Vec<u8>,
    digest: ContentDigest,
}

impl ProjectBytes {
    /// Take an already resident buffer without copying it.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, ProjectIoError> {
        let digest = super::digest_bytes(&bytes);
        Ok(Self { bytes, digest })
    }

    pub fn into_parts(self) -> (Vec<u8>, ContentDigest) {
        (self.bytes, self.digest)
    }

    pub(super) fn into_text(self) -> Result<String, std::string::FromUtf8Error> {
        String::from_utf8(self.bytes)
    }

    pub const fn digest(&self) -> ContentDigest {
        self.digest
    }

    pub fn decode(self, source_path: Option<&Path>) -> Result<DecodedProject, ProjectIoError> {
        let contents =
            std::str::from_utf8(&self.bytes).map_err(|error| ProjectIoError::ParseError {
                damage: crate::FileDamage::Unreadable,
                cause: format!("project is not valid UTF-8: {error}"),
            })?;
        decode_project_text(contents, source_path)
    }

    /// Reject changed bytes before UTF-8, JSON, migrations or source access.
    pub fn decode_if_digest(
        self,
        expected: ContentDigest,
        source_path: Option<&Path>,
    ) -> Result<Option<DecodedProject>, ProjectIoError> {
        if self.digest != expected {
            return Ok(None);
        }
        self.decode(source_path).map(Some)
    }
}

/// What the project file `bytes`, read from `file`, holds apart from its
/// results: they are not read, so nothing is spent on them. For who has to
/// know what a project is made of without opening it. `variables` are the
/// path variables that Preferences defines.
pub fn read_without_results(
    bytes: &[u8],
    file: &Path,
    variables: &std::collections::BTreeMap<String, String>,
) -> Result<ProjectFile, ProjectIoError> {
    #[derive(serde::Deserialize)]
    struct WithoutResults {
        workspace: crate::ProjectWorkspace,
        libraries: crate::ProjectLibraries,
        #[serde(default)]
        execution_context: Option<crate::ProjectExecutionContext>,
    }
    let read: WithoutResults =
        serde_json::from_slice(bytes).map_err(|error| ProjectIoError::unreadable_json(&error))?;
    let mut project = ProjectFile::new(read.workspace, read.libraries);
    project.workspace.project.path = Some(file.to_path_buf());
    project.execution_context = read.execution_context;
    if let Some(context) = &mut project.execution_context {
        context.place_linked_files(file.parent());
        // A file whose variable names no folder here stays named by it.
        context.read_path_variables(variables);
    }
    Ok(project)
}

/// A project file read once, a buffer at a time: the digest of every byte
/// read, and the project parsed from those same bytes as they passed. The
/// file is never held whole, so its size costs memory only in the project
/// it holds; and the digest and the project cannot describe two versions of
/// the file.
#[derive(Debug)]
pub struct ProjectRead {
    digest: ContentDigest,
    parsed: Result<ProjectFile, ProjectIoError>,
    source_path: Option<PathBuf>,
}

impl ProjectRead {
    /// Read the project `reader` holds: the file at `source_path` when it
    /// has one. A file that does not parse is still read to its end, so its
    /// digest is known, and says what is wrong with it once it is decoded.
    pub fn read(reader: impl Read, source_path: Option<&Path>) -> Result<Self, ProjectIoError> {
        let folders = keep_segments_beside(source_path);
        let mut stream = BufReader::with_capacity(64 * 1024, HashingReader::new(reader));
        let mut parse = || {
            let mut deserializer = serde_json::Deserializer::from_reader(&mut stream);
            ProjectFile::deserialize(&mut deserializer)
                .and_then(|project| deserializer.end().map(|()| project))
        };
        let parsed = match folders {
            Some(folders) => rspice_results::store_reader::reading_segments_from(folders, parse),
            None => parse(),
        };
        let parsed = match parsed {
            Ok(project) => Ok(project),
            Err(error) if error.is_io() => return Err(ProjectIoError::Io(error.to_string())),
            // The file is read again, as text, only to say what kept it from
            // reading.
            Err(error) => {
                let contents = source_path.and_then(|path| std::fs::read_to_string(path).ok());
                Err(ProjectIoError::unread_project(contents.as_deref(), &error))
            }
        };
        // What the parser left unread is part of the file and its digest.
        io::copy(&mut stream, &mut io::sink())?;
        let digest = stream.into_inner().digest();
        Ok(Self {
            digest,
            parsed,
            source_path: source_path.map(Path::to_path_buf),
        })
    }

    pub const fn digest(&self) -> ContentDigest {
        self.digest
    }

    pub fn decode(self) -> Result<DecodedProject, ProjectIoError> {
        finish_decoding(self.parsed?, self.source_path.as_deref())
    }

    /// Reject changed bytes before migrations or source access, and before
    /// a parse failure of the changed file is reported as damage.
    pub fn decode_if_digest(
        self,
        expected: ContentDigest,
    ) -> Result<Option<DecodedProject>, ProjectIoError> {
        if self.digest != expected {
            return Ok(None);
        }
        self.decode().map(Some)
    }
}

/// A reader that hashes what passes through it, under the buffer, so it
/// hashes whole buffers rather than the parser's single bytes.
pub struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
}

impl<R> HashingReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
        }
    }

    /// The digest of what was read.
    pub fn digest(self) -> ContentDigest {
        ContentDigest::from_bytes(self.hasher.finalize().into())
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.hasher.update(&buffer[..read]);
        Ok(read)
    }
}

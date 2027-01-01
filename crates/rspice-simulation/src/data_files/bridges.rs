//! The files a deck's automatic bridges are written in: those its bridge
//! templates include, and those its part families keep their bridges in.
//!
//! Each is kept whole, the files it includes in turn written into it. A part
//! family need not have a file, so a run keeps that there was none, as empty
//! text: the solve then neither looks for one, nor finds one that came later,
//! nor reads the one another run in the process holds.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rspice_core::abort_signal::AbortSignal;
use rspice_core::engine::{BridgeFile, BridgeFileSource};
use rspice_core::netlist::IncludeProcessor;
use rspice_core::{ResourceKind, ResourceLimits};

use super::{SealedDataFile, file_digest};
use crate::preparation::{PreparationError, PreparationStage};

/// Read the bridge files `deck` may use from `root` into `files`. With no
/// root, a file a template includes is refused unless it is named by its full
/// path, and a part family has none, which [`advice`] says.
pub(super) fn capture(
    deck: &str,
    root: Option<&Path>,
    limits: ResourceLimits,
    files: &mut BTreeMap<String, SealedDataFile>,
    total: &mut usize,
    abort: &dyn AbortSignal,
) -> Result<(), PreparationError> {
    for named in discover(deck, limits, abort)? {
        PreparationError::check_abort(abort)?;
        if files.contains_key(&named.path) {
            continue;
        }
        let (contents, read_from) = read(&named, root, limits, abort)?;
        *total = total.saturating_add(contents.len());
        PreparationError::check_limit(
            ResourceKind::DependencySourceBytes,
            *total,
            limits.max_dependency_source_bytes,
        )?;
        files.insert(
            named.path.clone(),
            SealedDataFile {
                digest: file_digest(&contents),
                read_from,
                path: named.path,
                contents,
            },
        );
    }
    Ok(())
}

/// The path of each bridge file `deck` may use, as it names it.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn files_named(
    deck: &str,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<String>, PreparationError> {
    let named = discover(deck, limits, abort)?;
    Ok(named.into_iter().map(|named| named.path).collect())
}

/// The text of one bridge file and where it was read, or no text for a part
/// family that has no such file.
fn read(
    named: &BridgeFile,
    root: Option<&Path>,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<(String, Option<PathBuf>), PreparationError> {
    let path = Path::new(&named.path);
    let root = root.or_else(|| path.parent().filter(|_| path.is_absolute()));
    let host = root.map(|root| root.join(path));
    let (root, host) = match (&named.source, root.zip(host)) {
        (BridgeFileSource::Family(_), None) => return Ok((String::new(), None)),
        (BridgeFileSource::Family(_), Some((_, host))) if !host.exists() => {
            return Ok((String::new(), None));
        }
        (BridgeFileSource::Template(template), None) => {
            return Err(PreparationError::new(
                PreparationStage::SourceChecks,
                format!(
                    "The bridge template '{template}' includes \"{}\", and this deck has no \
                     folder of its own to read it from",
                    named.path
                ),
            ));
        }
        (_, Some(found)) => found,
    };
    let mut included = IncludeProcessor::new(&root.join("deck.cir"))
        .with_resource_limits(limits)
        .process_include_with_abort(&named.path, abort)
        .map_err(|error| {
            PreparationError::from_parse(
                PreparationStage::SourceChecks,
                &format!("The bridge file {} could not be read", host.display()),
                error,
            )
        })?;
    // A file with nothing in it is still a file.
    included.push('\n');
    Ok((included, Some(host)))
}

/// Refuse a deck a task solves whose bridges may be written in a file this
/// run did not keep, nor keep that there is none.
pub(super) fn cover(
    files: &[SealedDataFile],
    deck: &str,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<(), PreparationError> {
    for named in discover(deck, limits, abort)? {
        if files.iter().any(|file| file.path == named.path) {
            continue;
        }
        return Err(PreparationError::new(
            PreparationStage::SourceChecks,
            match &named.source {
                BridgeFileSource::Template(template) => format!(
                    "The bridge template '{template}' includes a file that is not kept with the \
                     run: \"{}\"",
                    named.path
                ),
                BridgeFileSource::Family(family) => format!(
                    "Part family '{family}' can have a bridge in a file this run did not look \
                     for: \"{}\"",
                    named.path
                ),
            },
        ));
    }
    Ok(())
}

/// One line for each part family of `deck` that can keep its bridges in files,
/// when the deck has no folder to look for them in.
pub(crate) fn advice(
    deck: &str,
    root: Option<&Path>,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<String>, PreparationError> {
    if root.is_some() {
        return Ok(Vec::new());
    }
    let mut families = BTreeMap::new();
    for named in discover(deck, limits, abort)? {
        if let BridgeFileSource::Family(family) = named.source {
            families.entry(family).or_insert(named.path);
        }
    }
    Ok(families
        .into_iter()
        .map(|(family, file)| {
            format!(
                "Part family '{family}' can have bridges of its own in files such as '{file}', but \
                 this deck has no folder to look for them in. Its bridges come from the deck's \
                 own settings or are the default ones."
            )
        })
        .collect())
}

fn discover(
    deck: &str,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<BridgeFile>, PreparationError> {
    // A part family is a `family` parameter, and a template a variable named
    // `auto_bridge_...`, so a deck that spells neither needs no parse.
    if !spells(deck, b"family") && !spells(deck, b"auto_bridge") {
        return Ok(Vec::new());
    }
    let context = "The netlist could not be read to find the files its bridges are written in";
    let netlist = rspice_core::Netlist::parse_with_options_and_abort(
        deck,
        rspice_core::netlist::NetlistParseOptions {
            resource_limits: limits,
            ..Default::default()
        },
        abort,
    )
    .map_err(|error| {
        PreparationError::from_parse(PreparationStage::SourceChecks, context, error)
    })?;
    rspice_core::Engine::new(rspice_core::SimulationConfig {
        resource_limits: limits,
        ..Default::default()
    })
    .bridge_files_with_abort(&netlist, abort)
    .map_err(|error| {
        PreparationError::from_simulation(PreparationStage::SourceChecks, context, error.into())
    })
}

/// Whether `deck` spells `word`, which is in lower case, in any case.
fn spells(deck: &str, word: &[u8]) -> bool {
    deck.as_bytes()
        .windows(word.len())
        .any(|text| text.eq_ignore_ascii_case(word))
}

//! Where a deck's `.WAVE` files go in the application: into the deck's folder, or the folder of
//! the project's root sheet, once the run has finished. A run with no such folder, or one in
//! the browser, which has no folder to write a file to, refuses the card before it solves.

use std::path::Path;

use rspice_core::io::deck_file::DeckFile;
use rspice_core::netlist::WaveFile;

use crate::preparation::{PreparationError, PreparationStage};

/// Why a run with no folder of its own cannot write `file`.
pub(crate) fn no_folder(file: &DeckFile) -> String {
    format!(
        ".WAVE writes {file}, and this run has no folder of its own to write it to; save the \
         deck or the project first"
    )
}

/// Why a run cannot write `card`'s file: in the browser, which has no folder to write a file to,
/// or on the desktop with no `folder`, the deck's or the project's root sheet's.
fn refusal(card: &WaveFile, in_browser: bool, folder: Option<&Path>) -> Option<String> {
    if in_browser {
        Some(format!(
            "{}: .WAVE writes {}, and a run in the browser has no folder to write it to; run \
             the deck in the desktop application or the CLI",
            card.origin, card.file
        ))
    } else {
        folder
            .is_none()
            .then(|| format!("{}: {}", card.origin, no_folder(&card.file)))
    }
}

/// Refuse the deck's first `.WAVE` card this run cannot write, before it solves: every card
/// in the browser, and every card of a run with no `folder`.
pub(crate) fn refuse_unwritable(
    parsed: &rspice_core::Netlist,
    folder: Option<&Path>,
) -> Result<(), PreparationError> {
    let in_browser = cfg!(target_arch = "wasm32");
    match parsed
        .wave_files
        .iter()
        .find_map(|card| refusal(card, in_browser, folder))
    {
        Some(reason) => Err(PreparationError::new(
            PreparationStage::SourceChecks,
            reason,
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> WaveFile {
        let parsed = rspice_core::Netlist::parse(
            "* wave\nV1 a 0 SIN(0 1 50)\nR1 a 0 1k\n.tran 0 20m\n.wave out.wav 16 1000 V(a)\n.end\n",
        )
        .expect("the deck parses");
        parsed.wave_files[0].clone()
    }

    #[test]
    fn the_browser_refuses_a_wave_card_before_the_run() {
        let reason = refusal(&card(), true, Some(Path::new("."))).expect("the browser refuses");
        assert!(
            reason.ends_with(
                ".WAVE writes out.wav, and a run in the browser has no folder to write it to; \
                 run the deck in the desktop application or the CLI"
            ),
            "{reason}"
        );
    }

    #[test]
    fn the_desktop_refuses_a_wave_card_only_without_a_folder() {
        assert_eq!(refusal(&card(), false, Some(Path::new("."))), None);
        let reason = refusal(&card(), false, None).expect("no folder");
        assert!(
            reason.ends_with(
                ".WAVE writes out.wav, and this run has no folder of its own to write it to; \
                 save the deck or the project first"
            ),
            "{reason}"
        );
    }
}

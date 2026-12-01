//! Where a deck's `.WAVE` files go in the application: into the deck's folder, or the folder of
//! the project's root sheet, once the run has finished. A run with no such folder, or one in
//! the browser, which has no folder to write a file to, refuses the card before it solves.

use std::path::Path;

use rspice_core::netlist::WaveFile;

use crate::preparation::{PreparationError, PreparationStage};

/// Why a run with no folder of its own cannot write `file`.
pub(crate) fn no_folder(file: &(impl std::fmt::Display + ?Sized)) -> String {
    format!(
        ".WAVE writes {file}, and this run has no folder of its own to write it to; save the \
         deck or the project first"
    )
}

/// Why a run cannot write `file`: in the browser, which has no folder to write a file to, or on
/// the desktop with no `folder`, the deck's or the project's root sheet's.
fn unwritable(
    file: &(impl std::fmt::Display + ?Sized),
    in_browser: bool,
    folder: Option<&Path>,
) -> Option<String> {
    if in_browser {
        Some(format!(
            ".WAVE writes {file}, and a run in the browser has no folder to write it to; run \
             the deck in the desktop application or the CLI"
        ))
    } else {
        folder.is_none().then(|| no_folder(file))
    }
}

/// Why a run cannot write `card`'s file, naming the card.
fn refusal(card: &WaveFile, in_browser: bool, folder: Option<&Path>) -> Option<String> {
    unwritable(&card.file, in_browser, folder).map(|reason| format!("{}: {reason}", card.origin))
}

/// Why this build's run cannot write `file`, a WAV file a transient's form names, into the
/// folder of `sheet`, the project's root sheet, and what to do: every file in the browser, and
/// every file of a design not yet saved.
pub fn form_refusal(file: &str, sheet: Option<&Path>) -> Option<String> {
    form_refusal_in(
        file.trim(),
        cfg!(target_arch = "wasm32"),
        sheet.and_then(Path::parent),
    )
}

fn form_refusal_in(file: &str, in_browser: bool, folder: Option<&Path>) -> Option<String> {
    if in_browser {
        Some(format!(
            "A run in the browser has no folder to write the WAV file {file} into. Run the \
             design in the desktop application to write it."
        ))
    } else {
        folder.is_none().then(|| {
            format!(
                "The WAV file {file} goes into the design's folder, and the design is not saved \
                 yet. Save the project first."
            )
        })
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

    /// A form's WAV file is refused in the form's words: in the browser,
    /// and on the desktop only while the design has no folder.
    #[test]
    fn a_form_s_wave_file_is_refused_in_plain_words() {
        assert_eq!(
            form_refusal_in("out.wav", true, Some(Path::new("."))).as_deref(),
            Some(
                "A run in the browser has no folder to write the WAV file out.wav into. Run the \
                 design in the desktop application to write it."
            )
        );
        assert_eq!(
            form_refusal_in("out.wav", false, Some(Path::new("."))),
            None
        );
        assert_eq!(
            form_refusal_in("out.wav", false, None).as_deref(),
            Some(
                "The WAV file out.wav goes into the design's folder, and the design is not \
                 saved yet. Save the project first."
            )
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

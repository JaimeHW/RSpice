//! What the dialog asks of the system's printers, and what they answered.
//!
//! The list of names comes from the system alone. Each question to a printer
//! is asked on a thread of its own, so one that is switched off or on another
//! network holds up nothing but what is known of it.

#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use crate::time_compat::Instant;
use crate::workbench::hardcopy_adapters::print::{
    DriverSettings, HardcopyPrintError, PrinterCapabilitySnapshot, PrinterDescription, PrinterList,
    describe_native_printer, list_native_printers, mode_is_the_drivers,
    resolve_native_printer_mode,
};
use rspice_hardcopy_contract::{PrinterRasterGeometry, ResolvedOrientation};
use rspice_vocabulary::product::ContentDigest;

/// How long, in seconds, an answer is awaited before the reader is told that
/// it may not come.
const LATE_AFTER: f32 = 15.0;

/// Why a printer that was asked says nothing.
const BROKE_OFF: &str = "the question to it broke off because of an error in RSpice";

/// A question on its way, and its answer once it has one.
#[derive(Debug, Clone)]
struct Asked<T> {
    answer: Arc<OnceLock<Result<T, String>>>,
    since: Instant,
}

impl<T: Send + Sync + 'static> Asked<T> {
    /// Ask `question` beside the window. `broke_off` is what the reader is
    /// told when RSpice itself fails in it.
    fn ask(
        broke_off: &'static str,
        question: impl FnOnce() -> Result<T, HardcopyPrintError> + Send + 'static,
    ) -> Self {
        let asked = Self {
            answer: Arc::new(OnceLock::new()),
            since: Instant::now(),
        };
        let answer = Arc::clone(&asked.answer);
        let repaint = super::publish::repaint_context();
        let thread = std::thread::Builder::new()
            .name("rspice-printer".to_owned())
            .spawn(move || {
                let said = std::panic::catch_unwind(std::panic::AssertUnwindSafe(question))
                    .map_or_else(
                        |_| Err(broke_off.to_owned()),
                        |said| said.map_err(|error| error.to_string()),
                    );
                let _ = answer.set(said);
                repaint.request_repaint();
            });
        if let Err(error) = thread {
            let _ = asked.answer.set(Err(error.to_string()));
        }
        asked
    }

    fn known(answer: Result<T, String>) -> Self {
        Self {
            answer: Arc::new(OnceLock::from(answer)),
            since: Instant::now(),
        }
    }

    fn answer(&self) -> Option<&Result<T, String>> {
        self.answer.get()
    }

    fn is_late(&self) -> bool {
        self.answer().is_none() && self.since.elapsed().as_secs_f32() > LATE_AFTER
    }
}

/// One way a printer lays a page: what its driver states the page's pixels
/// and printable area for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PrinterMode {
    pub(super) printer: ContentDigest,
    pub(super) paper_id: i16,
    pub(super) dpi: u16,
    pub(super) orientation: ResolvedOrientation,
    /// What was set in the driver's own window, which can move the margins.
    pub(super) driver: Option<ContentDigest>,
}

/// What the dialog waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrinterWait {
    /// The names of the printers.
    Names { late: bool },
    /// The chosen printer.
    Answer { late: bool },
}

/// The system's printers as far as they are known.
#[derive(Debug, Clone, Default)]
pub struct Printers {
    names: Option<Asked<PrinterList>>,
    /// Whether the names were told to the dialog.
    names_taken: bool,
    /// The printer asked about itself.
    chosen: Option<(String, Asked<PrinterDescription>)>,
    /// The modes the chosen printer was asked for.
    modes: Vec<(PrinterMode, Asked<PrinterRasterGeometry>)>,
    /// Whether the dialog waits for one of them.
    mode_awaited: bool,
    /// The paper each printer that answered starts on.
    default_papers: BTreeMap<String, i16>,
    /// The printers that cannot be used, with why.
    unusable: BTreeMap<String, String>,
    #[cfg(test)]
    stand_in: Option<Arc<StandIn>>,
}

/// Printers of a test's own, in place of the computer's.
#[cfg(test)]
#[derive(Debug)]
struct StandIn {
    printers: BTreeMap<String, Result<PrinterDescription, String>>,
    /// Lets the next question about a mode be answered.
    let_answer: std::sync::mpsc::Sender<()>,
    answers: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Printers {
    /// Ask the system for its printers, once.
    pub(super) fn look(&mut self) {
        if self.names.is_none() {
            self.names = Some(Asked::ask(
                "The search for printers broke off because of an error in RSpice.",
                list_native_printers,
            ));
        }
    }

    /// No printer can be used here, for the given reason.
    pub(super) fn none_because(&mut self, reason: &str) {
        self.names = Some(Asked::known(Err(reason.to_owned())));
    }

    /// The names, once the system has told them.
    pub(crate) fn names(&self) -> &[String] {
        match self.names.as_ref().and_then(Asked::answer) {
            Some(Ok(list)) => list.names(),
            _ => &[],
        }
    }

    pub(crate) fn looks_for_names(&self) -> bool {
        self.names
            .as_ref()
            .is_some_and(|names| names.answer().is_none())
    }

    /// Whether the names came since this was last asked.
    pub(super) fn names_came(&mut self) -> bool {
        let came = !self.names_taken && self.names.as_ref().is_some_and(|n| n.answer().is_some());
        self.names_taken |= came;
        came
    }

    /// Ask `printer_id` about itself.
    pub(super) fn ask(&mut self, printer_id: &str) {
        self.unusable.remove(printer_id);
        self.ask_none();
        let id = printer_id.to_owned();
        #[cfg(test)]
        if let Some(own) = &self.stand_in {
            self.chosen = Some((id, Asked::known(own.printers[printer_id].clone())));
            return;
        }
        let question = {
            let id = id.clone();
            move || describe_native_printer(&id)
        };
        self.chosen = Some((id, Asked::ask(BROKE_OFF, question)));
    }

    /// Forget the questions on their way and what they were about.
    pub(super) fn ask_none(&mut self) {
        self.chosen = None;
        self.modes.clear();
        self.mode_awaited = false;
    }

    /// The chosen printer's answer, when it has just come. A refusal is kept
    /// as what makes the printer unusable.
    pub(super) fn chosen_came(&mut self) -> Option<(String, Option<PrinterDescription>)> {
        let answer = self.chosen.as_ref()?.1.answer()?.clone();
        let (id, _) = self.chosen.take()?;
        match answer {
            Ok(printer) => Some((id, Some(printer))),
            Err(reason) => {
                self.unusable.insert(id.clone(), reason);
                Some((id, None))
            }
        }
    }

    /// Keep the paper `printer` starts on.
    pub(super) fn know(&mut self, printer: &PrinterDescription) {
        let id = printer.capabilities.device_id().to_owned();
        if let Some(paper) = printer.default_paper {
            self.default_papers.insert(id, paper);
        }
    }

    pub(super) fn default_paper(&self, printer_id: &str) -> Option<i16> {
        self.default_papers.get(printer_id).copied()
    }

    /// Why `printer_id` cannot be used, once it was asked. It is asked again
    /// when the dialog opens the next time.
    pub(crate) fn refusal(&self, printer_id: &str) -> Option<String> {
        let reason = self.unusable.get(printer_id)?;
        Some(format!("{printer_id} cannot be used: {reason}"))
    }

    /// Why `printer_id`, or without one any printer, cannot be used.
    pub(crate) fn fault(&self, printer_id: &str) -> Option<String> {
        if let Some(refusal) = self.refusal(printer_id) {
            return Some(refusal);
        }
        match self.names.as_ref()?.answer()? {
            Err(reason) => Some(reason.clone()),
            Ok(list) if list.names().is_empty() => {
                Some("No printer is installed on this computer.".to_owned())
            }
            Ok(_) => None,
        }
    }

    /// How `printer` lays a page out in `mode`, once its driver has said so.
    /// A driver is asked one question at a time, the one asked for last after
    /// the one on its way.
    pub(super) fn geometry(
        &mut self,
        printer: &PrinterCapabilitySnapshot,
        mode: PrinterMode,
        settings: Option<&DriverSettings>,
    ) -> Option<Result<PrinterRasterGeometry, String>> {
        if let Some((_, asked)) = self.modes.iter().find(|(known, _)| *known == mode) {
            return asked.answer().cloned();
        }
        if self.waits_for_a_mode() {
            return None;
        }
        let (printer, settings) = (printer.clone(), settings.cloned());
        let by_driver = mode_is_the_drivers(&printer);
        let question = move || {
            resolve_native_printer_mode(
                &printer,
                &mode.paper_id.to_string(),
                mode.dpi,
                mode.orientation,
                settings.as_ref(),
            )
        };
        #[cfg(test)]
        let (by_driver, question) = {
            let own = self.stand_in.clone();
            let held = own.is_some();
            let question = move || {
                if let Some(own) = own {
                    own.answers.lock().unwrap().recv().unwrap();
                }
                question()
            };
            (by_driver || held, question)
        };
        let asked = if by_driver {
            Asked::ask(BROKE_OFF, question)
        } else {
            Asked::known(question().map_err(|error| error.to_string()))
        };
        let answer = asked.answer().cloned();
        self.modes.push((mode, asked));
        self.mode_awaited = answer.is_none();
        answer
    }

    /// Whether a mode the dialog waits for has just been answered.
    pub(super) fn mode_came(&mut self) -> bool {
        let came = self.mode_awaited && !self.waits_for_a_mode();
        self.mode_awaited &= !came;
        came
    }

    fn waits_for_a_mode(&self) -> bool {
        self.modes.iter().any(|(_, asked)| asked.answer().is_none())
    }

    /// What is still on its way for a page that goes to a printer.
    pub(crate) fn waits_for(&self) -> Option<PrinterWait> {
        if let Some((_, asked)) = &self.chosen {
            return Some(PrinterWait::Answer {
                late: asked.is_late(),
            });
        }
        if let Some((_, asked)) = self
            .modes
            .iter()
            .find(|(_, asked)| asked.answer().is_none())
        {
            return Some(PrinterWait::Answer {
                late: asked.is_late(),
            });
        }
        let names = self.names.as_ref()?;
        names.answer().is_none().then(|| PrinterWait::Names {
            late: names.is_late(),
        })
    }
}

#[cfg(test)]
impl Printers {
    /// A list of printers that is still on its way.
    pub(crate) fn still_looking() -> Self {
        Self {
            names: Some(Asked {
                answer: Arc::new(OnceLock::new()),
                since: Instant::now(),
            }),
            ..Self::default()
        }
    }

    /// The printers of a test, the first of them the one the system prints
    /// on. Each says at once what it is or why it cannot be used, and its
    /// driver answers for a page when [`Self::let_answer`] says so.
    pub(crate) fn standing_in(printers: Vec<(&str, Result<PrinterDescription, String>)>) -> Self {
        let (let_answer, answers) = std::sync::mpsc::channel();
        let names = printers
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect();
        let first = printers.first().map(|(name, _)| *name);
        Self {
            names: Some(Asked::known(Ok(PrinterList::new(names, first)))),
            stand_in: Some(Arc::new(StandIn {
                printers: printers
                    .into_iter()
                    .map(|(name, answer)| (name.to_owned(), answer))
                    .collect(),
                let_answer,
                answers: std::sync::Mutex::new(answers),
            })),
            ..Self::default()
        }
    }

    /// Have the driver answer the question it was asked, and wait for it.
    pub(crate) fn let_answer(&self) {
        let own = self.stand_in.as_ref().expect("a test's own printers");
        own.let_answer.send(()).unwrap();
        while self.waits_for_a_mode() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

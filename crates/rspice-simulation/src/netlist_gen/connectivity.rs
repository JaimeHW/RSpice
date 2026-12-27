//! The generator's view of the one connectivity extraction.
//!
//! Netlisting traces nothing of its own. It asks [`rspice_design::connectivity`] what the
//! drawing connects and folds the answer into the emission state, so a terminal
//! carries the same node identity in the deck, in the net summary, and in the
//! electrical rule check.

use super::*;
use rspice_design::connectivity::ConnectivityDiagnosticKind;

impl<'a> NetlistGenerator<'a> {
    /// Resolve this schematic's connectivity and adopt it.
    ///
    /// Diagnostics arrive in the order the extraction found them and are routed
    /// by whether the deck can be emitted while they stand. A width mismatch
    /// additionally becomes a typed defect, because a repair attaches to the
    /// kind rather than to the text of an error.
    pub(super) fn extract_connectivity(&mut self) {
        let extracted =
            rspice_design::connectivity::extract_with_hierarchy(self.schematic, self.hierarchy);
        for diagnostic in &extracted.diagnostics {
            let message = diagnostic.message.clone();
            match diagnostic.component {
                // Only a placed copy of the cell loses the pin, so the pass
                // that writes the cell's definition refuses it.
                _ if diagnostic.kind == ConnectivityDiagnosticKind::TiedInterfacePin => {}
                _ if !diagnostic.blocking => self.warnings.push(message),
                Some(component) => self.refuse_by_id(component, message),
                None => self.errors.push(message.into()),
            }
        }
        for mismatch in &extracted.vector_nets.mismatches {
            self.defects.push(NetlistDefect::WidthMismatch {
                owner: mismatch.owner.clone(),
                declared_width: mismatch.declared_width,
                found_width: mismatch.found_width,
                detail: mismatch.message(),
            });
        }
        self.connectivity = extracted;
    }
}

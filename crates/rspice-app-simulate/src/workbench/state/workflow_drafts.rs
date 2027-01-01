//! The drafts the Simulation Studio's workflow dialogs edit.
//!
//! `state.rs` is the shell's persisted and navigational record: routes, dock
//! geometry, which page each workspace is showing, which document is open.
//! These are the opposite kind of thing: editor drafts only, kept out of
//! session persistence so an interrupted or cancelled workflow can never become
//! authoritative project configuration after restart.
//!
//! That is the seam: everything here is one surface's uncommitted transaction,
//! discarded on cancel and on restart, and nothing here is read by the
//! navigation, layout or document-registry state. Each draft names only
//! `crate::product` identities and `crate::simulation` vocabulary, so the file
//! sits at the same rank its parent does and adds no edge of its own.
//!
//! Each dialog keeps its committed inputs in a type of its own, so two dialogs
//! growing at once merge as two disjoint types rather than colliding on one
//! field list.

/// Transactional workflow currently owned by the Simulation Studio surface.
///
/// These are editor drafts only. They are deliberately excluded from session
/// persistence so an interrupted or cancelled workflow can never become
/// authoritative project configuration after restart.
#[derive(Debug, Clone)]
pub enum SimulationWorkflowDialog {
    CompareTests(CompareTestsDraft),
    DesignVariableImport(DesignVariableImportDraft),
    RunSetup(RunSetupDraft),
    VariableOnDrawings(VariableOnDrawingsDraft),
}

/// Why an import of variables, or one row of it, cannot be taken.
///
/// Every row carries its own, so a sheet with forty rows and three different
/// problems reports all three where they are. The set is deliberately small:
/// five kinds of thing a sheet gets wrong, not one variant per message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariableImportRefusal {
    /// The sheet is not a table this import can read: a column it does not
    /// name, a column named twice, a required column missing, malformed CSV,
    /// or more rows or bytes than one import may carry.
    Schema { line: u64, detail: String },
    /// A row names a variable that cannot be a parameter identifier.
    Identifier {
        line: u64,
        subject: String,
        detail: String,
    },
    /// A value does not read as the quantity its row declares.
    Dimension {
        line: u64,
        subject: String,
        detail: String,
    },
    /// A row's bounds are half-written, inconsistent, or exclude its own value.
    Bounds {
        line: u64,
        subject: String,
        detail: String,
    },
    /// A name an earlier row that is on has too.
    Collision {
        line: u64,
        subject: String,
        detail: String,
    },
}

impl VariableImportRefusal {
    /// The file's own line, counted the way an editor counts it.
    #[must_use]
    pub const fn line(&self) -> u64 {
        match self {
            Self::Schema { line, .. }
            | Self::Identifier { line, .. }
            | Self::Dimension { line, .. }
            | Self::Bounds { line, .. }
            | Self::Collision { line, .. } => *line,
        }
    }

    /// The variable this refusal is about, where it is about one. A schema
    /// refusal is about the sheet, so it names nothing.
    #[must_use]
    pub fn subject(&self) -> Option<&str> {
        match self {
            Self::Schema { .. } => None,
            Self::Identifier { subject, .. }
            | Self::Dimension { subject, .. }
            | Self::Bounds { subject, .. }
            | Self::Collision { subject, .. } => Some(subject),
        }
    }

    /// The words saying how, without the line or the variable in front.
    #[must_use]
    pub fn detail(&self) -> &str {
        match self {
            Self::Schema { detail, .. }
            | Self::Identifier { detail, .. }
            | Self::Dimension { detail, .. }
            | Self::Bounds { detail, .. }
            | Self::Collision { detail, .. } => detail,
        }
    }

    /// The same refusal, reported against `line`.
    ///
    /// A row is checked without reference to where it came from — the checks
    /// are about the values, not the file — so the line is bound afterwards by
    /// the reader that knows it. Without this the caller would have to rebuild
    /// each variant to change one field.
    #[must_use]
    pub fn at_line(self, line: u64) -> Self {
        match self {
            Self::Schema { detail, .. } => Self::Schema { line, detail },
            Self::Identifier {
                subject, detail, ..
            } => Self::Identifier {
                line,
                subject,
                detail,
            },
            Self::Dimension {
                subject, detail, ..
            } => Self::Dimension {
                line,
                subject,
                detail,
            },
            Self::Bounds {
                subject, detail, ..
            } => Self::Bounds {
                line,
                subject,
                detail,
            },
            Self::Collision {
                subject, detail, ..
            } => Self::Collision {
                line,
                subject,
                detail,
            },
        }
    }

    /// The refusal as one sentence: the line, the variable, and how, as in
    /// "Line 4, RLOAD: name is required." A refusal with no line, which a
    /// picker that failed gives, is the words alone.
    #[must_use]
    pub fn message(&self) -> String {
        let detail = self.detail().trim_end_matches('.');
        match (self.line(), self.subject()) {
            (0, None) => {
                let mut letters = detail.chars();
                letters.next().map_or_else(String::new, |first| {
                    format!("{}{}.", first.to_uppercase(), letters.as_str())
                })
            }
            (0, Some(subject)) => format!("{subject}: {detail}."),
            (line, None) => format!("Line {line}: {detail}."),
            (line, Some(subject)) => format!("Line {line}, {subject}: {detail}."),
        }
    }
}

/// What importing a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariableImportEffect {
    /// The variable is new.
    Adds,
    /// A variable has the name already and takes what the row states: what
    /// that changes, in words, as in "1.8 becomes 1.2, and its range changes".
    Updates(String),
    /// A variable has the name and all the row states already.
    Keeps,
}

/// One row of the sheet, resolved against the mapping the dialog is showing.
///
/// A refused row is kept rather than dropped. An import that silently omitted
/// the rows it could not read would leave the engineer comparing counts to work
/// out what had happened to the other four.
#[derive(Debug, Clone)]
pub struct DesignVariableImportRow {
    /// The file's own line number.
    pub line: u64,
    /// The name as written. A row refused *for* its name still has to be
    /// identifiable in the table, so this is the raw cell rather than a
    /// validated identifier.
    pub name: String,
    /// The row resolved against the current column mapping.
    pub draft: DesignVariableDraft,
    /// Whether the row's scope is every test: it joins the project's shared
    /// variables rather than the test's own.
    pub shared: bool,
    /// What importing the row does, where nothing refuses it.
    pub effect: VariableImportEffect,
    /// Why this row cannot be imported, if it cannot.
    pub refusal: Option<VariableImportRefusal>,
    /// Whether the row is on: it can be imported, and the reader has not
    /// switched it off.
    pub accepted: bool,
}

impl DesignVariableImportRow {
    /// Whether the row reads and changes something.
    #[must_use]
    pub fn can_be_imported(&self) -> bool {
        self.refusal.is_none() && self.effect != VariableImportEffect::Keeps
    }
}

/// A sheet of variables part-way through being imported.
///
/// The sheet is read once and kept as cells. Everything the dialog offers —
/// which column feeds which field and which rows to take —
/// re-resolves those same cells, so changing a mapping does not ask for the
/// file again and no control edits the sheet.
///
/// [`Self::rows`] is a derived view, rebuilt when a choice changes rather than
/// on every frame: resolving five hundred rows means several hundred quantity
/// parses, and a dialog that did that at frame rate would be doing it for the
/// whole time it was open.
#[derive(Debug, Clone)]
pub struct DesignVariableImportDraft {
    /// The file the sheet came from, as receipts and refusals name it.
    pub source_name: String,
    /// The sheet's own header cells, in file order. These are what the mapping
    /// controls offer, so an engineer binds a column by the name they wrote.
    pub headers: Vec<String>,
    /// Every data row's raw cells, with the line each came from. Parsed once,
    /// when the sheet arrived.
    pub cells: Vec<(u64, Vec<String>)>,
    /// Which sheet field each declared column reads from: indexed by declared
    /// column, holding a position in [`Self::headers`]. `None` is a column the
    /// sheet does not supply, which falls back to the create dialog's default.
    pub binding: Vec<Option<usize>>,
    /// The resolved rows, in file order.
    pub rows: Vec<DesignVariableImportRow>,
    /// The lines the reader switched off. A row that is off for another
    /// reason is not among them, so it comes on once it can be imported.
    pub switched_off: std::collections::HashSet<u64>,
    /// A refusal about the sheet itself rather than any row of it. While this
    /// is set there is nothing to preview and nothing to import.
    pub sheet_refusal: Option<VariableImportRefusal>,
    pub validation_error: Option<String>,
}

impl DesignVariableImportDraft {
    /// Open on a sheet that has been read but not yet resolved.
    ///
    /// The caller supplies the parse because parsing is the import surface's
    /// job, not this file's; what belongs here is the shape of the transaction
    /// while it is open.
    #[must_use]
    pub fn new(
        source_name: impl Into<String>,
        headers: Vec<String>,
        cells: Vec<(u64, Vec<String>)>,
        binding: Vec<Option<usize>>,
    ) -> Self {
        Self {
            source_name: source_name.into(),
            headers,
            cells,
            binding,
            rows: Vec::new(),
            switched_off: std::collections::HashSet::new(),
            sheet_refusal: None,
            validation_error: None,
        }
    }

    /// A sheet that could not be read far enough to preview anything.
    #[must_use]
    pub fn refused(source_name: impl Into<String>, refusal: VariableImportRefusal) -> Self {
        Self {
            source_name: source_name.into(),
            headers: Vec::new(),
            cells: Vec::new(),
            binding: Vec::new(),
            rows: Vec::new(),
            switched_off: std::collections::HashSet::new(),
            sheet_refusal: Some(refusal),
            validation_error: None,
        }
    }

    /// The rows that are on: what the import takes.
    pub fn accepted_rows(&self) -> impl Iterator<Item = &DesignVariableImportRow> {
        self.rows.iter().filter(|row| row.accepted)
    }

    /// How many rows are on.
    #[must_use]
    pub fn accepted_count(&self) -> usize {
        self.accepted_rows().count()
    }

    /// Switch the row of `line` on or off, or every row where `line` is
    /// `None`. The rows follow once they are marked again.
    pub fn switch(&mut self, line: Option<u64>, on: bool) {
        match (line, on) {
            (Some(line), true) => {
                self.switched_off.remove(&line);
            }
            (Some(line), false) => {
                self.switched_off.insert(line);
            }
            (None, true) => self.switched_off.clear(),
            (None, false) => self
                .switched_off
                .extend(self.cells.iter().map(|(line, _)| *line)),
        }
    }
}

/// The two tests Compare reads side by side, first and second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareTestsDraft {
    pub first: crate::product::SimulationPlanId,
    pub second: crate::product::SimulationPlanId,
}

/// The run Setup of this run reads, and whether it lists every setting or
/// only those the test now sets differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSetupDraft {
    pub run: crate::product::RunId,
    pub all: bool,
}

/// A variable that took another name while parts on the drawings still read
/// it by the old one, which the person may rename with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableOnDrawingsDraft {
    pub from: String,
    pub to: String,
    /// The fields of the parts that read it, in words: `R3 value`.
    pub places: Vec<String>,
    /// What reads the old name and is not changed with the parts.
    pub kept: Vec<String>,
    /// The other tests that have a variable of the old name.
    pub other_tests: Vec<String>,
    /// Why the drawings did not take the change, once they refused it.
    pub error: Option<String>,
}

/// One row of the sheet as the import reads it, before it is a variable.
#[derive(Debug, Clone, Default)]
pub struct DesignVariableDraft {
    pub name: String,
    pub expression: String,
    pub quantity: usize,
    pub description: String,
    pub allowed_range: String,
    /// Whether the optimizer may tune it.
    pub tunable: bool,
}

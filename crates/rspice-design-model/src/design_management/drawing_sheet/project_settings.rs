//! Project drawing-sheet settings: the project default format, its title
//! values and document control, and the receipts of committed sheet edits.

use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrawingSheetNewSheetPolicy {
    #[default]
    ProjectDefault,
    MatchCurrent,
}

/// Project-domain evidence for a committed sheet edit or Sheet Format Manager
/// operation. It is deliberately independent from transient console messages
/// and undo history so a saved project can explain every multi-sheet format
/// mutation after reopening.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrawingSheetTransactionKind {
    PageSetup,
    SheetFormatManager,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawingSheetTransactionSkip {
    pub sheet_id: SheetId,
    pub sheet_name: String,
    pub reason: String,
}

impl DrawingSheetTransactionSkip {
    fn validate(&self) -> Result<(), DesignManagementError> {
        require_non_nil(self.sheet_id.as_uuid(), "drawing sheet transaction skip")?;
        validate_name("drawing sheet transaction skipped sheet", &self.sheet_name)?;
        validate_value("drawing sheet transaction skip reason", &self.reason, false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawingSheetTransactionReceipt {
    pub catalog_revision: u64,
    pub kind: DrawingSheetTransactionKind,
    pub owner_cell_view_key: String,
    pub source_format_digest: ContentDigest,
    pub selected_sheet_ids: Vec<SheetId>,
    pub applied_sheet_ids: Vec<SheetId>,
    pub unchanged_sheet_ids: Vec<SheetId>,
    pub skipped: Vec<DrawingSheetTransactionSkip>,
    #[serde(default)]
    pub project_default_changed: bool,
    #[serde(default)]
    pub project_settings_changed: bool,
}

impl DrawingSheetTransactionReceipt {
    pub fn validate(&self) -> Result<(), DesignManagementError> {
        require_nonzero_revision(
            self.catalog_revision,
            "drawing sheet transaction receipt",
            self.owner_cell_view_key.clone(),
        )?;
        canonical_cell_view_key(&self.owner_cell_view_key)?;
        require_limit(
            "drawing sheet transaction selected sheets",
            self.selected_sheet_ids.len(),
            MAX_DESIGN_SHEETS,
        )?;
        require_limit(
            "drawing sheet transaction applied sheets",
            self.applied_sheet_ids.len(),
            MAX_DESIGN_SHEETS,
        )?;
        require_limit(
            "drawing sheet transaction unchanged sheets",
            self.unchanged_sheet_ids.len(),
            MAX_DESIGN_SHEETS,
        )?;
        require_limit(
            "drawing sheet transaction skipped sheets",
            self.skipped.len(),
            MAX_DESIGN_SHEETS,
        )?;
        if self.selected_sheet_ids.is_empty() {
            return Err(DesignManagementError::ActiveSelectionRequired(
                "drawing sheet transaction sheet",
            ));
        }
        let mut selected = BTreeSet::new();
        for id in &self.selected_sheet_ids {
            require_non_nil(id.as_uuid(), "drawing sheet transaction selected sheet")?;
            if !selected.insert(*id) {
                return Err(DesignManagementError::DuplicateIdentity {
                    domain: "drawing sheet transaction selected sheet",
                    identity: id.to_string(),
                });
            }
        }
        let mut dispositions = BTreeSet::new();
        for id in &self.applied_sheet_ids {
            require_non_nil(id.as_uuid(), "drawing sheet transaction applied sheet")?;
            if !selected.contains(id) {
                return Err(DesignManagementError::MissingReference {
                    domain: "drawing sheet transaction selected sheet",
                    identity: id.to_string(),
                });
            }
            if !dispositions.insert(*id) {
                return Err(DesignManagementError::DuplicateIdentity {
                    domain: "drawing sheet transaction disposition",
                    identity: id.to_string(),
                });
            }
        }
        for id in &self.unchanged_sheet_ids {
            require_non_nil(id.as_uuid(), "drawing sheet transaction unchanged sheet")?;
            if !selected.contains(id) {
                return Err(DesignManagementError::MissingReference {
                    domain: "drawing sheet transaction selected sheet",
                    identity: id.to_string(),
                });
            }
            if !dispositions.insert(*id) {
                return Err(DesignManagementError::DuplicateIdentity {
                    domain: "drawing sheet transaction disposition",
                    identity: id.to_string(),
                });
            }
        }
        for skip in &self.skipped {
            skip.validate()?;
            if !selected.contains(&skip.sheet_id) {
                return Err(DesignManagementError::MissingReference {
                    domain: "drawing sheet transaction selected sheet",
                    identity: skip.sheet_id.to_string(),
                });
            }
            if !dispositions.insert(skip.sheet_id) {
                return Err(DesignManagementError::DuplicateIdentity {
                    domain: "drawing sheet transaction disposition",
                    identity: skip.sheet_id.to_string(),
                });
            }
        }
        if dispositions.len() != selected.len() {
            return Err(DesignManagementError::NumericRange(
                "drawing sheet transaction disposition coverage",
            ));
        }
        if self.applied_sheet_ids.is_empty()
            && self.skipped.is_empty()
            && !self.project_default_changed
            && !self.project_settings_changed
        {
            return Err(DesignManagementError::NoChanges(
                "drawing sheet transaction receipt",
            ));
        }
        Ok(())
    }
}

/// Refuse a size name the way the person naming the size reads it: which
/// characters it cannot hold, or how long it can be.
pub(in crate::design_management) fn validate_drawing_sheet_size_name(
    name: &str,
) -> Result<(), DesignManagementError> {
    if name.chars().any(|character| {
        matches!(
            character,
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
        )
    }) {
        return Err(DesignManagementError::DocumentControl(
            "A size name cannot contain \\ / : * ? \" < > or |.",
        ));
    }
    if name.chars().count() > MAX_DRAWING_SHEET_SIZE_NAME_CHARS {
        return Err(DesignManagementError::DocumentControl(
            SIZE_NAME_LENGTH_REFUSAL,
        ));
    }
    Ok(())
}

/// The refusal of a size name longer than
/// [`MAX_DRAWING_SHEET_SIZE_NAME_CHARS`], which it states in words.
const SIZE_NAME_LENGTH_REFUSAL: &str = "A size name can be at most 48 characters long.";
const _: () = assert!(
    MAX_DRAWING_SHEET_SIZE_NAME_CHARS == 48,
    "SIZE_NAME_LENGTH_REFUSAL states the limit"
);

/// Lifecycle state of the controlled schematic document represented by its
/// drawing sheets. This is intentionally independent of catalog and sheet
/// object revisions: those revisions are concurrency authorities, not
/// engineering release identifiers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrawingSheetReleaseStatus {
    #[default]
    Draft,
    InReview,
    Released,
    Obsolete,
}

impl DrawingSheetReleaseStatus {
    pub const ALL: [Self; 4] = [Self::Draft, Self::InReview, Self::Released, Self::Obsolete];

    /// The status in ISO 7200's words, wherever RSpice letters or offers it.
    /// The stored names are the ones the states were saved under before.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Draft => "In preparation",
            Self::InReview => "Under approval",
            Self::Released => "Released",
            Self::Obsolete => "Withdrawn",
        }
    }
}

/// What ISO 7200 advises against in a revision index, if `revision` does
/// it: the letters I and O, which read as the digits 1 and 0, or more than
/// the two characters it gives the index. An advisory, not a refusal: a
/// document already issued under such an index keeps it.
#[must_use]
pub fn drawing_sheet_revision_advisory(revision: &str) -> Option<&'static str> {
    if revision
        .chars()
        .any(|letter| matches!(letter, 'I' | 'O' | 'i' | 'o'))
    {
        Some("ISO 7200 advises against I and O in a revision index: they read as 1 and 0.")
    } else if revision.chars().count() > 2 {
        Some("ISO 7200 gives a revision index two characters.")
    } else {
        None
    }
}

/// Project-owned document-control authority projected into every drawing
/// sheet title block and frozen into hardcopy publication identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawingSheetDocumentControl {
    /// The revision index, such as `B`. Empty until the document is issued
    /// one; where it stands meanwhile is `status`.
    pub revision: String,
    /// Exact UTC calendar date in `YYYY-MM-DD` form. Empty means the document
    /// has not been dated for review or release.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub revision_date_utc: String,
    pub status: DrawingSheetReleaseStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub change_reference: String,
}

impl Default for DrawingSheetDocumentControl {
    fn default() -> Self {
        Self {
            revision: String::new(),
            revision_date_utc: String::new(),
            status: DrawingSheetReleaseStatus::Draft,
            change_reference: String::new(),
        }
    }
}

impl DrawingSheetDocumentControl {
    pub fn validate(&self) -> Result<(), DesignManagementError> {
        validate_value("drawing sheet document revision", &self.revision, true)?;
        validate_bounded_document_control_text(
            "drawing sheet document revision",
            &self.revision,
            MAX_DRAWING_SHEET_REVISION_BYTES,
        )?;
        validate_value(
            "drawing sheet document revision date",
            &self.revision_date_utc,
            true,
        )?;
        if !self.revision_date_utc.is_empty()
            && !is_exact_iso_calendar_date(&self.revision_date_utc)
        {
            return Err(DesignManagementError::DocumentControl(
                "The date must be a calendar date written YYYY-MM-DD.",
            ));
        }
        validate_value(
            "drawing sheet document change reference",
            &self.change_reference,
            true,
        )?;
        validate_bounded_document_control_text(
            "drawing sheet document change reference",
            &self.change_reference,
            MAX_DRAWING_SHEET_CHANGE_REFERENCE_BYTES,
        )?;
        if matches!(
            self.status,
            DrawingSheetReleaseStatus::Released | DrawingSheetReleaseStatus::Obsolete
        ) {
            if self.revision_index().is_empty() {
                return Err(DesignManagementError::DocumentControl(
                    "A released or withdrawn document needs a revision.",
                ));
            }
            if self.revision_date_utc.is_empty() {
                return Err(DesignManagementError::DocumentControl(
                    "A released or withdrawn document needs a date.",
                ));
            }
        }
        Ok(())
    }

    /// The revision index a title block letters: empty until the document is
    /// issued one.
    #[must_use]
    pub fn revision_index(&self) -> &str {
        &self.revision
    }

    /// What ISO 7200 advises against in the revision index, if anything
    /// (see [`drawing_sheet_revision_advisory`]).
    #[must_use]
    pub fn revision_advisory(&self) -> Option<&'static str> {
        drawing_sheet_revision_advisory(self.revision_index())
    }
}

fn validate_bounded_document_control_text(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), DesignManagementError> {
    if value.len() > maximum {
        return Err(DesignManagementError::TextTooLong {
            field,
            actual: value.len(),
            maximum,
        });
    }
    Ok(())
}

pub(super) fn is_exact_iso_calendar_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !(bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit()))
    {
        return false;
    }
    let Ok(year) = value[0..4].parse::<u16>() else {
        return false;
    };
    let Ok(month) = value[5..7].parse::<u8>() else {
        return false;
    };
    let Ok(day) = value[8..10].parse::<u8>() else {
        return false;
    };
    let leap_year =
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let maximum_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap_year => 29,
        2 => 28,
        _ => return false,
    };
    year != 0 && (1..=maximum_day).contains(&day)
}

/// Project-owned drawing-sheet policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DrawingSheetProjectSettings {
    pub default_format: SchematicSheetFormat,
    pub document_control: DrawingSheetDocumentControl,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transaction_receipts: Vec<DrawingSheetTransactionReceipt>,
    /// Canonical project-owned title-block values. Sheets own visibility for
    /// these fields, but never duplicate their values. Beside them, the
    /// names the project gives every sheet that types none of its own
    /// ([`DrawingSheetTitleFieldId::PROJECT_DEFAULTED`]), once one is given.
    pub title_block_field_values: BTreeMap<DrawingSheetTitleFieldId, String>,
    pub new_sheet_policy: DrawingSheetNewSheetPolicy,
    pub remember_last_explicit_format: bool,
    pub last_explicit_format: Option<SchematicSheetFormat>,
    /// The logo every title block seats in the cell that names the legal
    /// owner, like the owner's name a value of the project's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_logo: Option<DrawingSheetOwnerLogo>,
}

impl Default for DrawingSheetProjectSettings {
    fn default() -> Self {
        Self {
            default_format: SchematicSheetFormat {
                inheritance: DrawingSheetInheritance::ProjectDefault,
                ..SchematicSheetFormat::default()
            },
            document_control: DrawingSheetDocumentControl::default(),
            transaction_receipts: Vec::new(),
            title_block_field_values: default_project_title_block_field_values(),
            new_sheet_policy: DrawingSheetNewSheetPolicy::ProjectDefault,
            remember_last_explicit_format: false,
            last_explicit_format: None,
            owner_logo: None,
        }
    }
}

/// The settings as they are written, validated as they are read. Only the
/// receipts and the owner logo are left out when there are none.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DrawingSheetProjectSettingsWire {
    default_format: SchematicSheetFormat,
    document_control: DrawingSheetDocumentControl,
    #[serde(default)]
    transaction_receipts: Vec<DrawingSheetTransactionReceipt>,
    title_block_field_values: BTreeMap<DrawingSheetTitleFieldId, String>,
    new_sheet_policy: DrawingSheetNewSheetPolicy,
    remember_last_explicit_format: bool,
    last_explicit_format: Option<SchematicSheetFormat>,
    #[serde(default)]
    owner_logo: Option<DrawingSheetOwnerLogo>,
}

impl<'de> Deserialize<'de> for DrawingSheetProjectSettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = DrawingSheetProjectSettingsWire::deserialize(deserializer)?;
        let settings = Self {
            default_format: wire.default_format,
            document_control: wire.document_control,
            transaction_receipts: wire.transaction_receipts,
            title_block_field_values: wire.title_block_field_values,
            new_sheet_policy: wire.new_sheet_policy,
            remember_last_explicit_format: wire.remember_last_explicit_format,
            last_explicit_format: wire.last_explicit_format,
            owner_logo: wire.owner_logo,
        };
        settings.validate().map_err(D::Error::custom)?;
        Ok(settings)
    }
}

impl DrawingSheetProjectSettings {
    pub fn validate(&self) -> Result<(), DesignManagementError> {
        if self.default_format.inheritance != DrawingSheetInheritance::ProjectDefault {
            return Err(DesignManagementError::NumericRange(
                "project drawing sheet default inheritance",
            ));
        }
        self.default_format.validate()?;
        self.document_control.validate()?;
        validate_no_project_owned_title_values(&self.default_format)?;
        validate_project_drawing_sheet_title_field_values(&self.title_block_field_values)?;
        if let Some(format) = &self.last_explicit_format {
            format.validate()?;
            validate_no_project_owned_title_values(format)?;
            if format.inheritance != DrawingSheetInheritance::Explicit {
                return Err(DesignManagementError::NumericRange(
                    "last explicit drawing sheet format inheritance",
                ));
            }
        }
        require_limit(
            "drawing sheet transaction receipts",
            self.transaction_receipts.len(),
            MAX_DRAWING_SHEET_TRANSACTION_RECEIPTS,
        )?;
        let mut receipt_revisions = BTreeSet::new();
        for receipt in &self.transaction_receipts {
            receipt.validate()?;
            if !receipt_revisions.insert(receipt.catalog_revision) {
                return Err(DesignManagementError::DuplicateIdentity {
                    domain: "drawing sheet transaction receipt revision",
                    identity: receipt.catalog_revision.to_string(),
                });
            }
        }
        Ok(())
    }
}

pub fn validate_project_drawing_sheet_title_field_values(
    values: &BTreeMap<DrawingSheetTitleFieldId, String>,
) -> Result<(), DesignManagementError> {
    if DrawingSheetTitleFieldId::PROJECT_OWNED
        .into_iter()
        .any(|field| !values.contains_key(&field))
    {
        return Err(DesignManagementError::NumericRange(
            "project drawing sheet title field set",
        ));
    }
    for (field, value) in values {
        if !field.is_project_owned() && !field.is_project_defaulted() {
            return Err(DesignManagementError::NumericRange(
                "project drawing sheet title field ownership",
            ));
        }
        validate_value("project drawing sheet title field", value, true)?;
    }
    Ok(())
}

fn default_project_title_block_field_values() -> BTreeMap<DrawingSheetTitleFieldId, String> {
    DrawingSheetTitleFieldId::PROJECT_OWNED
        .into_iter()
        .map(|field| (field, String::new()))
        .collect()
}

pub(super) fn clear_project_owned_title_values(format: &mut SchematicSheetFormat) {
    for id in DrawingSheetTitleFieldId::PROJECT_OWNED {
        format
            .title_block
            .fields
            .entry(id)
            .or_default()
            .value
            .clear();
    }
}

fn validate_no_project_owned_title_values(
    format: &SchematicSheetFormat,
) -> Result<(), DesignManagementError> {
    if DrawingSheetTitleFieldId::PROJECT_OWNED
        .into_iter()
        .any(|id| {
            format
                .title_block
                .fields
                .get(&id)
                .is_some_and(|field| !field.value.is_empty())
        })
    {
        return Err(DesignManagementError::InvalidText {
            field: "project-owned drawing sheet title value in format",
            value: "value must be stored by project authority".to_owned(),
        });
    }
    Ok(())
}

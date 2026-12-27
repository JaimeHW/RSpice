//! Project-level design-management aggregate and transactional lifecycle operations.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesignManagementOwnershipReceipt {
    pub catalog_revision: u64,
    pub affected_sheet_catalogs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignManagementCopyReceipt {
    pub catalog_revision: u64,
    pub copied_sheet_catalogs: usize,
    pub sheet_identity_map: BTreeMap<SheetId, SheetId>,
    pub port_identity_map: BTreeMap<CrossSheetPortId, CrossSheetPortId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DesignManagementCatalog {
    schema_version: u16,
    revision: u64,
    sheet_catalogs: BTreeMap<String, SheetCatalog>,
    drawing_sheet_settings: DrawingSheetProjectSettings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesignManagementCatalogWire {
    schema_version: u16,
    revision: u64,
    sheet_catalogs: BTreeMap<String, SheetCatalog>,
    drawing_sheet_settings: DrawingSheetProjectSettings,
}

impl<'de> Deserialize<'de> for DesignManagementCatalog {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = DesignManagementCatalogWire::deserialize(deserializer)?;
        let value = Self {
            schema_version: wire.schema_version,
            revision: wire.revision,
            sheet_catalogs: wire.sheet_catalogs,
            drawing_sheet_settings: wire.drawing_sheet_settings,
        };
        value.validate().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}

impl Default for DesignManagementCatalog {
    fn default() -> Self {
        Self {
            schema_version: DESIGN_MANAGEMENT_SCHEMA_VERSION,
            revision: 1,
            sheet_catalogs: BTreeMap::new(),
            drawing_sheet_settings: DrawingSheetProjectSettings::default(),
        }
    }
}

impl DesignManagementCatalog {
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sheet_catalogs.is_empty()
            && self.drawing_sheet_settings == DrawingSheetProjectSettings::default()
    }

    #[must_use]
    pub fn sheet_catalogs(&self) -> &BTreeMap<String, SheetCatalog> {
        &self.sheet_catalogs
    }

    #[must_use]
    pub fn sheet_catalog(&self, cell_view_key: &str) -> Option<&SheetCatalog> {
        #[cfg(feature = "work-observation")]
        crate::work_tally::record(|work| work.sheet_catalog_lookups += 1);
        canonical_cell_view_key(cell_view_key)
            .ok()
            .and_then(|key| self.sheet_catalogs.get(&key))
    }

    pub fn sheet_catalog_mut(&mut self, cell_view_key: &str) -> Option<&mut SheetCatalog> {
        canonical_cell_view_key(cell_view_key)
            .ok()
            .and_then(|key| self.sheet_catalogs.get_mut(&key))
    }

    #[must_use]
    pub const fn drawing_sheet_settings(&self) -> &DrawingSheetProjectSettings {
        &self.drawing_sheet_settings
    }

    /// Atomically replace all project drawing-sheet defaults.
    pub fn update_drawing_sheet_settings(
        &mut self,
        expected_revision: u64,
        settings: DrawingSheetProjectSettings,
    ) -> Result<u64, DesignManagementError> {
        self.validate()?;
        require_revision(
            expected_revision,
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        settings.validate()?;
        if self.drawing_sheet_settings == settings {
            return Err(DesignManagementError::NoChanges(
                "drawing sheet project settings",
            ));
        }
        let default_changed = self.drawing_sheet_settings.default_format != settings.default_format;
        let mut candidate = self.clone();
        candidate.drawing_sheet_settings = settings;
        if default_changed {
            let project_default = candidate.drawing_sheet_settings.default_format.clone();
            for catalog in candidate.sheet_catalogs.values_mut() {
                catalog.refresh_inherited_page_formats(&project_default)?;
            }
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        let revision = candidate.revision;
        *self = candidate;
        Ok(revision)
    }

    /// Publish the project default used by sheets that inherit project setup.
    #[cfg(test)]
    pub fn update_drawing_sheet_default(
        &mut self,
        expected_revision: u64,
        mut format: SchematicSheetFormat,
    ) -> Result<u64, DesignManagementError> {
        format.inheritance = DrawingSheetInheritance::ProjectDefault;
        let mut settings = self.drawing_sheet_settings.clone();
        settings.default_format = format;
        self.update_drawing_sheet_settings(expected_revision, settings)
    }

    /// Append immutable project evidence for one committed multi-sheet format
    /// transaction. The receipt revision is the revision this append creates.
    pub fn record_drawing_sheet_transaction(
        &mut self,
        expected_revision: u64,
        receipt: DrawingSheetTransactionReceipt,
    ) -> Result<u64, DesignManagementError> {
        self.validate()?;
        require_revision(
            expected_revision,
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        let committed_revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        if receipt.catalog_revision != committed_revision {
            return Err(DesignManagementError::RevisionConflict {
                domain: "drawing sheet transaction receipt",
                identity: receipt.owner_cell_view_key.clone(),
                expected: committed_revision,
                actual: receipt.catalog_revision,
            });
        }
        receipt.validate()?;
        let sheet_catalog = self
            .sheet_catalog(&receipt.owner_cell_view_key)
            .ok_or_else(|| DesignManagementError::MissingReference {
                domain: "drawing sheet transaction owner",
                identity: receipt.owner_cell_view_key.clone(),
            })?;
        for sheet_id in &receipt.selected_sheet_ids {
            if sheet_catalog.find(*sheet_id).is_none() {
                return Err(DesignManagementError::MissingReference {
                    domain: "drawing sheet transaction selected sheet",
                    identity: sheet_id.to_string(),
                });
            }
        }
        let mut settings = self.drawing_sheet_settings.clone();
        settings.transaction_receipts.push(receipt);
        self.update_drawing_sheet_settings(expected_revision, settings)
    }

    /// Take the project's drawing-sheet settings back from `saved`. Every
    /// drawing keeps its own sheets, of which those that follow the project's
    /// default format follow the one taken back.
    pub fn restore_settings_from(&mut self, saved: &Self) -> Result<(), DesignManagementError> {
        let mut candidate = self.clone();
        candidate.drawing_sheet_settings = saved.drawing_sheet_settings.clone();
        for catalog in candidate.sheet_catalogs.values_mut() {
            catalog
                .refresh_inherited_page_formats(&candidate.drawing_sheet_settings.default_format)?;
        }
        self.publish_restored(candidate)
    }

    /// Take the sheets of one drawing back from `saved`: none, when the
    /// drawing had none.
    pub fn restore_sheets_from(
        &mut self,
        cell_view_key: &str,
        saved: &Self,
    ) -> Result<(), DesignManagementError> {
        let sheets = saved
            .sheet_catalogs
            .get(&canonical_cell_view_key(cell_view_key)?);
        self.restore_sheets([(cell_view_key, sheets)])
    }

    /// Put the sheets of each drawing in `restored` back, all at once: a
    /// drawing with none loses its own. Every other drawing keeps its sheets,
    /// and those restored that follow the project's default format follow it
    /// as it stands now.
    pub fn restore_sheets<'a>(
        &mut self,
        restored: impl IntoIterator<Item = (&'a str, Option<&'a SheetCatalog>)>,
    ) -> Result<(), DesignManagementError> {
        let mut candidate = self.clone();
        for (key, sheets) in restored {
            let key = canonical_cell_view_key(key)?;
            match sheets {
                Some(sheets) => {
                    let mut sheets = sheets.clone();
                    sheets.refresh_inherited_page_formats(
                        &candidate.drawing_sheet_settings.default_format,
                    )?;
                    candidate.sheet_catalogs.insert(key, sheets);
                }
                None => {
                    candidate.sheet_catalogs.remove(&key);
                }
            }
        }
        self.publish_restored(candidate)
    }

    /// Whether the drawing `cell_view_key` has the sheets `expected`. How
    /// often they were published and which sheet is in view are no part of
    /// them, and one that follows the project's default format is compared
    /// as that default stands now.
    #[must_use]
    pub fn holds_sheets(&self, cell_view_key: &str, expected: Option<&SheetCatalog>) -> bool {
        match (self.sheet_catalog(cell_view_key), expected) {
            (None, None) => true,
            (Some(held), Some(expected)) => {
                let mut expected = expected.clone();
                expected
                    .refresh_inherited_page_formats(&self.drawing_sheet_settings.default_format)
                    .is_ok()
                    && {
                        expected.revision = held.revision;
                        expected.active_sheet_id = held.active_sheet_id;
                        expected == *held
                    }
            }
            _ => false,
        }
    }

    /// Put `candidate`, this catalog with something taken back from a saved
    /// one, in its place as its next revision, when it differs.
    fn publish_restored(&mut self, mut candidate: Self) -> Result<(), DesignManagementError> {
        if candidate == *self {
            return Ok(());
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub fn ensure_sheet_catalog(
        &mut self,
        cell_view_key: &str,
    ) -> Result<&mut SheetCatalog, DesignManagementError> {
        let key = canonical_cell_view_key(cell_view_key)?;
        Ok(self.sheet_catalogs.entry(key).or_default())
    }

    /// Give a schematic with no sheet catalog its first sheet, holding every
    /// object named. A schematic has no catalog until a sheet workflow first
    /// needs one, so loading a project never creates one.
    pub fn bootstrap_for_cell_view(
        &mut self,
        cell_view_key: &str,
        sheet_name: impl Into<String>,
        object_ids: impl IntoIterator<Item = u64>,
    ) -> Result<SheetId, DesignManagementError> {
        let key = canonical_cell_view_key(cell_view_key)?;
        if self.sheet_catalogs.contains_key(&key) {
            return Err(DesignManagementError::AlreadyBootstrapped(key));
        }
        let ids = unique_object_ids(object_ids)?;
        let mut catalog = SheetCatalog::default();
        let id = catalog.create_sheet_with_page_format(
            SheetDefinition {
                name: sheet_name.into(),
            },
            None,
            self.drawing_sheet_settings.default_format.clone(),
        )?;
        if !ids.is_empty() {
            catalog.assign_objects(catalog.revision(), id, ids)?;
        }
        let mut candidate = self.clone();
        candidate.sheet_catalogs.insert(key, catalog);
        candidate.validate()?;
        *self = candidate;
        Ok(id)
    }

    /// Copy all sheet catalogs owned by one cell into a newly copied cell.
    /// Sheet and port identities are regenerated project-wide, while
    /// document-local object numbers remain valid because ownership moves to
    /// the new canonical cell/view key. Sheet-scoped annotation ranges are
    /// cloned onto the new sheet identities.
    pub fn copy_cell_sheet_catalogs(
        &mut self,
        source_library: &str,
        source_cell: &str,
        destination_library: &str,
        destination_cell: &str,
    ) -> Result<DesignManagementCopyReceipt, DesignManagementError> {
        self.copy_sheet_catalogs(
            (source_library, source_cell, None),
            (destination_library, destination_cell, None),
        )
    }

    /// Copy the sheet catalog one view owns into a newly copied view, as
    /// [`Self::copy_cell_sheet_catalogs`] copies a cell's.
    pub fn copy_view_sheet_catalog(
        &mut self,
        (source_library, source_cell, source_view): (&str, &str, &str),
        (destination_library, destination_cell, destination_view): (&str, &str, &str),
    ) -> Result<DesignManagementCopyReceipt, DesignManagementError> {
        self.copy_sheet_catalogs(
            (source_library, source_cell, Some(source_view)),
            (
                destination_library,
                destination_cell,
                Some(destination_view),
            ),
        )
    }

    /// Copy the sheet catalogs a cell owns, or with a view the one that view
    /// owns, onto the destination cell, or that view of it.
    fn copy_sheet_catalogs(
        &mut self,
        (source_library, source_cell, source_view): (&str, &str, Option<&str>),
        (destination_library, destination_cell, destination_view): (&str, &str, Option<&str>),
    ) -> Result<DesignManagementCopyReceipt, DesignManagementError> {
        self.validate()?;
        let source_library = canonical_cell_view_segment("library", source_library)?;
        let source_cell = canonical_cell_view_segment("cell", source_cell)?;
        let source_view = source_view
            .map(|view| canonical_cell_view_segment("view", view))
            .transpose()?;
        let destination_library = canonical_cell_view_segment("library", destination_library)?;
        let destination_cell = canonical_cell_view_segment("cell", destination_cell)?;
        let destination_view = destination_view
            .map(|view| canonical_cell_view_segment("view", view))
            .transpose()?;
        if source_library == destination_library
            && source_cell == destination_cell
            && source_view == destination_view
        {
            return Err(DesignManagementError::NoChanges(
                "design management cell copy",
            ));
        }

        let sources = self
            .sheet_catalogs
            .iter()
            .filter_map(|(key, catalog)| {
                let [key_library, key_cell, key_view] = cell_view_key_segments(key).ok()?;
                (key_library == source_library
                    && key_cell == source_cell
                    && source_view.as_ref().is_none_or(|view| *view == key_view))
                .then(|| {
                    let view = destination_view.as_deref().unwrap_or(key_view);
                    (
                        format!("{destination_library}/{destination_cell}/{view}"),
                        catalog.clone(),
                    )
                })
            })
            .collect::<Vec<_>>();
        if sources.is_empty() {
            return Ok(DesignManagementCopyReceipt {
                catalog_revision: self.revision,
                copied_sheet_catalogs: 0,
                sheet_identity_map: BTreeMap::new(),
                port_identity_map: BTreeMap::new(),
            });
        }
        for (target, _) in &sources {
            if self.sheet_catalogs.contains_key(target) {
                return Err(DesignManagementError::SheetCatalogOwnershipCollision(
                    target.clone(),
                ));
            }
        }

        let mut sheet_identity_map = BTreeMap::new();
        let mut port_identity_map = BTreeMap::new();
        for (_, catalog) in &sources {
            for sheet in &catalog.sheets {
                sheet_identity_map.insert(sheet.id, SheetId::new());
            }
            for port in &catalog.cross_sheet_ports {
                port_identity_map.insert(port.id, CrossSheetPortId::new());
            }
        }

        let mut copied_catalogs = Vec::with_capacity(sources.len());
        for (target, source) in &sources {
            let sheets = source
                .sheets
                .iter()
                .map(|sheet| {
                    let id = sheet_identity_map[&sheet.id];
                    Ok(DesignSheet {
                        id,
                        revision: 1,
                        semantic_digest: digest(
                            "rspice-design-sheet-semantic/v1",
                            &sheet.definition,
                        )?,
                        definition: sheet.definition.clone(),
                        page_format: sheet.page_format.clone(),
                    })
                })
                .collect::<Result<Vec<_>, DesignManagementError>>()?;
            let object_assignments = source
                .object_assignments
                .iter()
                .map(|(&object_id, sheet_id)| (object_id, sheet_identity_map[sheet_id]))
                .collect::<BTreeMap<_, _>>();
            let cross_sheet_ports = source
                .cross_sheet_ports
                .iter()
                .map(|port| {
                    let mut definition = port.definition.clone();
                    definition.first.sheet_id = sheet_identity_map[&definition.first.sheet_id];
                    definition.second.sheet_id = sheet_identity_map[&definition.second.sheet_id];
                    Ok(CrossSheetPortContract {
                        id: port_identity_map[&port.id],
                        revision: 1,
                        semantic_digest: digest(
                            "rspice-cross-sheet-port-semantic/v1",
                            &definition,
                        )?,
                        definition,
                    })
                })
                .collect::<Result<Vec<_>, DesignManagementError>>()?;
            let copied = SheetCatalog {
                schema_version: SHEET_CATALOG_SCHEMA_VERSION,
                revision: 1,
                sheets,
                active_sheet_id: source.active_sheet_id.map(|id| sheet_identity_map[&id]),
                object_assignments,
                cross_sheet_ports,
            };
            copied.validate()?;
            copied_catalogs.push((target.clone(), copied));
        }

        let mut candidate = self.clone();
        for (target, catalog) in copied_catalogs {
            if candidate
                .sheet_catalogs
                .insert(target.clone(), catalog)
                .is_some()
            {
                return Err(DesignManagementError::SheetCatalogOwnershipCollision(
                    target,
                ));
            }
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        let receipt = DesignManagementCopyReceipt {
            catalog_revision: candidate.revision,
            copied_sheet_catalogs: sources.len(),
            sheet_identity_map,
            port_identity_map,
        };
        *self = candidate;
        Ok(receipt)
    }

    /// Atomically remap every owned view of one renamed cell. Stable sheet,
    /// port, object and result identities remain unchanged; only
    /// the canonical owning key changes.
    pub fn rename_cell_sheet_catalogs(
        &mut self,
        library: &str,
        old_cell: &str,
        new_cell: &str,
    ) -> Result<DesignManagementOwnershipReceipt, DesignManagementError> {
        self.move_cell_sheet_catalogs((library, old_cell), (library, new_cell))
    }

    /// Atomically remap every owned view of one cell moved to another
    /// library, under its name there. Stable identities remain unchanged, as
    /// through a rename.
    pub fn move_cell_sheet_catalogs(
        &mut self,
        (old_library, old_cell): (&str, &str),
        (new_library, new_cell): (&str, &str),
    ) -> Result<DesignManagementOwnershipReceipt, DesignManagementError> {
        self.validate()?;
        let old_library = canonical_cell_view_segment("library", old_library)?;
        let new_library = canonical_cell_view_segment("library", new_library)?;
        let old_cell = canonical_cell_view_segment("cell", old_cell)?;
        let new_cell = canonical_cell_view_segment("cell", new_cell)?;
        if (&old_library, &old_cell) == (&new_library, &new_cell) {
            return Err(DesignManagementError::NoChanges(
                "design management cell ownership",
            ));
        }
        let matching = self
            .sheet_catalogs
            .keys()
            .filter_map(|key| {
                let [key_library, key_cell, key_view] = cell_view_key_segments(key).ok()?;
                (key_library == old_library && key_cell == old_cell)
                    .then(|| (key.clone(), format!("{new_library}/{new_cell}/{key_view}")))
            })
            .collect::<Vec<_>>();
        let old_keys = matching
            .iter()
            .map(|(old, _)| old.clone())
            .collect::<HashSet<_>>();
        for (_, target) in &matching {
            if self.sheet_catalogs.contains_key(target) && !old_keys.contains(target) {
                return Err(DesignManagementError::SheetCatalogOwnershipCollision(
                    target.clone(),
                ));
            }
        }
        let mut candidate = self.clone();
        let mut moved = Vec::with_capacity(matching.len());
        for (old, new) in matching {
            let catalog = candidate
                .sheet_catalogs
                .remove(&old)
                .expect("matching ownership was validated");
            moved.push((new, catalog));
        }
        for (new, catalog) in moved {
            if candidate
                .sheet_catalogs
                .insert(new.clone(), catalog)
                .is_some()
            {
                return Err(DesignManagementError::SheetCatalogOwnershipCollision(new));
            }
        }
        if old_keys.is_empty() {
            return Ok(DesignManagementOwnershipReceipt {
                catalog_revision: self.revision,
                affected_sheet_catalogs: 0,
            });
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        let receipt = DesignManagementOwnershipReceipt {
            catalog_revision: candidate.revision,
            affected_sheet_catalogs: old_keys.len(),
        };
        *self = candidate;
        Ok(receipt)
    }

    /// Atomically re-own every sheet catalog held by one renamed library. Stable identities are preserved;
    /// only the library half of each canonical owning key changes.
    pub fn rename_library_sheet_catalogs(
        &mut self,
        old_library: &str,
        new_library: &str,
    ) -> Result<DesignManagementOwnershipReceipt, DesignManagementError> {
        self.validate()?;
        let old_library = canonical_cell_view_segment("library", old_library)?;
        let new_library = canonical_cell_view_segment("library", new_library)?;
        if old_library == new_library {
            return Err(DesignManagementError::NoChanges(
                "design management library ownership",
            ));
        }
        let matching = self
            .sheet_catalogs
            .keys()
            .filter_map(|key| {
                let [key_library, key_cell, key_view] = cell_view_key_segments(key).ok()?;
                (key_library == old_library)
                    .then(|| (key.clone(), format!("{new_library}/{key_cell}/{key_view}")))
            })
            .collect::<Vec<_>>();
        for (_, target) in &matching {
            if self.sheet_catalogs.contains_key(target) {
                return Err(DesignManagementError::SheetCatalogOwnershipCollision(
                    target.clone(),
                ));
            }
        }
        let mut candidate = self.clone();
        let mut moved = Vec::with_capacity(matching.len());
        for (old, new) in &matching {
            let catalog = candidate
                .sheet_catalogs
                .remove(old)
                .expect("matching ownership was validated");
            moved.push((new.clone(), catalog));
        }
        for (new, catalog) in moved {
            if candidate
                .sheet_catalogs
                .insert(new.clone(), catalog)
                .is_some()
            {
                return Err(DesignManagementError::SheetCatalogOwnershipCollision(new));
            }
        }
        if matching.is_empty() {
            return Ok(DesignManagementOwnershipReceipt {
                catalog_revision: self.revision,
                affected_sheet_catalogs: 0,
            });
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        let receipt = DesignManagementOwnershipReceipt {
            catalog_revision: candidate.revision,
            affected_sheet_catalogs: matching.len(),
        };
        *self = candidate;
        Ok(receipt)
    }

    /// Atomically move the sheet catalog owned by one renamed view.
    pub fn rename_view_sheet_catalogs(
        &mut self,
        library: &str,
        cell: &str,
        old_view: &str,
        new_view: &str,
    ) -> Result<DesignManagementOwnershipReceipt, DesignManagementError> {
        self.validate()?;
        let library = canonical_cell_view_segment("library", library)?;
        let cell = canonical_cell_view_segment("cell", cell)?;
        let old_view = canonical_cell_view_segment("view", old_view)?;
        let new_view = canonical_cell_view_segment("view", new_view)?;
        if old_view == new_view {
            return Err(DesignManagementError::NoChanges(
                "design management view ownership",
            ));
        }
        let old_key = format!("{library}/{cell}/{old_view}");
        let new_key = format!("{library}/{cell}/{new_view}");
        if self.sheet_catalogs.contains_key(&new_key) {
            return Err(DesignManagementError::SheetCatalogOwnershipCollision(
                new_key,
            ));
        }
        let mut candidate = self.clone();
        let affected_sheet_catalogs = match candidate.sheet_catalogs.remove(&old_key) {
            Some(catalog) => {
                candidate.sheet_catalogs.insert(new_key, catalog);
                1
            }
            None => 0,
        };
        if affected_sheet_catalogs == 0 {
            return Ok(DesignManagementOwnershipReceipt {
                catalog_revision: self.revision,
                affected_sheet_catalogs: 0,
            });
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        let receipt = DesignManagementOwnershipReceipt {
            catalog_revision: candidate.revision,
            affected_sheet_catalogs,
        };
        *self = candidate;
        Ok(receipt)
    }

    /// Remove the sheet catalog owned by one exact deleted cell/view.
    pub fn remove_sheet_catalog_for_view(
        &mut self,
        cell_view_key: &str,
    ) -> Result<DesignManagementOwnershipReceipt, DesignManagementError> {
        self.validate()?;
        let key = canonical_cell_view_key(cell_view_key)?;
        let mut candidate = self.clone();
        let affected_sheet_catalogs = usize::from(candidate.sheet_catalogs.remove(&key).is_some());
        if affected_sheet_catalogs == 0 {
            return Ok(DesignManagementOwnershipReceipt {
                catalog_revision: self.revision,
                affected_sheet_catalogs: 0,
            });
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        let receipt = DesignManagementOwnershipReceipt {
            catalog_revision: candidate.revision,
            affected_sheet_catalogs,
        };
        *self = candidate;
        Ok(receipt)
    }

    /// Remove every view catalog owned by a deleted cell as one transaction.
    pub fn remove_sheet_catalogs_for_cell(
        &mut self,
        library: &str,
        cell: &str,
    ) -> Result<DesignManagementOwnershipReceipt, DesignManagementError> {
        self.validate()?;
        let library = canonical_cell_view_segment("library", library)?;
        let cell = canonical_cell_view_segment("cell", cell)?;
        let keys = self
            .sheet_catalogs
            .keys()
            .filter(|key| {
                cell_view_key_segments(key).is_ok_and(|[key_library, key_cell, _]| {
                    key_library == library && key_cell == cell
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut candidate = self.clone();
        for key in &keys {
            candidate.sheet_catalogs.remove(key);
        }
        if keys.is_empty() {
            return Ok(DesignManagementOwnershipReceipt {
                catalog_revision: self.revision,
                affected_sheet_catalogs: 0,
            });
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        let receipt = DesignManagementOwnershipReceipt {
            catalog_revision: candidate.revision,
            affected_sheet_catalogs: keys.len(),
        };
        *self = candidate;
        Ok(receipt)
    }

    #[must_use]
    pub fn sheet_for_object_or_active(
        &self,
        cell_view_key: &str,
        object_id: u64,
    ) -> Option<SheetId> {
        let catalog = self.sheet_catalog(cell_view_key)?;
        catalog
            .sheet_for_object(object_id)
            .or(catalog.active_sheet_id)
            .or_else(|| catalog.sheets.first().map(|sheet| sheet.id))
    }

    pub fn publish_reviewed_candidate(
        &mut self,
        expected_revision: u64,
        mut candidate: Self,
    ) -> Result<u64, DesignManagementError> {
        self.validate()?;
        require_revision(
            expected_revision,
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        candidate.validate()?;
        // The electrical semantic digest deliberately excludes drawing-sheet
        // presentation. A reviewed project transaction, however, must still
        // publish presentation-only changes such as defaults and title-block
        // policy. Compare the complete stored aggregate while
        // normalizing only the catalog's transaction revision.
        candidate.revision = self.revision;
        if *self == candidate {
            return Err(DesignManagementError::NoChanges(
                "design management catalog",
            ));
        }
        candidate.revision = next_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        // A reviewed candidate may have used several private revision steps
        // while staging one atomic project publication. A transaction receipt
        // created during that staging must name the single revision actually
        // committed here, not a private candidate revision that will never
        // exist in the live catalog. Historical receipts remain immutable.
        let committed_revision = candidate.revision;
        let staged_receipts = candidate
            .drawing_sheet_settings
            .transaction_receipts
            .iter_mut()
            .filter(|receipt| receipt.catalog_revision > self.revision)
            .collect::<Vec<_>>();
        if staged_receipts.len() > 1 {
            return Err(DesignManagementError::NumericRange(
                "reviewed drawing sheet transaction receipt count",
            ));
        }
        for receipt in staged_receipts {
            receipt.catalog_revision = committed_revision;
        }
        candidate.validate()?;
        let revision = candidate.revision;
        *self = candidate;
        Ok(revision)
    }

    pub fn validate(&self) -> Result<(), DesignManagementError> {
        if self.schema_version != DESIGN_MANAGEMENT_SCHEMA_VERSION {
            return Err(DesignManagementError::UnsupportedSchema {
                domain: "design management catalog",
                actual: self.schema_version,
            });
        }
        require_nonzero_revision(
            self.revision,
            "design management catalog",
            "catalog".to_owned(),
        )?;
        let mut project_sheet_ids = HashSet::new();
        let mut project_port_ids = HashSet::new();
        for (key, catalog) in &self.sheet_catalogs {
            if canonical_cell_view_key(key)? != *key {
                return Err(DesignManagementError::NonCanonicalCellViewKey(key.clone()));
            }
            catalog.validate()?;
            for sheet in &catalog.sheets {
                if !project_sheet_ids.insert(sheet.id) {
                    return Err(DesignManagementError::DuplicateIdentity {
                        domain: "project sheet",
                        identity: sheet.id.to_string(),
                    });
                }
            }
            for port in &catalog.cross_sheet_ports {
                if !project_port_ids.insert(port.id) {
                    return Err(DesignManagementError::DuplicateIdentity {
                        domain: "project cross-sheet port",
                        identity: port.id.to_string(),
                    });
                }
            }
        }
        self.drawing_sheet_settings.validate()?;
        for receipt in &self.drawing_sheet_settings.transaction_receipts {
            if receipt.catalog_revision > self.revision {
                return Err(DesignManagementError::RevisionConflict {
                    domain: "drawing sheet transaction receipt",
                    identity: receipt.owner_cell_view_key.clone(),
                    expected: self.revision,
                    actual: receipt.catalog_revision,
                });
            }
        }
        Ok(())
    }

    pub fn semantic_digest(&self) -> Result<ContentDigest, DesignManagementError> {
        self.validate()?;
        digest(
            "rspice-design-management-catalog-semantic/v1",
            &semantic_material(self)?,
        )
    }

    /// What the catalog holds, without the count of how often each sheet
    /// catalog was published or which sheet is in view.
    ///
    /// Sheet membership is published on every sync that adds or removes an
    /// object, so a cell view that gained an object and lost it again holds
    /// exactly what it held before, at a later sheet-catalog revision. Moving
    /// between sheets is no edit and leaves what the catalog holds as it was.
    /// A comparison of what two catalogs hold, the one undo makes, reads this.
    pub fn content_digest_across_revisions(&self) -> Result<ContentDigest, DesignManagementError> {
        self.validate()?;
        let mut sheet_catalogs = self.sheet_catalogs.clone();
        for catalog in sheet_catalogs.values_mut() {
            catalog.revision = 0;
            catalog.active_sheet_id = None;
        }
        digest(
            "rspice-design-management-catalog-content/v1",
            &DesignManagementSemanticMaterial {
                sheet_catalogs: &sheet_catalogs,
            },
        )
    }
}

#[derive(PartialEq, Eq, Serialize)]
struct DesignManagementSemanticMaterial<'a> {
    sheet_catalogs: &'a BTreeMap<String, SheetCatalog>,
}

fn semantic_material(
    catalog: &DesignManagementCatalog,
) -> Result<DesignManagementSemanticMaterial<'_>, DesignManagementError> {
    catalog.validate()?;
    Ok(DesignManagementSemanticMaterial {
        sheet_catalogs: &catalog.sheet_catalogs,
    })
}

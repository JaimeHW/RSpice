//! The drawing sheet the open cell view is drawn on, resolved from the
//! project's sheet catalog and drawing-sheet settings alone, so the canvas,
//! the sheet's own inspector and the printed sheet read one answer.

use super::Model;
use crate::state::{
    DesignSheet, DrawingSheetTitleFieldId, SchematicSheetFormat, SheetCatalog, SheetId,
};
use crate::workbench::app_state::design_checks::model_design_view;
use rspice_design::schematic::label_side::LabelGround;
use rspice_design::schematic::off_sheet_references::{
    OffSheetPartnerPlace, PartnerReference, off_sheet_partner_places, off_sheet_partner_references,
    placed_partner_references,
};
use rspice_design::schematic::owned::SheetRoom;
use rspice_design_model::design_management::{SheetTextVariables, drawing_sheet_page_label};
use rspice_schematic_editor::view::design_view::DesignView;
use rspice_schematic_editor::view::drawing_sheet::{
    ActiveDrawingSheet, DrawingSheetGeometry, WorldRect, zone_on_format,
};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;
use std::collections::{BTreeMap, HashMap};

impl Model {
    /// The sheet the active cell view's catalog has active, with the format
    /// it prints on; the project's default format where the cell view has no
    /// catalog. Either way the sheet carries the cell's name for its block.
    pub fn active_drawing_sheet(&self) -> ActiveDrawingSheet {
        let key = self.workspace.content.active_schematic_reference().key();
        if let Some(catalog) = self.workspace.content.design_management.sheet_catalog(&key)
            && let Some(sheet) = catalog.active()
        {
            let (page, page_count) = catalog
                .page_number_and_count(sheet.id())
                .unwrap_or((1, u32::try_from(catalog.sheets().len()).unwrap_or(1)));
            let format = self.sheet_print_format(sheet);
            return ActiveDrawingSheet {
                geometry: DrawingSheetGeometry::from_format(&format),
                format,
                design_name: self.workspace.content.active_view.cell.clone(),
                page_label: drawing_sheet_page_label(page, page_count),
                owner_logo: self.owner_logo(),
            };
        }

        let format = self
            .workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .default_format
            .clone();
        ActiveDrawingSheet {
            geometry: DrawingSheetGeometry::from_format(&format),
            format,
            design_name: self.workspace.content.active_view.cell.clone(),
            page_label: drawing_sheet_page_label(1, 1),
            owner_logo: self.owner_logo(),
        }
    }

    /// Where the schematic `reference` is drawn: the drawing area of the
    /// sheet its catalog has active, else of the project's default format,
    /// inside the frame, the zones and the title block's edge.
    pub fn schematic_drawing_area(&self, reference: &crate::state::CellViewRef) -> WorldRect {
        let catalog = (self.workspace.content.design_management).sheet_catalog(&reference.key());
        self.sheet_geometry(catalog.and_then(|catalog| catalog.active()))
            .drawing_area
    }

    /// Where the sheet `sheet` of the schematic `key` names has room for
    /// parts.
    pub(crate) fn sheet_room(&self, key: &str, sheet: Option<SheetId>) -> SheetRoom {
        let catalog = self.workspace.content.design_management.sheet_catalog(key);
        let sheet = catalog.and_then(|catalog| catalog.find(sheet?));
        let geometry = self.sheet_geometry(sheet);
        let bounds = |rect: WorldRect| {
            (
                rect.min_x.ceil() as i32,
                rect.min_y.ceil() as i32,
                rect.max_x.floor() as i32,
                rect.max_y.floor() as i32,
            )
        };
        SheetRoom {
            area: bounds(geometry.drawing_area),
            title_block: geometry.title_block.map(bounds),
        }
    }

    /// The geometry of `sheet`, or of the project's default format.
    fn sheet_geometry(&self, sheet: Option<&DesignSheet>) -> DrawingSheetGeometry {
        let settings = (self.workspace.content.design_management).drawing_sheet_settings();
        let format = sheet.map_or_else(
            || settings.default_format.clone(),
            |sheet| self.sheet_print_format(sheet),
        );
        DrawingSheetGeometry::from_format(&format)
    }

    /// The logo the project gives every title block.
    fn owner_logo(&self) -> Option<crate::state::DrawingSheetOwnerLogo> {
        self.workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .owner_logo
            .clone()
    }

    /// The unit the open view's sheet shows lengths in.
    pub fn active_sheet_display_unit(&self) -> crate::state::DrawingSheetDisplayUnit {
        let key = self.workspace.content.active_schematic_reference().key();
        let design_management = &self.workspace.content.design_management;
        match design_management
            .sheet_catalog(&key)
            .and_then(|catalog| catalog.active())
        {
            Some(sheet) => self.sheet_print_format(sheet).display_unit,
            None => {
                design_management
                    .drawing_sheet_settings()
                    .default_format
                    .display_unit
            }
        }
    }

    /// The format `sheet` prints on: its own, or the project's default with
    /// the sheet's own title values where it inherits the default.
    pub(super) fn sheet_print_format(&self, sheet: &DesignSheet) -> SchematicSheetFormat {
        match sheet.page_format().inheritance {
            crate::state::DrawingSheetInheritance::ProjectDefault => self
                .workspace
                .content
                .design_management
                .drawing_sheet_settings()
                .default_format
                .with_target_sheet_title_fields(sheet.page_format()),
            crate::state::DrawingSheetInheritance::Explicit
            | crate::state::DrawingSheetInheritance::UserDefault => sheet.page_format().clone(),
        }
    }

    /// What each off-sheet connector on the active sheet letters by its
    /// flag: the page and zone of every connector of the same name on another
    /// sheet, such as `p2 B3, p4 A1`, so a reader can find where the signal
    /// goes. A page whose format draws no zones gives its number alone. A
    /// connector with no partner on another sheet letters nothing, and
    /// neither does a drawing of one sheet.
    pub fn off_sheet_partner_references(&self) -> HashMap<u64, String> {
        self.partner_references_on(self.open_sheets())
    }

    fn partner_references_on(&self, sheets: Option<&SheetCatalog>) -> HashMap<u64, String> {
        self.with_partner_zones(sheets, |labels, catalog, sheet, zone_at| {
            off_sheet_partner_references(labels, catalog, sheet, zone_at)
        })
        .unwrap_or_default()
    }

    /// Where each connector of the active sheet letters its
    /// [reference](Self::off_sheet_partner_references), clear of all the
    /// sheet draws with `symbols`; absent for one with no room for it.
    pub fn placed_partner_references(
        &self,
        symbols: &SchematicSymbolContext,
    ) -> HashMap<u64, PartnerReference> {
        self.partner_references_placed_on(self.open_sheets(), symbols)
    }

    /// [`Self::placed_partner_references`] for the active sheet of `sheets`,
    /// the open drawing's.
    pub fn partner_references_placed_on(
        &self,
        sheets: Option<&SheetCatalog>,
        symbols: &SchematicSymbolContext,
    ) -> HashMap<u64, PartnerReference> {
        let references = self.partner_references_on(sheets);
        if references.is_empty() {
            return HashMap::new();
        }
        let view = DesignView {
            sheet_catalog: sheets,
            ..model_design_view(self)
        };
        let visible = view.visibility_test();
        placed_partner_references(
            LabelGround::of(view.document, &|id| !visible(id)),
            references,
            |part| symbols.resolved_symbol(part),
        )
    }

    /// The places [`Self::off_sheet_partner_references`] letters for each
    /// off-sheet connector on the active sheet, in the order it letters
    /// them, each with the first partner standing there.
    pub fn off_sheet_partner_places(&self) -> HashMap<u64, Vec<OffSheetPartnerPlace>> {
        self.with_partner_zones(self.open_sheets(), |labels, catalog, sheet, zone_at| {
            off_sheet_partner_places(labels, catalog, sheet, zone_at)
        })
        .unwrap_or_default()
    }

    /// The open drawing's sheets.
    fn open_sheets(&self) -> Option<&SheetCatalog> {
        let key = self.workspace.content.active_schematic_reference().key();
        self.workspace.content.design_management.sheet_catalog(&key)
    }

    /// `find` over the open drawing's connectors, `sheets` and the active
    /// one, and the zone a point stands in on each sheet's format; `None`
    /// for a drawing without sheets.
    fn with_partner_zones<T>(
        &self,
        sheets: Option<&SheetCatalog>,
        find: impl FnOnce(
            &[crate::state::NetLabel],
            &crate::state::SheetCatalog,
            SheetId,
            &mut dyn FnMut(SheetId, crate::state::Point) -> Option<String>,
        ) -> T,
    ) -> Option<T> {
        let catalog = sheets?;
        let active = catalog.active_sheet_id()?;
        let mut formats: HashMap<SheetId, Option<SchematicSheetFormat>> = HashMap::new();
        Some(find(
            &self.schematic.document().net_labels,
            catalog,
            active,
            &mut |sheet, point| {
                formats
                    .entry(sheet)
                    .or_insert_with(|| {
                        catalog
                            .find(sheet)
                            .map(|sheet| self.sheet_print_format(sheet))
                    })
                    .as_ref()
                    .and_then(|format| zone_on_format(format, point))
            },
        ))
    }

    /// Whether the open view's sheet is one an editor may change: a writable
    /// schematic or testbench.
    pub fn drawing_sheet_writable(&self) -> bool {
        !self.schematic_edit_read_only()
            && matches!(
                self.workspace.content.active_view_type(),
                Some(crate::state::ViewType::Schematic | crate::state::ViewType::Testbench)
            )
    }

    /// Every title-block field `sheet` letters, with the value the project
    /// supplies where the sheet types none of its own.
    pub fn title_block_fields(
        &self,
        sheet: &ActiveDrawingSheet,
    ) -> Vec<crate::state::ResolvedDrawingSheetTitleField> {
        crate::state::resolve_drawing_sheet_title_fields(
            &sheet.format,
            &self.title_authority_values(sheet),
        )
    }

    /// What the open sheet's text letters by name: its title-block values,
    /// as its block letters them.
    pub fn sheet_text_variables(&self) -> SheetTextVariables {
        let sheet = self.active_drawing_sheet();
        SheetTextVariables::new(&sheet.format, &self.title_authority_values(&sheet))
    }

    fn title_authority_values(
        &self,
        sheet: &ActiveDrawingSheet,
    ) -> BTreeMap<DrawingSheetTitleFieldId, String> {
        DrawingSheetTitleFieldId::ALL
            .into_iter()
            .map(|id| (id, self.title_field_value(id, sheet)))
            .collect()
    }

    fn title_field_value(
        &self,
        field: DrawingSheetTitleFieldId,
        sheet: &ActiveDrawingSheet,
    ) -> String {
        match field {
            DrawingSheetTitleFieldId::Project => self.workspace.content.project.name().to_owned(),
            DrawingSheetTitleFieldId::CellView => {
                self.workspace.content.active_view.display_path().to_owned()
            }
            DrawingSheetTitleFieldId::SheetTitle => sheet.design_name.clone(),
            DrawingSheetTitleFieldId::Page => sheet.page_label.clone(),
            DrawingSheetTitleFieldId::Revision => self
                .workspace
                .content
                .design_management
                .drawing_sheet_settings()
                .document_control
                .revision_index()
                .to_owned(),
            DrawingSheetTitleFieldId::PaperSize => {
                sheet.format.authored_size.paper_size().to_owned()
            }
            DrawingSheetTitleFieldId::Date => self
                .workspace
                .content
                .design_management
                .drawing_sheet_settings()
                .document_control
                .revision_date_utc
                .clone(),
            // The project's own values, and its names for the people who
            // sign, which a sheet's own names stand in for.
            DrawingSheetTitleFieldId::Organization
            | DrawingSheetTitleFieldId::DocumentId
            | DrawingSheetTitleFieldId::DrawnBy
            | DrawingSheetTitleFieldId::ApprovedBy => self
                .workspace
                .content
                .design_management
                .drawing_sheet_settings()
                .title_block_field_values
                .get(&field)
                .cloned()
                .unwrap_or_default(),
            DrawingSheetTitleFieldId::DocumentType => String::new(),
        }
    }
}

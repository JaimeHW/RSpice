//! The edit vocabulary: every change a visualization document can be asked to make.
//!
//! An edit names what it adds, changes, or removes and nothing about how it is
//! applied, so the whole set of legal document mutations is readable in one
//! place. Removal is a tombstone rather than a deletion, which is what lets a
//! document's history stay complete after an entity is taken off a page.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub entity: EntityRef,
    pub deleted_at_revision: ObjectRevision,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewAxis {
    pub pane_id: PaneId,
    #[serde(deserialize_with = "deserialize_label_string")]
    pub label: String,
    pub orientation: AxisOrientation,
    pub scale: AxisScale,
    #[serde(deserialize_with = "deserialize_unit_string")]
    pub unit: Option<String>,
    pub range: Option<AxisRange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewTrace {
    pub pane_id: PaneId,
    pub binding: DatasetBinding,
    #[serde(deserialize_with = "deserialize_key_string")]
    pub signal_key: String,
    #[serde(deserialize_with = "deserialize_key_string")]
    pub coordinate_key: String,
    #[serde(default)]
    pub row_predicates: Vec<QueryCoordinate>,
    pub x_axis_id: AxisId,
    pub y_axis_id: AxisId,
    #[serde(deserialize_with = "deserialize_label_string")]
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPage {
    #[serde(deserialize_with = "deserialize_label_string")]
    pub title: String,
    pub layout: PageLayout,
    #[serde(deserialize_with = "deserialize_key_string")]
    pub template_id: String,
    pub update_policy: PageUpdatePolicy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewPane {
    pub page_id: PageId,
    #[serde(deserialize_with = "deserialize_label_string")]
    pub title: String,
    pub kind: PaneKind,
    #[serde(deserialize_with = "deserialize_key_string")]
    pub viewer_id: String,
    pub binding: Option<PaneDataBinding>,
    pub placement: PanePlacement,
    /// The signals the pane plots to begin with, by name, when it is bound
    /// to a run: a run reference holds no list of its run's signals, so the
    /// host names them. A pane bound to a table plots every signal it holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plotted: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewPagePane {
    #[serde(deserialize_with = "deserialize_label_string")]
    pub title: String,
    pub kind: PaneKind,
    #[serde(deserialize_with = "deserialize_key_string")]
    pub viewer_id: String,
    pub binding: Option<PaneDataBinding>,
    /// The signals the pane plots to begin with, by name, when it is bound
    /// to a run: a run reference holds no list of its run's signals, so the
    /// host names them. A pane bound to a table plots every signal it holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plotted: Vec<String>,
}

/// One analysis a re-pointed document reads, and the analysis of the new run
/// that stands in for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisRepoint {
    pub previous: AnalysisInstanceId,
    pub next: AnalysisInstanceId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DocumentEdit {
    SetTracking(ResultDocumentTracking),
    SetPresentation(VisualizationPresentationPolicy),
    AttachDataset(SourceDataset),
    /// Add one exact analysis projection to an already attached immutable
    /// run. Projections may share a run-level [`DatasetBinding`], but their
    /// rows remain disjoint through the stable `analysis-id` coordinate.
    MergeDatasetProjection(SourceDataset),
    /// Attach a newer immutable source snapshot and move presentation
    /// entities that currently consume `previous` to it. The prior snapshot
    /// remains attached so comparison receipts and review evidence stay
    /// reproducible.
    RetargetTrackedDataset {
        previous: DatasetBinding,
        next: SourceDataset,
        analysis_id: AnalysisInstanceId,
    },
    /// Embed the referenced run's own record so the document stands alone.
    ArchiveDataset {
        binding: DatasetBinding,
        archive: RunArchive,
    },
    /// Read another retained run with the same signals in place of one the
    /// document references, mapping each analysis the document reads onto
    /// one of the new run's.
    RepointDataset {
        previous: DatasetBinding,
        next: SourceDataset,
        analyses: Vec<AnalysisRepoint>,
    },
    AddPage {
        title: String,
    },
    AddComposedPage(NewPage),
    /// Read `next`, a newer run, in place of the run each pane reads the
    /// same analysis of: a view following its plan. A trace whose signal
    /// `next` lacks stays, marked missing; a pane whose analysis `next` does
    /// not solve stays on its run. The document holds `next` even when no
    /// pane moves onto it, so a pane added later in the edit can read it.
    FollowRun {
        next: SourceDataset,
    },
    AddPane {
        page_id: PageId,
        title: String,
        kind: PaneKind,
    },
    AddBoundPane(NewPane),
    /// Add a bound pane with its axes and no traces: a view pane, which
    /// plots only the signals the reader plots.
    AddViewPane(NewPane),
    /// Plot or take off any number of signals of the analysis a pane draws,
    /// as one edit: one tick, or a whole group ticked at once. Plotting shows
    /// each signal's trace, or adds one where the pane has none; taking off
    /// hides every trace of each.
    /// Traces made away from the document for one pane that reads a run,
    /// as [`super::PlotPreparation::prepare`] made them: shown, as
    /// `SetSignalsPlotted` makes them. Made in this process only, never
    /// read from or written to a file.
    #[serde(skip)]
    PlotPrepared(super::PreparedPlot),
    SetSignalsPlotted {
        pane_id: PaneId,
        signals: Vec<String>,
        plotted: bool,
    },
    /// Close or reopen a pane's strip; what it plots stays.
    SetPaneHidden {
        pane_id: PaneId,
        hidden: bool,
    },
    /// Replace the strips a pane's waveform stack is arranged into, top to
    /// bottom; an empty list gives each unit a strip of its own again.
    SetPaneStrips {
        pane_id: PaneId,
        strips: Vec<Strip>,
    },
    /// Maximize a pane's strip over the others, or give the others back.
    SetPaneMaximized {
        pane_id: PaneId,
        maximized: bool,
    },
    /// Keep that the data browser shows a pane's analysis, and no other's.
    ShowPaneAnalysis {
        pane_id: PaneId,
    },
    AddPaneOnNewPage {
        page: NewPage,
        pane: NewPagePane,
    },
    SetPageComposition {
        page_id: PageId,
        layout: PageLayout,
        template_id: String,
        update_policy: PageUpdatePolicy,
    },
    SetPaneSource {
        pane_id: PaneId,
        viewer_id: String,
        binding: Option<PaneDataBinding>,
    },
    SetPaneFamilyPresentation {
        pane_id: PaneId,
        policy: Option<FamilyPresentationPolicy>,
    },
    PlacePane {
        pane_id: PaneId,
        page_id: PageId,
        placement: PanePlacement,
    },
    /// Assign a pane to a named report page, creating the page when needed,
    /// and update that page's composition policy as one atomic edit.
    AssignPaneToReportPage {
        pane_id: PaneId,
        page_title: String,
        template_id: String,
        update_policy: PageUpdatePolicy,
    },
    /// Replace one page's complete pane order while retaining stable pane IDs.
    ReorderPagePanes {
        page_id: PageId,
        pane_ids: Vec<PaneId>,
    },
    AddAxis(NewAxis),
    AddTrace(NewTrace),
    AddCursor {
        pane_id: PaneId,
        axis_id: AxisId,
        position: TypedValue,
        label: String,
    },
    AddMarker {
        pane_id: PaneId,
        trace_id: TraceId,
        coordinate: TypedValue,
        label: String,
    },
    AddTypedMarker {
        pane_id: PaneId,
        trace_id: TraceId,
        coordinate: TypedValue,
        label: String,
        kind: PlotMarkerKind,
        scope: PlotMarkerScope,
        source_specification: Option<String>,
    },
    AddMeasurement {
        pane_id: PaneId,
        trace_ids: Vec<TraceId>,
        kind: MeasurementKind,
        label: String,
    },
    /// A measurement the reader authored: an expression reduced to one
    /// number over the pane's result. It names the run's signals itself,
    /// analog or digital, as `.MEASURE` and the calculator do, so it never
    /// depends on what the pane plots.
    AddScalarMeasurement {
        pane_id: PaneId,
        #[serde(deserialize_with = "deserialize_source_text_string")]
        expression: String,
        #[serde(default)]
        window: MeasurementWindow,
    },
    /// A measurement read once per member of the family the pane shows,
    /// reporting the statistic `family` names. Like a scalar one, it names
    /// its signals in its expression.
    AddFamilyMeasurement {
        pane_id: PaneId,
        #[serde(deserialize_with = "deserialize_source_text_string")]
        expression: String,
        #[serde(default)]
        window: MeasurementWindow,
        family: FamilyMeasure,
    },
    /// Change what an authored measurement reads, and over what window.
    SetMeasurement {
        measurement_id: MeasurementId,
        #[serde(deserialize_with = "deserialize_source_text_string")]
        expression: String,
        window: MeasurementWindow,
    },
    /// Move one measurement to `index` in the document's order, which the
    /// Measurements table lists them in.
    MoveMeasurement {
        measurement_id: MeasurementId,
        index: usize,
    },
    AddAnnotation {
        pane_id: PaneId,
        anchor: AnnotationAnchor,
        text: String,
    },
    AddLinkGroup {
        label: String,
        kind: LinkKind,
        members: Vec<EntityRef>,
    },
    Rename {
        entity: EntityRef,
        value: String,
    },
    SetAxisRange {
        axis_id: AxisId,
        range: Option<AxisRange>,
    },
    /// Draw an axis on another scale: a time or a sweep on a logarithmic
    /// axis, a frequency on a linear one.
    SetAxisScale {
        axis_id: AxisId,
        scale: AxisScale,
    },
    SetTraceVisibility {
        trace_id: TraceId,
        visible: bool,
    },
    /// Draw one trace in the colour the reader chose, or, with `None`, in
    /// its signal's own colour again.
    SetTraceColor {
        trace_id: TraceId,
        color: Option<TraceColor>,
    },
    /// Draw one trace in the width, dash, symbol and joining the reader
    /// chose; the default style draws it as its palette place does again.
    SetTraceStyle {
        trace_id: TraceId,
        style: TraceStyle,
    },
    /// Set how the waveform stack draws one trace: its lane kind, a bus's
    /// radix, and whether a bus shows its member lanes.
    SetTraceLane {
        trace_id: TraceId,
        lane: TraceLane,
    },
    /// Group logic lanes of one pane into a bus, replacing the pane's bus of
    /// the same name when there is one.
    DefineUserBus(UserBus),
    /// Ungroup one pane's user bus. Its member lanes stay.
    RemoveUserBus {
        pane_id: PaneId,
        #[serde(deserialize_with = "deserialize_label_string")]
        name: String,
    },
    /// Plot a calculator expression on a pane, replacing the pane's
    /// expression of the same text (which is how its unit or visibility
    /// changes).
    AddExpressionTrace(ExpressionTrace),
    /// Take one expression off a pane.
    RemoveExpressionTrace {
        pane_id: PaneId,
        #[serde(deserialize_with = "deserialize_source_text_string")]
        text: String,
    },
    /// Replace the plots of one pane's axes against a signal or an
    /// expression, in the order they are drawn. Every plot names the pane;
    /// an empty list takes them all away.
    SetXyPlots {
        pane_id: PaneId,
        plots: Vec<XyPlot>,
    },
    /// Replace the order one pane draws its event lanes in. An empty order
    /// forgets the pane's recorded order.
    SetEventLaneOrder(EventLaneOrder),
    /// Pin `sheet`'s readout on a pane at `x`, or with `None` take the pin
    /// away.
    SetReadoutPin {
        pane_id: PaneId,
        sheet: crate::result_presentation::ResultViewer,
        x: Option<f64>,
    },
    /// Keep what the reader left `sheet` showing on a pane, or with `None`
    /// forget it.
    SetSheetSetting {
        pane_id: PaneId,
        sheet: crate::result_presentation::ResultViewer,
        setting: Option<super::SheetSettingValue>,
    },
    /// Set how a pane's spectrum sheet transforms and measures its signal,
    /// or with `None` put back the sheet's defaults.
    SetSpectrumSettings {
        pane_id: PaneId,
        settings: Option<crate::fft::settings::SpectrumSettings>,
    },
    /// Set how a pane's coefficient spectrum sheet draws its lines, or with
    /// `None` put back the sheet's defaults.
    SetCoefficientSettings {
        pane_id: PaneId,
        settings: Option<crate::harmonic_spectrum::settings::CoefficientSettings>,
    },
    MoveCursor {
        cursor_id: CursorId,
        position: TypedValue,
    },
    MoveMarker {
        marker_id: MarkerId,
        coordinate: TypedValue,
    },
    SetMarker {
        marker_id: MarkerId,
        coordinate: TypedValue,
        label: String,
        kind: PlotMarkerKind,
        scope: PlotMarkerScope,
        source_specification: Option<String>,
    },
    SetAnnotation {
        annotation_id: AnnotationId,
        anchor: AnnotationAnchor,
        text: String,
    },
    SetLinkMembers {
        link_group_id: LinkGroupId,
        members: Vec<EntityRef>,
    },
    /// Remove every marker in the document or in one pane as one atomic edit.
    ClearMarkers {
        pane_id: Option<PaneId>,
    },
    Remove(EntityRef),
    RecordComparison(ComparisonReceipt),
}

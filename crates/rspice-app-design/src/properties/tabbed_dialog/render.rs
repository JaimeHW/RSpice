//! Component property services and dialog lifecycle adapter.

use super::state::{ComponentPropertyContext, TabbedPropertyDialogState};
use crate::properties::PropertyEditorSchema;
use crate::quantity::{QuantityPresentationPolicy, UiNumberLocale};
use crate::simulation::stimulus_realize::PreviewTiming;
use crate::state::{Component, ComponentType, PropertyValue};
use egui::Ui;
use rspice_app_state::workbench::app_state::parts_index::Catalog;
use rspice_app_workbench::workbench::app::dialogs::choose_model::ChooseModelState;
use rspice_design::properties::field_edit::{NumberInput, part_with_fields};
use rspice_schematic_editor::component_properties::{
    ComponentPropertyDialogResult, ComponentPropertyDialogView, ComponentPropertyDraft,
    ComponentPropertyServices, PropertyBrowseRequest, render_component_property_dialog,
};

pub fn render_tabbed_property_dialog(
    ctx: &egui::Context,
    state: &mut TabbedPropertyDialogState,
    context: &ComponentPropertyContext,
    stimulus_library: &crate::state::StimulusLibrary,
    registry: &PropertyEditorSchema,
    parts_index: &std::sync::Arc<Catalog>,
    model_library_manager: &crate::state::ModelLibraryManager,
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
    significant_digits: usize,
    read_only: bool,
) -> ComponentPropertyDialogResult {
    if !state.open {
        return ComponentPropertyDialogResult::None;
    }
    let Some(kind) = state.draft.component_type else {
        state.close();
        return ComponentPropertyDialogResult::Cancelled;
    };
    let Some(sheet) = registry.get_modeled(kind, context.model_is_subcircuit) else {
        state.close();
        return ComponentPropertyDialogResult::Cancelled;
    };
    let view = ComponentPropertyDialogView {
        component_name: state.component_name.as_deref(),
        context: &context.editor,
        sheet,
        advisories: &state.source_advisories,
        session_error: state.session_error.clone(),
        notice: state.browse_error.clone(),
        choose_model_open: state.choose_model.open,
        show_source_preview: crate::simulation::stimulus_realize::is_independent_source(kind),
        quantity_policy,
        number_locale,
        model_reads: state.model_reads,
        read_only,
    };
    let mut services = ComponentDialogServices {
        reference: state.component_name.as_deref(),
        choose_model: &mut state.choose_model,
        browse_error: &mut state.browse_error,
        preview: ComponentPreview {
            baseline: state.component_baseline.as_ref(),
            component_id: state.component_id,
            kind,
            data_root: state.data_root.as_deref(),
            timing: state.preview_timing,
            variables: &state.preview_variables,
            occurrence: &state.preview_occurrence,
            stimulus_library,
            registry,
            input: NumberInput {
                policy: quantity_policy,
                locale: number_locale,
            },
            significant_digits,
        },
    };
    let result = render_component_property_dialog(ctx, &mut state.draft, view, &mut services);
    if result == ComponentPropertyDialogResult::Cancelled {
        state.close();
    } else if let Some(function) = state.draft.take_function_request() {
        change_function(state, registry, function);
    }
    render_choose_model(ctx, state, parts_index, model_library_manager);
    result
}

/// Carry the draft onto the source function `target`, as the Function row
/// asks: the form becomes the new function's, starting from what the part
/// holds as that function (as it was opened, when it is its own; a fresh
/// part's defaults, with its own name, otherwise), and
/// every value of the draft the new function takes by name carries over as
/// an edit, the values the inspector's Function row carries. The part itself
/// changes only when the draft is applied.
fn change_function(
    state: &mut TabbedPropertyDialogState,
    registry: &PropertyEditorSchema,
    target: ComponentType,
) {
    let (Some(sheet), Some(part)) = (registry.get(target), state.component_baseline.as_ref())
    else {
        return;
    };
    if state.draft.component_type == Some(target) {
        return;
    }
    let original = if part.kind == target {
        part.clone()
    } else {
        let mut fresh = part.clone();
        fresh.kind = target;
        fresh.value = target.default_value().to_owned();
        fresh.params.clear();
        fresh.symbol_variant = None;
        fresh
    };
    let original =
        crate::properties::property_bridge::collect_properties_from_component(&original, registry);
    let carried = state
        .draft
        .values
        .iter()
        .filter_map(|(name, value)| {
            let definition = sheet.get(name);
            if definition.is_none() && name != "name" {
                return None;
            }
            // A choice carries only where the new function offers it.
            match (
                value,
                definition.map(|definition| &definition.default_value),
            ) {
                (
                    PropertyValue::Enum { selected, .. },
                    Some(PropertyValue::Enum { options, .. }),
                ) => options.contains(selected).then(|| {
                    (
                        name.clone(),
                        PropertyValue::enumeration(selected.clone(), options.clone()),
                    )
                }),
                _ => Some((name.clone(), value.clone())),
            }
        })
        .collect::<Vec<_>>();
    state.draft.change_kind(target, sheet, original, &carried);
}

struct ComponentPreview<'a> {
    baseline: Option<&'a Component>,
    component_id: Option<u64>,
    kind: ComponentType,
    data_root: Option<&'a std::path::Path>,
    timing: PreviewTiming,
    /// The active test's variables, which a field holding one is read with.
    variables: &'a crate::simulation::stimulus_realize::PreviewVariables,
    /// The project's stimuli, which a follower's draft is read against.
    stimulus_library: &'a crate::state::StimulusLibrary,
    /// The occurrence of the cell being edited, which names the instance the
    /// run draws a noise train for.
    occurrence: &'a crate::state::InstancePath,
    registry: &'a PropertyEditorSchema,
    /// How the reader writes numbers.
    input: NumberInput,
    /// The reader's significant digits, which the values a preview was drawn
    /// with are spelled in.
    significant_digits: usize,
}

struct ComponentDialogServices<'a> {
    /// The instance's designator when the editor was opened.
    reference: Option<&'a str>,
    choose_model: &'a mut ChooseModelState,
    browse_error: &'a mut Option<String>,
    preview: ComponentPreview<'a>,
}

impl ComponentPropertyServices for ComponentDialogServices<'_> {
    fn browse(&mut self, request: PropertyBrowseRequest<'_>, draft: &mut ComponentPropertyDraft) {
        match request {
            PropertyBrowseRequest::DataFile(property) => {
                match choose_data_file(self.preview.baseline, self.preview.data_root) {
                    Ok(Some(reference)) => {
                        draft.set_value(property, PropertyValue::String(reference));
                        *self.browse_error = None;
                    }
                    Ok(None) => {}
                    Err(error) => *self.browse_error = Some(error),
                }
            }
            PropertyBrowseRequest::Model => {
                open_choose_model(self.choose_model, self.reference, draft);
            }
        }
    }
    fn preview_source(&mut self, ui: &mut Ui, draft: &ComponentPropertyDraft) {
        source_preview_card(ui, draft, &self.preview);
    }
}

/// Open Choose model… for the instance `draft` edits, as the editor's
/// Choose… beside a model's name does: speaking to the designator the draft
/// holds, so a rename typed first is the name it speaks to.
fn open_choose_model(
    choose_model: &mut ChooseModelState,
    reference: Option<&str>,
    draft: &ComponentPropertyDraft,
) {
    let Some(kind) = draft.component_type else {
        return;
    };
    let text = |name: &str| {
        draft
            .get_value(name)
            .map(PropertyValue::display_string)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let reference = text("name")
        .or_else(|| reference.map(str::to_owned))
        .unwrap_or_else(|| rspice_schematic_editor::primitive_name(kind).to_owned());
    choose_model.open_for(&reference, kind, text("model"), text("model_library"));
    // The drawn size as the draft holds it, which selects the bin of a
    // binned family.
    let dimension = |name: &str| {
        let value = draft.get_value(name)?;
        value.as_number().or_else(|| {
            crate::workbench::app::dialogs::selection::shared_properties::drawn_size(
                &value.display_string(),
            )
        })
    };
    choose_model.sized(vec![
        rspice_app_workbench::workbench::app::dialogs::choose_model::PartSize {
            part: reference,
            length: dimension("l"),
            width: dimension("w"),
        },
    ]);
}

/// The engine's own evaluation of this source, over the plan's transient.
///
/// Nothing here interprets a waveform. The draft becomes a component, the
/// component becomes a card, the card becomes a `SourceSpec` through the
/// engine's parser, and the curve is the transient evaluator stepped over the
/// stop time — so every substitution the engine makes for an omitted field is
/// visible here exactly as it will be in the run, which is what the dialog's
/// own sampler could not promise.
///
/// The curve alone: it is drawn inside the editor's Stimulus section, which
/// owns the band, the frame and the margin around it. It used to carry its own
/// band, titled `Transient stimulus preview` with the status `engine
/// evaluator`, above a plot whose caption already read `Engine-evaluated
/// waveform` — three statements of one fact, and a second banded block for
/// what is one subject with the library record under it.
///
/// The drawing itself belongs to [`crate::properties::source_preview`], which
/// the stimulus link dialog paints through as well: that dialog shows the card
/// a definition would leave on this instance, and a second painter is how two
/// surfaces come to disagree about the same curve.
fn source_preview_card(
    ui: &mut Ui,
    draft: &ComponentPropertyDraft,
    preview: &ComponentPreview<'_>,
) {
    let timing = preview.timing;
    let component = preview_component(draft, preview);
    let unit = component
        .as_ref()
        .map_or("V", crate::simulation::placed_sources::source_unit);
    let spec = component
        .ok_or_else(|| "This editor has no instance to evaluate.".to_owned())
        .and_then(|component| {
            crate::properties::source_preview::preview_spec(
                &component,
                crate::simulation::table_route::project_source_data(
                    preview.data_root,
                    preview.stimulus_library,
                ),
                preview.variables,
            )
            .map(|source| source.under(preview.occurrence))
        });
    let curves = crate::properties::source_preview::source_curves(&[spec], timing);
    crate::properties::source_preview::paint_preview_card(
        ui,
        &curves,
        timing,
        unit,
        preview.significant_digits,
    );
}

/// The instance as the draft currently describes it.
///
/// Built from what the editor's fields hold rather than from the baseline, so
/// the curve follows the field being typed into; typed into the part as a
/// commit types it, and settled against the stimulus a follower follows, so it
/// is the same component a commit would write: a follower whose drive the
/// draft has not changed still reads its stimulus, and one whose drive it has
/// changed is previewed as the local copy it would become.
fn preview_component(
    draft: &ComponentPropertyDraft,
    preview: &ComponentPreview<'_>,
) -> Option<Component> {
    let baseline = preview.baseline.cloned().or_else(|| {
        preview
            .component_id
            .map(|id| crate::state::Component::new(id, preview.kind, crate::state::Point::origin()))
    })?;
    let mut component = part_with_fields(
        &draft.edited_from(&baseline),
        preview.registry.get(preview.kind),
        &draft.edits(),
        preview.input,
    )
    .ok()?;
    preview.stimulus_library.settle_edit(&mut component);
    Some(component)
}

/// What a part's data file holds, which is what its picker offers first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachedFile {
    Waveform,
    Touchstone,
}

#[cfg(not(target_arch = "wasm32"))]
impl AttachedFile {
    fn filter(self) -> (&'static str, Vec<String>) {
        match self {
            Self::Waveform => ("Waveform data", vec!["csv".to_owned(), "wav".to_owned()]),
            Self::Touchstone => (
                "Touchstone data",
                (1..=99)
                    .map(|ports| format!("s{ports}p"))
                    .chain(["ts".to_owned()])
                    .collect(),
            ),
        }
    }
}

/// Ask for the data file `component` reads and return the reference to store
/// for it: network data for an S-parameter block, a waveform for any other
/// part. The project whose folder is `data_root` keeps a copy. `Ok(None)`
/// means that the picker was dismissed.
pub(crate) fn choose_data_file(
    component: Option<&Component>,
    data_root: Option<&std::path::Path>,
) -> Result<Option<String>, String> {
    let network = component
        .and_then(|component| component.library_cell.as_ref())
        .is_some_and(|binding| binding.is_builtin_nport());
    let kind = if network {
        AttachedFile::Touchstone
    } else {
        AttachedFile::Waveform
    };
    attach_data_file(kind, data_root)
}

/// Folder inside a project that attached data is copied into.
const PROJECT_DATA_DIR: &str = "data";

/// Ask for a data file and return the reference to store for it.
///
/// A saved project takes a copy: the file is brought inside the project folder
/// and referenced relative to it, so the design keeps working when the folder is
/// moved, zipped, or handed to someone else — the same bargain every EDA tool
/// strikes, paying one duplicated file for a reference that cannot dangle. An
/// unsaved project has nowhere to copy to, so its reference stays absolute and
/// becomes relative the first time the project is saved somewhere.
///
/// `Ok(None)` means the picker was dismissed.
///
/// The Stimulus Library's imports land by the same rule through
/// [`keep_data_file`].
#[cfg(not(target_arch = "wasm32"))]
fn attach_data_file(
    kind: AttachedFile,
    data_root: Option<&std::path::Path>,
) -> Result<Option<String>, String> {
    let (label, extensions) = kind.filter();
    let extensions = extensions.iter().map(String::as_str).collect::<Vec<_>>();
    let Some(source) = crate::io::native_window::FileDialog::new()
        .add_filter(label, &extensions)
        .add_filter("All files", &["*"])
        .pick_file()
    else {
        return Ok(None);
    };

    let Some(root) = data_root else {
        return Ok(Some(source.to_string_lossy().into_owned()));
    };
    // Already inside the project: reference it where it lies rather than
    // making a second copy of a file the project already owns.
    if let Ok(relative) = source.strip_prefix(root) {
        return Ok(Some(relative.to_string_lossy().replace('\\', "/")));
    }

    let name = source
        .file_name()
        .ok_or_else(|| "The selected path has no file name".to_owned())?;
    let directory = root.join(PROJECT_DATA_DIR);
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("Cannot create '{}': {error}", directory.display()))?;

    let destination = data_file_destination(&directory, &source, std::path::Path::new(name));
    if !destination.exists() {
        std::fs::copy(&source, &destination)
            .map_err(|error| format!("Cannot copy '{}': {error}", source.display()))?;
    }
    Ok(Some(format!(
        "{PROJECT_DATA_DIR}/{}",
        destination.file_name().unwrap_or(name).to_string_lossy()
    )))
}

/// Where a copy of `source` belongs in `directory`.
///
/// A slot already holding the identical file is returned as-is, so attaching
/// the same waveform to a second source does not carry in a second copy of it.
/// A slot holding a *different* file of the same name yields to the first free
/// numbered variant, so two unrelated `wave.csv` both survive.
#[cfg(not(target_arch = "wasm32"))]
fn data_file_destination(
    directory: &std::path::Path,
    source: &std::path::Path,
    name: &std::path::Path,
) -> std::path::PathBuf {
    copy_names(name)
        .map(|file| directory.join(file))
        .find(|place| !place.exists() || files_have_equal_contents(source, place))
        .expect("the numbered names never run out")
}

/// The names a copy of the file `name` may take, in order: its own, then its
/// own with a number before the extension. Only what follows the last dot is
/// the extension, so `BFP420_2.0V_2.5mA.s2p` keeps every dot of its name.
#[cfg(not(target_arch = "wasm32"))]
fn copy_names(name: &std::path::Path) -> impl Iterator<Item = String> {
    let stem = (name.file_stem().unwrap_or(name.as_os_str()))
        .to_string_lossy()
        .into_owned();
    let extension = name.extension().map_or_else(String::new, |extension| {
        format!(".{}", extension.to_string_lossy())
    });
    (1_u32..).map(move |copy| match copy {
        1 => format!("{stem}{extension}"),
        _ => format!("{stem}-{copy}{extension}"),
    })
}

/// Whether two files hold the same bytes. An unreadable file is reported as
/// different, which costs a redundant copy rather than a silently wrong reuse.
#[cfg(not(target_arch = "wasm32"))]
fn files_have_equal_contents(left: &std::path::Path, right: &std::path::Path) -> bool {
    let (Ok(left_meta), Ok(right_meta)) = (std::fs::metadata(left), std::fs::metadata(right))
    else {
        return false;
    };
    if left_meta.len() != right_meta.len() {
        return false;
    }
    match (std::fs::read(left), std::fs::read(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Keep an imported file's bytes in the project, and return the reference a
/// line names them by.
///
/// They go into the project's data folder under the file's own name, or the
/// first free numbered variant of it, or onto a file there already holding
/// the same bytes, as [`attach_data_file`] places a picked file. An unsaved
/// project has no folder, so the reference is the file's name alone and the
/// stimulus's stored copy is what previews and runs read.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn keep_data_file(
    data_root: Option<&std::path::Path>,
    name: &str,
    bytes: &[u8],
) -> Result<String, String> {
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.trim_matches('.').is_empty())
        .unwrap_or("data");
    let Some(root) = data_root else {
        return Ok(name.to_owned());
    };
    let directory = root.join(PROJECT_DATA_DIR);
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("cannot create '{}': {error}", directory.display()))?;
    for file in copy_names(std::path::Path::new(name)) {
        let destination = directory.join(&file);
        match std::fs::read(&destination) {
            Ok(held) if held == bytes => return Ok(format!("{PROJECT_DATA_DIR}/{file}")),
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::write(&destination, bytes).map_err(|error| {
                    format!("cannot write '{}': {error}", destination.display())
                })?;
                return Ok(format!("{PROJECT_DATA_DIR}/{file}"));
            }
            Err(error) => return Err(format!("cannot read '{}': {error}", destination.display())),
        }
    }
    unreachable!("the numbered names never run out")
}

/// The browser keeps no project folder: the file is named alone, and the
/// stimulus's stored copy is what is read.
#[cfg(target_arch = "wasm32")]
pub(crate) fn keep_data_file(
    _data_root: Option<&std::path::Path>,
    name: &str,
    _bytes: &[u8],
) -> Result<String, String> {
    Ok(name.rsplit(['/', '\\']).next().unwrap_or(name).to_owned())
}

/// The browser reads no file a line names, so a source there reads a data
/// file only through a stimulus that stores it.
#[cfg(target_arch = "wasm32")]
fn attach_data_file(
    kind: AttachedFile,
    _data_root: Option<&std::path::Path>,
) -> Result<Option<String>, String> {
    Err(match kind {
        AttachedFile::Waveform => {
            "In the browser, import the file into a stimulus in the Stimulus Library, then make \
             this source follow it."
        }
        AttachedFile::Touchstone => {
            "In the browser, add the file to the project with Add model file\u{2026} in Models, \
             then type its name here."
        }
    }
    .to_owned())
}

fn render_choose_model(
    ctx: &egui::Context,
    state: &mut TabbedPropertyDialogState,
    parts_index: &std::sync::Arc<Catalog>,
    model_library_manager: &crate::state::ModelLibraryManager,
) {
    use rspice_app_workbench::workbench::app::dialogs::choose_model::{
        ChooseModelResult, render_choose_model,
    };
    match render_choose_model(
        ctx,
        &mut state.choose_model,
        parts_index,
        model_library_manager,
    ) {
        ChooseModelResult::Chosen { library, model } => state.take_model(library, model),
        ChooseModelResult::ChosenInFolder { key } => state.copy_in = Some(key),
        ChooseModelResult::AddModelFile => state.add_model_file = true,
        ChooseModelResult::Cancelled | ChooseModelResult::None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::properties::ComponentPropertySession;
    use crate::simulation::stimulus_realize;
    use crate::state::{Component, ComponentType, Point};

    fn editor(kind: ComponentType) -> (TabbedPropertyDialogState, PropertyEditorSchema) {
        let registry = PropertyEditorSchema::new();
        let mut component = Component::new(4, kind, Point::origin());
        component.name = format!("{}4", kind.spice_prefix());
        let values = crate::properties::property_bridge::collect_properties_from_component(
            &component, &registry,
        );
        let sheet = registry.get(kind).expect("sheet").clone();
        let mut state = TabbedPropertyDialogState::default();
        state.open_for_component(
            4,
            component.name.clone(),
            kind,
            &sheet,
            values,
            ComponentPropertySession::detached(component).with_preview_timing(
                stimulus_realize::PreviewTiming {
                    tstep: 1e-9,
                    tstop: 4e-6,
                    from_analysis: true,
                    ..stimulus_realize::PreviewTiming::default()
                },
            ),
        );
        (state, registry)
    }

    static NO_STIMULI: std::sync::LazyLock<crate::state::StimulusLibrary> =
        std::sync::LazyLock::new(crate::state::StimulusLibrary::default);

    fn preview<'a>(
        state: &'a TabbedPropertyDialogState,
        kind: ComponentType,
        registry: &'a PropertyEditorSchema,
    ) -> ComponentPreview<'a> {
        ComponentPreview {
            baseline: state.component_baseline.as_ref(),
            component_id: state.component_id,
            kind,
            data_root: state.data_root.as_deref(),
            timing: state.preview_timing,
            variables: &state.preview_variables,
            occurrence: &state.preview_occurrence,
            stimulus_library: &NO_STIMULI,
            registry,
            input: NumberInput::default(),
            significant_digits: 4,
        }
    }

    fn trace_of(
        state: &TabbedPropertyDialogState,
        kind: ComponentType,
        registry: &PropertyEditorSchema,
    ) -> stimulus_realize::WaveformTrace {
        let component =
            preview_component(&state.draft, &preview(state, kind, registry)).expect("a component");
        // Through the shared painter's own evaluation, so a test cannot agree
        // with a sampling the card does not use.
        crate::properties::source_preview::source_curve(
            &component,
            state.preview_timing,
            crate::simulation::table_route::fixture_source_data(),
            &state.preview_variables,
        )
        .curves
        .remove(0)
        .expect("curve")
    }

    /// The draft is what the curve follows, and it reaches the engine through
    /// the same bridge a commit writes through.
    #[test]
    fn the_preview_follows_the_draft_rather_than_the_baseline() {
        let (mut state, registry) = editor(ComponentType::VoltageSourceSin);
        let before = trace_of(&state, ComponentType::VoltageSourceSin, &registry);
        state.draft.set_value("va", PropertyValue::number(9.0));
        let after = trace_of(&state, ComponentType::VoltageSourceSin, &registry);

        let peak =
            |trace: &stimulus_realize::WaveformTrace| trace.readouts().expect("readouts").maximum;
        // The sampling grid need not land exactly on a crest, so the amplitude
        // is read to within one sample of the sine's own curvature.
        assert!(peak(&after) > peak(&before) * 2.0, "{before:?} {after:?}");
        assert!((peak(&after) - 9.0).abs() < 1e-2, "{after:?}");
    }

    /// The card is read back through the netlist grammar, so a field the dialog
    /// holds as text is read the way the deck reads it. The old sampler parsed
    /// `1ms` itself and fell through to its own 2 µs default when it could not.
    #[test]
    fn the_preview_reads_a_period_authored_with_its_unit() {
        let (mut typed, registry) = editor(ComponentType::VoltageSourcePulse);
        typed
            .draft
            .set_value("per", PropertyValue::String("1ms".to_owned()));
        let (mut numeric, _) = editor(ComponentType::VoltageSourcePulse);
        numeric.draft.set_value("per", PropertyValue::number(1e-3));

        assert_eq!(
            trace_of(&typed, ComponentType::VoltageSourcePulse, &registry),
            trace_of(&numeric, ComponentType::VoltageSourcePulse, &registry)
        );
    }

    /// The pin the hand-rolled sampler could not hold: a noise source is not a
    /// waveform the spec can be asked for, so the card says so instead of
    /// drawing a plausible-looking realization nobody will ever simulate.
    #[test]
    fn a_noise_source_draws_a_realisation_rather_than_a_flat_line() {
        let (state, registry) = editor(ComponentType::CurrentSourceNoise);
        let stimulus_realize::WaveformTrace::Curve(samples) =
            trace_of(&state, ComponentType::CurrentSourceNoise, &registry)
        else {
            panic!("a short draw is a curve");
        };
        let first = samples.first().expect("samples").1;
        assert!(
            samples.iter().any(|(_, value)| *value != first),
            "a drawn train is not a flat line: {samples:?}"
        );
    }

    /// A data file keeps its name with every dot in it, and another file of
    /// the same name takes the next number; one already there is used again.
    /// A picked file and an imported one are named alike.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_data_file_with_dots_in_its_name_keeps_it_whole() {
        let folder = std::env::temp_dir().join(format!("rspice-data-names-{}", std::process::id()));
        std::fs::create_dir_all(folder.join(PROJECT_DATA_DIR)).expect("a folder");
        let picked = folder.join("BFP420_VCE_2.0V_IC_2.5mA.s2p");
        std::fs::write(&picked, b"second").expect("the picked file");
        let name = std::path::Path::new(picked.file_name().expect("a name"));
        let kept = |bytes: &[u8]| {
            keep_data_file(Some(&folder), &name.to_string_lossy(), bytes).expect("kept")
        };
        let data = folder.join(PROJECT_DATA_DIR);
        let place = || data_file_destination(&data, &picked, name);

        assert_eq!(place(), data.join(name));
        assert_eq!(kept(b"first"), "data/BFP420_VCE_2.0V_IC_2.5mA.s2p");
        assert_eq!(place(), data.join("BFP420_VCE_2.0V_IC_2.5mA-2.s2p"));
        assert_eq!(kept(b"second"), "data/BFP420_VCE_2.0V_IC_2.5mA-2.s2p");
        assert_eq!(place(), data.join("BFP420_VCE_2.0V_IC_2.5mA-2.s2p"));
        assert_eq!(kept(b"first"), "data/BFP420_VCE_2.0V_IC_2.5mA.s2p");
        std::fs::remove_dir_all(&folder).expect("the folder goes");
    }
}

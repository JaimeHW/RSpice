//! What a person sees of a saved version before they open it: the first sheet
//! of the design, or the beginning of its text, and which results it has.

use std::collections::{BTreeMap, HashMap};

use egui::{Color32, ColorImage};
use rspice_design::deck::{DeckSource, ProjectDeck};
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design::schematic::owned::Schematic;
use rspice_design_model::cell_view::CellViewRef;
use rspice_project::ProjectFile;
use rspice_publication::format::{Drawing, Ink};
use rspice_results::store_reader::{kept_segment_name, reading_segments_from};
use rspice_schematic_editor::view::drawing_sheet::decode_owner_logo;
use rspice_ui_kit::palette::INSTRUMENT_DARK;
use rspice_ui_kit::theme;
use serde::{Deserialize, Serialize};

use crate::drawing::{self, SheetOf, Sources};
use crate::picture::{self, Look};
use crate::results::listed;

/// The largest picture, in points.
pub const LARGEST: [f32; 2] = [428.0, 268.0];
/// A picture is sharp on a screen of up to so many pixels in a point.
pub const PIXELS_PER_POINT: f32 = 2.0;
/// The most points a grid step takes: a circuit of three parts is not drawn
/// larger than an editor shows it.
const WIDEST_STEP: f64 = 14.0;
/// The lines of a text, and the letters of each line, that are kept. It is a
/// little more than the area shows.
const LINES: usize = 40;
const LETTERS: usize = 100;

/// The sheet as the dark editor shows it.
const LOOK: Look = Look {
    ground: GROUND,
    colour,
    thinnest: |ink| {
        f64::from(PIXELS_PER_POINT)
            * match ink {
                Ink::Bus => 2.0,
                _ => 1.0,
            }
    },
    smallest_letters: 3.5 * PIXELS_PER_POINT as f64,
};

/// The colour that the picture is drawn on.
pub const GROUND: Color32 = INSTRUMENT_DARK.canvas_bg;

fn colour(ink: Ink) -> Color32 {
    let editor = &INSTRUMENT_DARK;
    match ink {
        Ink::Wire | Ink::Bus | Ink::Junction => editor.wire,
        Ink::Symbol | Ink::Pin => editor.symbol,
        Ink::PartName | Ink::Directive => editor.text,
        Ink::PartValue | Ink::Comment => editor.text_dim,
        Ink::NetName => editor.net_label,
        Ink::PinName => theme::mix(editor.canvas_bg, editor.symbol, 0.75),
        Ink::Frame => editor.text_faint,
    }
}

/// What is shown of one version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preview {
    pub shows: Shows,
    /// What Results calls the results in it, each name once.
    pub results: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shows {
    Sheet {
        /// How many sheets the project has.
        sheets: usize,
        /// The first one, as a PNG.
        #[serde(skip)]
        picture: Vec<u8>,
    },
    /// A project without a schematic.
    Text {
        language: TextLanguage,
        /// How many files in this language the project has.
        files: usize,
        /// The first lines of the first one.
        start: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextLanguage {
    Netlist,
    Verilog,
}

/// The project in the file `bytes`. Its results are known by name, and no
/// file with them is opened.
pub fn project_in(bytes: &[u8]) -> Result<ProjectFile, String> {
    let read = || serde_json::from_slice(bytes).map_err(|error| error.to_string());
    reading_segments_from(Vec::new(), read)
}

impl Preview {
    /// The preview of `project`, and `None` when there is nothing to show.
    /// `text_of` reads a netlist that is a file of its own, and `has_results`
    /// says whether a file with results belongs to the version.
    pub async fn of(
        mut project: ProjectFile,
        text_of: impl AsyncFn(&ProjectDeck) -> Option<String>,
        has_results: impl Fn(&str) -> bool,
    ) -> Result<Option<Self>, String> {
        let shows = match first_sheet(&project)? {
            Some((drawing, sheets)) => Shows::Sheet {
                sheets,
                picture: draw(&drawing)?,
            },
            None => match first_text(&project, text_of).await {
                Some(text) => text,
                None => return Ok(None),
            },
        };
        Ok(Some(Self {
            shows,
            results: results(&mut project, has_results),
        }))
    }

    /// The preview as one file: a line of JSON, and the picture behind it.
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let mut bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        if let Shows::Sheet { picture, .. } = &self.shows {
            bytes.extend_from_slice(picture);
        }
        Ok(bytes)
    }

    /// The preview in the file `bytes`.
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let end = bytes.iter().position(|byte| *byte == b'\n')?;
        let mut preview: Self = serde_json::from_slice(&bytes[..end]).ok()?;
        if let Shows::Sheet { picture, .. } = &mut preview.shows {
            picture.extend_from_slice(&bytes[end + 1..]);
        }
        Some(preview)
    }

    /// The pixels of the picture, and then of the same at a half and at a
    /// quarter of its size: one that is shrunk while it is drawn loses lines.
    /// Nothing for a text and for a damaged picture.
    pub fn pixels(&self) -> Vec<ColorImage> {
        let Shows::Sheet { picture, .. } = &self.shows else {
            return Vec::new();
        };
        let Ok(whole) = decode_owner_logo(picture) else {
            return Vec::new();
        };
        let half = halved(&whole);
        let quarter = halved(&half);
        vec![whole, half, quarter]
    }
}

/// `picture` at half its size, each pixel the mean of four.
fn halved(picture: &ColorImage) -> ColorImage {
    let [width, height] = picture.size.map(|side| (side / 2).max(1));
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0_u16; 4];
            for (down, across) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let row = (2 * y + down).min(picture.size[1] - 1);
                let column = (2 * x + across).min(picture.size[0] - 1);
                let pixel = picture.pixels[row * picture.size[0] + column];
                for (sum, part) in sum.iter_mut().zip(pixel.to_array()) {
                    *sum += u16::from(part);
                }
            }
            let [red, green, blue, alpha] = sum.map(|sum| ((sum + 2) / 4) as u8);
            pixels.push(Color32::from_rgba_premultiplied(red, green, blue, alpha));
        }
    }
    ColorImage::new([width, height], pixels)
}

/// The first sheet with something on it, and how many sheets the project has.
/// The design starts at its top drawing. When that is empty, another drawing
/// of the project stands for it.
fn first_sheet(project: &ProjectFile) -> Result<Option<(Drawing, usize)>, String> {
    let content = &project.workspace;
    let is_own = |reference: &CellViewRef| {
        (project.libraries.references()).all(|library| library.name != reference.library)
    };
    let drawings: BTreeMap<&String, (CellViewRef, &Schematic)> = (content.schematic_buffers.iter())
        .filter(|(_, drawing)| !drawing::is_empty(drawing.document()))
        .filter_map(|(key, drawing)| Some((key, (CellViewRef::from_key(key)?, drawing))))
        .filter(|(_, (reference, _))| is_own(reference))
        .collect();
    let pages = |key: &str| {
        let catalog = content.design_management.sheet_catalog(key);
        let pages = catalog.map(|catalog| catalog.sheets()).unwrap_or_default();
        pages.iter().map(|page| page.id()).collect::<Vec<_>>()
    };
    let sheets = (drawings.keys()).map(|key| pages(key).len().max(1)).sum();
    let top = content
        .simulation_root_under(&content.configuration_sets)
        .key();
    let sources = Sources {
        content,
        catalog: project.libraries.catalog(),
        labels: SchematicParameterLabelVisibility::default(),
    };
    let mut in_order: Vec<_> = drawings.iter().collect();
    in_order.sort_by_key(|(key, _)| !key.eq_ignore_ascii_case(&top));
    for (key, (reference, drawing)) in in_order {
        let mut pages: Vec<_> = pages(key).into_iter().map(Some).collect();
        if pages.is_empty() {
            pages.push(None);
        }
        for page in pages {
            let sheet = SheetOf {
                reference,
                page,
                name: &reference.cell,
                nets: &[],
                opens: HashMap::new(),
            };
            let drawn = drawing::draw_sheet(&sources, drawing, sheet);
            if let Some(drawn) = drawn.map_err(|error| error.to_string())? {
                return Ok(Some((drawn.drawing, sheets)));
            }
        }
    }
    Ok(None)
}

/// The drawing as a PNG that ends where the drawing ends.
fn draw(sheet: &Drawing) -> Result<Vec<u8>, String> {
    let pixels = f64::from(PIXELS_PER_POINT);
    // Half of the widest line, and the letters that are wider than most.
    let rim = 3.0 * pixels;
    let room = LARGEST.map(|side| f64::from(side) * pixels - 2.0 * rim);
    let scale = picture::scale_to_fit(sheet, room, WIDEST_STEP * pixels);
    let [_, _, width, height] = sheet.bounds;
    // A quarter of the size has whole pixels too.
    let size = [width, height].map(|side| {
        let pixels = (f64::from(side) * scale + 2.0 * rim).ceil() as u32;
        pixels.next_multiple_of(4)
    });
    picture::draw(sheet, size, scale, &LOOK)
}

/// The beginning of the first netlist, or else of the first Verilog source,
/// that has something in it.
async fn first_text(
    project: &ProjectFile,
    text_of: impl AsyncFn(&ProjectDeck) -> Option<String>,
) -> Option<Shows> {
    let content = &project.workspace;
    for deck in &content.decks {
        let start = match &deck.source {
            DeckSource::Stored(stored) => beginning(stored.text.as_str()),
            DeckSource::File { .. } => text_of(deck).await.as_deref().and_then(beginning),
        };
        if let Some(start) = start {
            return Some(Shows::Text {
                language: TextLanguage::Netlist,
                files: content.decks.len(),
                start,
            });
        }
    }
    let bundles = || content.project_sources.iter_bundles();
    let mut roots: Vec<_> = bundles().map(|bundle| bundle.root()).collect();
    roots.sort_by_key(|root| root.logical_path());
    Some(Shows::Text {
        language: TextLanguage::Verilog,
        files: bundles().map(|bundle| 1 + bundle.files().len()).sum(),
        start: roots.iter().find_map(|root| beginning(root.content()))?,
    })
}

/// The first lines of `text`. `None` when nothing is in it.
fn beginning(text: &str) -> Option<String> {
    let lines = text.trim_end().lines().take(LINES);
    let lines: Vec<String> = lines
        .map(|line| {
            let line = line.replace('\t', "    ");
            let letters = line.chars().filter(|letter| !letter.is_control());
            letters.take(LETTERS).collect()
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The names of the results that can be looked at in the version, in the order
/// of the runs, the newest first.
fn results(project: &mut ProjectFile, is_there: impl Fn(&str) -> bool) -> Vec<String> {
    let runs = std::mem::take(&mut project.simulation_results.runs);
    let mut names = Vec::new();
    for analysis in runs.into_iter().flat_map(|run| run.analyses) {
        let is_whole = analysis.success
            && (analysis.stored_segments().iter())
                .all(|segment| is_there(&kept_segment_name(&segment.digest)));
        let Some(analysis) = is_whole.then(|| analysis.into_analysis().ok()).flatten() else {
            continue;
        };
        let name = listed::label(&analysis, true);
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use rspice_app_state::state::{AnalysisResult, AnalysisType, SchematicState, SimulationRun};
    use rspice_app_state::workbench::examples::load_example;
    use rspice_formats::project_results::ProjectSimulationRun;
    use rspice_project::{ProjectLibraries, ProjectWorkspace};

    use super::*;

    fn of(project: &ProjectFile) -> Option<Preview> {
        let made = Preview::of(project.clone(), async |_| None, |_| true);
        match pin!(made).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(made) => made.unwrap(),
            Poll::Pending => panic!("nothing has to be waited for"),
        }
    }

    /// A Save sends the preview again only when the version looks different,
    /// so what is the same has the same bytes.
    #[test]
    fn a_drawing_has_one_preview() {
        let mut workspace = ProjectWorkspace::default();
        let top = workspace.project.top_reference().key();
        let empty = ProjectFile::new(workspace.clone(), ProjectLibraries::default());
        assert_eq!(of(&empty), None);

        let mut drawn = SchematicState::default();
        load_example("RC Lowpass Filter", &mut drawn);
        let sheet = Schematic::from_document(drawn.document().clone());
        workspace.schematic_buffers.insert(top, sheet);
        let mut project = ProjectFile::new(workspace, ProjectLibraries::default());
        let mut run = SimulationRun::new(1);
        for (id, (kind, label)) in [
            (AnalysisType::Transient, "Start-up"),
            (AnalysisType::Transient, "Start-up"),
            (AnalysisType::Ac, "AC"),
        ]
        .into_iter()
        .enumerate()
        {
            (run.analyses).push(AnalysisResult::new(id as u64, kind, label));
        }
        let failed = AnalysisResult::failed(9, AnalysisType::Noise, "Output", "It failed.");
        run.analyses.push(failed);
        let run = ProjectSimulationRun::from(&run);
        project.simulation_results.runs.push(run);

        let preview = of(&project).unwrap();
        assert_eq!(preview.results, ["Start-up", "AC Analysis"]);
        assert!(matches!(preview.shows, Shows::Sheet { sheets: 1, .. }));
        let bytes = preview.to_bytes().unwrap();
        assert_eq!(of(&project).unwrap().to_bytes().unwrap(), bytes);
        let read = Preview::read(&bytes).unwrap();
        assert_eq!(read, preview);
        let sizes: Vec<_> = read.pixels().iter().map(|picture| picture.size).collect();
        let [width, height] = sizes[0];
        assert!(width > 200 && width <= 856, "{width}");
        assert!(height > 100 && height <= 536, "{height}");
        assert_eq!(sizes[1..], [2, 4].map(|part| [width / part, height / part]));
    }
}

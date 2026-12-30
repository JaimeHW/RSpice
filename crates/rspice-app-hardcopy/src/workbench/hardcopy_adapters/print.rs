//! Native-printer and browser-print handoff adapters.
//!
//! Rendering stays in `workbench::hardcopy_render`; this module owns the
//! irreversible platform boundary. A successful native result means that the
//! Windows spooler accepted the complete GDI job, or on macOS and Linux that
//! CUPS accepted the complete job (`cups`). Browser and desktop handoffs have
//! distinct receipt types and claim only that their respective platform
//! accepted the print-ready document. None claims that a print dialog opened
//! or that paper was produced.

// Non-Windows builds retain the shared native-print contracts so persisted
// setup and receipt data have one schema across targets. Their direct-spool
// adapters are intentionally unreachable there.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use std::collections::BTreeSet;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest as _, Sha256};

use crate::product::ContentDigest;
use rspice_hardcopy::render::RenderedHardcopyPublication;
use rspice_hardcopy::render::{HardcopyRenderError, PrinterPage, PrinterPages, PrinterRows};
use rspice_hardcopy_contract::{
    CancellationPhase, DuplexMode, HardcopyFailureCode, HardcopyOutcome, HardcopyPlan,
    OutputFormat, PaperSize, PrinterJobSettings, PrinterMediaSource, PrinterRasterGeometry,
    RenderTarget, ResolvedOrientation,
};

#[cfg(any(target_os = "macos", target_os = "linux", test))]
mod cups;
mod messages;
use messages::{duplex_mode_text, platform_unavailable_text};

const CAPABILITY_SCHEMA_VERSION: u32 = 1;
const MAX_PLATFORM_PRINTERS: usize = 4_096;
const MAX_CAPABILITIES_PER_DEVICE: usize = 4_096;
const MAX_PLATFORM_TEXT_BYTES: usize = 4_096;
const MAX_RECEIPT_MESSAGE_BYTES: usize = 2_048;
const PAPER_DIMENSION_TOLERANCE_UM: u64 = 100;
#[cfg(not(target_arch = "wasm32"))]
const DESKTOP_HANDOFF_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
#[cfg(not(target_arch = "wasm32"))]
const DESKTOP_HANDOFF_ROOT: &str = "rspice-print-handoffs";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HardcopyPlatformUnavailableReason {
    NativePrintingIsWindowsOnly,
    BrowserPrintingRequiresWebAssembly,
    DesktopPrintHandoffRequiresMacOsOrLinux,
    BrowserWindowApiUnavailable,
    BrowserBlobApiUnavailable,
}

/// Compile-time truth about whether the current target has a native printer
/// backend. Callers use this to remove or disable native-only controls instead
/// of presenting a path that can never succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePrintPlatformSupport {
    Available,
    // This variant is part of the cross-target capability contract even
    // though a Windows build can only construct `Available`.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    Unavailable(HardcopyPlatformUnavailableReason),
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[must_use]
pub const fn native_print_platform_support() -> NativePrintPlatformSupport {
    NativePrintPlatformSupport::Available
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
#[must_use]
pub const fn native_print_platform_support() -> NativePrintPlatformSupport {
    NativePrintPlatformSupport::Unavailable(
        HardcopyPlatformUnavailableReason::NativePrintingIsWindowsOnly,
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrinterPaperCapability {
    platform_id: i16,
    display_name: String,
    portrait_width_um: u64,
    portrait_height_um: u64,
    /// The strip along each edge the printer cannot print on this paper,
    /// held upright, where the queue states it; `None` where it does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unprintable_um: Option<PaperEdges>,
}

/// A width along each edge of an upright sheet, in micrometres.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperEdges {
    pub left: u64,
    pub top: u64,
    pub right: u64,
    pub bottom: u64,
}

impl PrinterPaperCapability {
    pub fn try_new(
        platform_id: i16,
        display_name: impl Into<String>,
        width_um: u64,
        height_um: u64,
    ) -> Result<Self, HardcopyPrintError> {
        let display_name = checked_text("paper name", display_name.into())?;
        if platform_id <= 0 || width_um == 0 || height_um == 0 {
            return Err(HardcopyPrintError::InvalidCapabilitySnapshot(
                "it lists a paper without a size".to_owned(),
            ));
        }
        let (portrait_width_um, portrait_height_um) = if width_um <= height_um {
            (width_um, height_um)
        } else {
            (height_um, width_um)
        };
        Ok(Self {
            platform_id,
            display_name,
            portrait_width_um,
            portrait_height_um,
            unprintable_um: None,
        })
    }

    /// This paper with the strip the printer cannot print along each edge,
    /// as the queue states it; refused when nothing printable would remain.
    pub fn with_unprintable_edges(mut self, edges: PaperEdges) -> Result<Self, HardcopyPrintError> {
        if edges.left.saturating_add(edges.right) >= self.portrait_width_um
            || edges.top.saturating_add(edges.bottom) >= self.portrait_height_um
        {
            return Err(HardcopyPrintError::InvalidCapabilitySnapshot(
                "it lists a paper it cannot print on".to_owned(),
            ));
        }
        self.unprintable_um = Some(edges);
        Ok(self)
    }

    /// The strip along each edge the printer cannot print on this paper,
    /// upright, or `None` where the queue does not state one.
    #[must_use]
    pub const fn unprintable_edges_um(&self) -> Option<PaperEdges> {
        self.unprintable_um
    }

    #[must_use]
    pub const fn platform_id(&self) -> i16 {
        self.platform_id
    }

    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    #[must_use]
    pub const fn portrait_dimensions_um(&self) -> (u64, u64) {
        (self.portrait_width_um, self.portrait_height_um)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrinterTrayCapability {
    platform_id: i16,
    display_name: String,
}

impl PrinterTrayCapability {
    pub fn try_new(
        platform_id: i16,
        display_name: impl Into<String>,
    ) -> Result<Self, HardcopyPrintError> {
        if platform_id <= 0 {
            return Err(HardcopyPrintError::InvalidCapabilitySnapshot(
                "it lists a tray without a number".to_owned(),
            ));
        }
        Ok(Self {
            platform_id,
            display_name: checked_text("tray name", display_name.into())?,
        })
    }

    #[must_use]
    pub const fn platform_id(&self) -> i16 {
        self.platform_id
    }

    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.display_name
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PrinterResolutionCapability {
    horizontal_dpi: u16,
    vertical_dpi: u16,
}

impl PrinterResolutionCapability {
    pub fn try_new(horizontal_dpi: u16, vertical_dpi: u16) -> Result<Self, HardcopyPrintError> {
        if !(72..=9_600).contains(&horizontal_dpi) || !(72..=9_600).contains(&vertical_dpi) {
            return Err(HardcopyPrintError::InvalidCapabilitySnapshot(format!(
                "it lists a resolution of {horizontal_dpi} by {vertical_dpi} DPI, outside 72 to 9600 DPI"
            )));
        }
        Ok(Self {
            horizontal_dpi,
            vertical_dpi,
        })
    }

    #[must_use]
    pub const fn horizontal_dpi(self) -> u16 {
        self.horizontal_dpi
    }

    #[must_use]
    pub const fn vertical_dpi(self) -> u16 {
        self.vertical_dpi
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrinterCapabilityDescriptor {
    pub device_id: String,
    pub display_name: String,
    pub driver_name: String,
    pub port_name: String,
    pub driver_spec_version: u16,
    pub driver_version: u16,
    pub papers: Vec<PrinterPaperCapability>,
    pub trays: Vec<PrinterTrayCapability>,
    pub resolutions: Vec<PrinterResolutionCapability>,
    pub duplex_modes: Vec<DuplexMode>,
    pub maximum_copies: u16,
    pub supports_collation: bool,
    pub supports_color: bool,
}

/// Immutable, canonicalized printer capability snapshot. The digest excludes
/// transient queue status and binds everything that can affect plan execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrinterCapabilitySnapshot {
    schema_version: u32,
    device_id: String,
    display_name: String,
    driver_name: String,
    port_name: String,
    driver_spec_version: u16,
    driver_version: u16,
    papers: Vec<PrinterPaperCapability>,
    trays: Vec<PrinterTrayCapability>,
    resolutions: Vec<PrinterResolutionCapability>,
    duplex_modes: Vec<DuplexMode>,
    maximum_copies: u16,
    supports_collation: bool,
    supports_color: bool,
    content_digest: ContentDigest,
}

#[derive(Deserialize)]
struct PersistedPrinterCapabilitySnapshot {
    schema_version: u32,
    device_id: String,
    display_name: String,
    driver_name: String,
    port_name: String,
    driver_spec_version: u16,
    driver_version: u16,
    papers: Vec<PrinterPaperCapability>,
    trays: Vec<PrinterTrayCapability>,
    resolutions: Vec<PrinterResolutionCapability>,
    duplex_modes: Vec<DuplexMode>,
    maximum_copies: u16,
    supports_collation: bool,
    supports_color: bool,
    content_digest: ContentDigest,
}

impl<'de> Deserialize<'de> for PrinterCapabilitySnapshot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let persisted = PersistedPrinterCapabilitySnapshot::deserialize(deserializer)?;
        if persisted.schema_version != CAPABILITY_SCHEMA_VERSION {
            return Err(serde::de::Error::custom(format!(
                "unsupported printer capability schema version {}",
                persisted.schema_version
            )));
        }
        let expected_digest = persisted.content_digest;
        let snapshot = Self::try_from_descriptor(PrinterCapabilityDescriptor {
            device_id: persisted.device_id,
            display_name: persisted.display_name,
            driver_name: persisted.driver_name,
            port_name: persisted.port_name,
            driver_spec_version: persisted.driver_spec_version,
            driver_version: persisted.driver_version,
            papers: persisted.papers,
            trays: persisted.trays,
            resolutions: persisted.resolutions,
            duplex_modes: persisted.duplex_modes,
            maximum_copies: persisted.maximum_copies,
            supports_collation: persisted.supports_collation,
            supports_color: persisted.supports_color,
        })
        .map_err(serde::de::Error::custom)?;
        if snapshot.content_digest != expected_digest {
            return Err(serde::de::Error::custom(
                "printer capability snapshot digest mismatch",
            ));
        }
        Ok(snapshot)
    }
}

#[derive(Serialize)]
struct PrinterCapabilityMaterial<'a> {
    schema_version: u32,
    device_id: &'a str,
    display_name: &'a str,
    driver_name: &'a str,
    port_name: &'a str,
    driver_spec_version: u16,
    driver_version: u16,
    papers: &'a [PrinterPaperCapability],
    trays: &'a [PrinterTrayCapability],
    resolutions: &'a [PrinterResolutionCapability],
    duplex_modes: &'a [DuplexMode],
    maximum_copies: u16,
    supports_collation: bool,
    supports_color: bool,
}

impl PrinterCapabilitySnapshot {
    pub fn try_from_descriptor(
        descriptor: PrinterCapabilityDescriptor,
    ) -> Result<Self, HardcopyPrintError> {
        let mut papers = descriptor.papers;
        let mut trays = descriptor.trays;
        let mut resolutions = descriptor.resolutions;
        let mut duplex_modes = descriptor.duplex_modes;
        if papers.is_empty() || resolutions.is_empty() {
            return Err(HardcopyPrintError::InvalidCapabilitySnapshot(
                "it lists no paper or no resolution".to_owned(),
            ));
        }
        if papers.len() > MAX_CAPABILITIES_PER_DEVICE
            || trays.len() > MAX_CAPABILITIES_PER_DEVICE
            || resolutions.len() > MAX_CAPABILITIES_PER_DEVICE
        {
            return Err(HardcopyPrintError::InvalidCapabilitySnapshot(
                "it lists more papers, trays or resolutions than a printer can have".to_owned(),
            ));
        }
        if !(1..=999).contains(&descriptor.maximum_copies) {
            return Err(HardcopyPrintError::InvalidCapabilitySnapshot(
                "it states no number of copies from 1 to 999".to_owned(),
            ));
        }
        papers.sort_by(|left, right| {
            left.platform_id
                .cmp(&right.platform_id)
                .then_with(|| left.display_name.cmp(&right.display_name))
        });
        trays.sort_by(|left, right| {
            left.platform_id
                .cmp(&right.platform_id)
                .then_with(|| left.display_name.cmp(&right.display_name))
        });
        resolutions.sort_unstable();
        duplex_modes.sort_unstable_by_key(|mode| duplex_sort_key(*mode));
        resolutions.dedup();
        duplex_modes.dedup();
        if duplex_modes.is_empty() || !duplex_modes.contains(&DuplexMode::Off) {
            duplex_modes.insert(0, DuplexMode::Off);
        }
        // A job names a paper and a tray by these, so of two that share one
        // only the first can be asked for.
        keep_first_of_each(&mut papers, |paper| paper.platform_id);
        keep_first_of_each(&mut trays, |tray| tray.platform_id);
        keep_first_of_each(&mut trays, |tray| tray.display_name.to_lowercase());

        let device_id = checked_text("printer device identity", descriptor.device_id)?;
        let display_name = checked_text("printer display name", descriptor.display_name)?;
        let driver_name = checked_text("printer driver name", descriptor.driver_name)?;
        let port_name = checked_text("printer port name", descriptor.port_name)?;
        let material = PrinterCapabilityMaterial {
            schema_version: CAPABILITY_SCHEMA_VERSION,
            device_id: &device_id,
            display_name: &display_name,
            driver_name: &driver_name,
            port_name: &port_name,
            driver_spec_version: descriptor.driver_spec_version,
            driver_version: descriptor.driver_version,
            papers: &papers,
            trays: &trays,
            resolutions: &resolutions,
            duplex_modes: &duplex_modes,
            maximum_copies: descriptor.maximum_copies,
            supports_collation: descriptor.supports_collation,
            supports_color: descriptor.supports_color,
        };
        let content_digest = canonical_digest(b"rspice-printer-capability-v1", &material)?;
        Ok(Self {
            schema_version: CAPABILITY_SCHEMA_VERSION,
            device_id,
            display_name,
            driver_name,
            port_name,
            driver_spec_version: descriptor.driver_spec_version,
            driver_version: descriptor.driver_version,
            papers,
            trays,
            resolutions,
            duplex_modes,
            maximum_copies: descriptor.maximum_copies,
            supports_collation: descriptor.supports_collation,
            supports_color: descriptor.supports_color,
            content_digest,
        })
    }

    #[must_use]
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    #[must_use]
    pub fn driver_name(&self) -> &str {
        &self.driver_name
    }

    #[must_use]
    pub fn papers(&self) -> &[PrinterPaperCapability] {
        &self.papers
    }

    /// Whether the platform states what the printer can print on paper
    /// `paper_id`: a Windows driver reports it with every job, and a CUPS
    /// queue only where its PPD declares the paper's margins.
    #[must_use]
    pub fn states_printable_area(&self, paper_id: &str) -> bool {
        if cfg!(target_os = "windows") {
            return true;
        }
        paper_id.parse::<i16>().is_ok_and(|id| {
            self.papers
                .iter()
                .any(|paper| paper.platform_id == id && paper.unprintable_um.is_some())
        })
    }

    #[must_use]
    pub fn trays(&self) -> &[PrinterTrayCapability] {
        &self.trays
    }

    #[must_use]
    pub fn resolutions(&self) -> &[PrinterResolutionCapability] {
        &self.resolutions
    }

    #[must_use]
    pub fn duplex_modes(&self) -> &[DuplexMode] {
        &self.duplex_modes
    }

    #[must_use]
    pub const fn maximum_copies(&self) -> u16 {
        self.maximum_copies
    }

    #[must_use]
    pub const fn supports_collation(&self) -> bool {
        self.supports_collation
    }

    #[must_use]
    pub const fn supports_color(&self) -> bool {
        self.supports_color
    }

    #[must_use]
    pub const fn content_digest(&self) -> ContentDigest {
        self.content_digest
    }
}

/// The printers a computer has, by the names it knows them by, the one it
/// prints on unless told otherwise first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrinterList {
    names: Vec<String>,
}

impl PrinterList {
    #[must_use]
    pub fn new(mut names: Vec<String>, default: Option<&str>) -> Self {
        names.sort_by_key(|name| (Some(name.as_str()) != default, name.to_lowercase()));
        names.dedup();
        Self { names }
    }

    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }
}

/// What one printer says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterDescription {
    pub capabilities: PrinterCapabilitySnapshot,
    /// The paper its own settings start on.
    pub default_paper: Option<i16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedNativePrinterJob {
    paper_platform_id: i16,
    source_platform_id: Option<i16>,
    resolution_dpi: u16,
    raster_geometry: PrinterRasterGeometry,
    orientation: ResolvedOrientation,
    duplex: DuplexMode,
    copies: u16,
    collate: bool,
}

// The Windows backend consumes this sealed value by field inside its child
// module; getters remain the platform-neutral inspection contract and are
// also exercised by contract tests.
impl ResolvedNativePrinterJob {
    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn paper_platform_id(&self) -> i16 {
        self.paper_platform_id
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn source_platform_id(&self) -> Option<i16> {
        self.source_platform_id
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn resolution_dpi(&self) -> u16 {
        self.resolution_dpi
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn orientation(&self) -> ResolvedOrientation {
        self.orientation
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn duplex(&self) -> DuplexMode {
        self.duplex
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn copies(&self) -> u16 {
        self.copies
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn collate(&self) -> bool {
        self.collate
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterDriverSettingsSuggestion {
    pub paper_platform_id: Option<i16>,
    pub orientation: Option<ResolvedOrientation>,
    pub media_source: PrinterMediaSource,
    pub resolution_dpi: Option<u16>,
    pub duplex: DuplexMode,
    pub copies: u16,
    pub collate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrinterDriverPropertiesOutcome {
    Accepted {
        /// Boxed: the accepted case carries a full capability snapshot beside
        /// a `Cancelled` that carries nothing.
        capabilities: Box<PrinterCapabilitySnapshot>,
        suggestion: PrinterDriverSettingsSuggestion,
        settings: DriverSettings,
    },
    Cancelled,
}

/// All that was set in the window of a printer's own driver, in the form the
/// driver keeps it in: most of it, such as stapling or the kind of paper, only
/// the driver can read. It belongs to the printer as its driver described it,
/// and is dropped once that has changed.
#[derive(Clone, PartialEq, Eq)]
pub struct DriverSettings {
    printer: ContentDigest,
    digest: ContentDigest,
    block: Arc<[u8]>,
}

impl DriverSettings {
    #[cfg(any(test, target_os = "windows"))]
    pub(crate) fn new(printer: ContentDigest, block: &[u8]) -> Self {
        Self {
            printer,
            digest: ContentDigest::from_bytes(Sha256::digest(block).into()),
            block: block.into(),
        }
    }

    #[must_use]
    pub(crate) fn is_of(&self, printer: &PrinterCapabilitySnapshot) -> bool {
        self.printer == printer.content_digest()
    }

    #[must_use]
    pub(crate) const fn digest(&self) -> ContentDigest {
        self.digest
    }
}

impl std::fmt::Debug for DriverSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DriverSettings({} bytes)", self.block.len())
    }
}

#[derive(Debug, Clone, Default)]
pub struct HardcopyCancellationToken(Arc<AtomicBool>);

impl HardcopyCancellationToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum HardcopyPrintError {
    #[error("printing is not available: {}", platform_unavailable_text(.0))]
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    PlatformUnavailable(HardcopyPlatformUnavailableReason),
    #[error("the printer cannot be used: {0}")]
    InvalidCapabilitySnapshot(String),
    #[error("the pages were not prepared for a printer")]
    NativePrinterPlanRequired,
    #[error("the pages were not prepared for the browser")]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    BrowserPrintPlanRequired,
    #[error("the pages were prepared for the printer {expected}, not for {observed}")]
    PrinterIdentityMismatch { expected: String, observed: String },
    #[error(
        "the printer's settings changed after the pages were prepared; check the preview and try again"
    )]
    PrinterCapabilitiesChanged,
    #[error("the printer has no paper of this size")]
    UnsupportedPaper,
    #[error("a printer takes one paper size per job, and these sheets differ in size")]
    MixedAuthoredMediaUnsupported,
    #[error("the printer no longer has the chosen paper ({0})")]
    UnsupportedPaperIdentity(String),
    #[error("the printer cannot take its paper from this source: {0}")]
    UnsupportedMediaSource(String),
    #[error("the printer does not print at {0} DPI")]
    UnsupportedResolution(u16),
    #[error("the printer does not do {} printing", duplex_mode_text(.0))]
    UnsupportedDuplex(DuplexMode),
    #[error(
        "the printer makes at most {supported} copies at a time, and {requested} are asked for"
    )]
    UnsupportedCopyCount { requested: u16, supported: u16 },
    #[error("the printer does not collate copies")]
    UnsupportedCollation,
    #[error("the drawn pages do not match the print settings: {0}")]
    PrinterPublicationMismatch(String),
    #[error("the drawn pages do not match the print settings: {0}")]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    BrowserPublicationMismatch(String),
    #[error("the Windows print service is not running")]
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    PrintServiceStopped,
    #[error("Windows answered with error {code} ({operation})")]
    Windows { operation: &'static str, code: u32 },
    #[error("the printing system failed while {operation}: {message}")]
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    Cups {
        operation: &'static str,
        message: String,
    },
    #[error("page {page} could not be rendered: {message}")]
    PageNotRendered { page: u32, message: String },
    #[error("the printer's driver refused a request ({operation})")]
    DriverRejected { operation: &'static str },
    #[error("the printer's driver gives a page that cannot be right: {0}")]
    InvalidDriverGeometry(String),
    #[error("{original}; the job could not be taken out of the queue either: {cleanup}")]
    SpoolCleanupFailed { original: String, cleanup: String },
    #[error("the browser refused {operation}: {message}")]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Browser {
        operation: &'static str,
        message: String,
    },
    #[error("the pages could not be opened in the web browser while {operation}: {message}")]
    DesktopHandoff {
        operation: &'static str,
        message: String,
    },
    #[error("the printer's settings could not be compared: {0}")]
    Digest(String),
}

/// Native spool failure with exact progress preserved at the irreversible
/// platform boundary. `pages_completed` counts only pages for which GDI
/// accepted `EndPage`; the current page is never guessed as complete.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
#[error("{error}")]
pub struct HardcopySpoolFailure {
    error: HardcopyPrintError,
    pages_completed: u32,
}

impl HardcopySpoolFailure {
    fn new(error: HardcopyPrintError, pages_completed: u32) -> Self {
        Self {
            error,
            pages_completed,
        }
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn pages_completed(&self) -> u32 {
        self.pages_completed
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub fn failure_outcome(&self) -> HardcopyOutcome {
        self.error.failure_outcome(self.pages_completed)
    }

    #[must_use]
    pub fn into_parts(self) -> (HardcopyPrintError, u32) {
        (self.error, self.pages_completed)
    }
}

pub type HardcopySpoolResult = Result<HardcopyOutcome, HardcopySpoolFailure>;

impl HardcopyPrintError {
    #[must_use]
    pub fn failure_outcome(&self, pages_completed: u32) -> HardcopyOutcome {
        let (code, retryable) = match self {
            Self::Windows { code: 5, .. } => (HardcopyFailureCode::PermissionDenied, false),
            Self::Windows { code: 8 | 14, .. } => (HardcopyFailureCode::InsufficientMemory, true),
            Self::PlatformUnavailable(_)
            | Self::PrintServiceStopped
            | Self::Windows { .. }
            | Self::DriverRejected { .. }
            | Self::InvalidDriverGeometry(_)
            | Self::SpoolCleanupFailed { .. }
            | Self::Cups { .. }
            | Self::DesktopHandoff { .. } => (HardcopyFailureCode::DeviceUnavailable, true),
            Self::PrinterCapabilitiesChanged
            | Self::UnsupportedPaper
            | Self::MixedAuthoredMediaUnsupported
            | Self::UnsupportedPaperIdentity(_)
            | Self::UnsupportedMediaSource(_)
            | Self::UnsupportedResolution(_)
            | Self::UnsupportedDuplex(_)
            | Self::UnsupportedCopyCount { .. }
            | Self::UnsupportedCollation
            | Self::InvalidCapabilitySnapshot(_)
            | Self::PrinterIdentityMismatch { .. } => {
                (HardcopyFailureCode::InvalidPrinterConfiguration, false)
            }
            Self::NativePrinterPlanRequired
            | Self::BrowserPrintPlanRequired
            | Self::PrinterPublicationMismatch(_)
            | Self::BrowserPublicationMismatch(_)
            | Self::PageNotRendered { .. }
            | Self::Digest(_) => (HardcopyFailureCode::InternalFailure, false),
            Self::Browser { .. } => (HardcopyFailureCode::DeviceUnavailable, true),
        };
        HardcopyOutcome::Failed {
            code,
            message: bounded_receipt_message(self.to_string()),
            pages_completed,
            retryable,
        }
    }
}

fn bounded_receipt_message(mut message: String) -> String {
    if message.len() <= MAX_RECEIPT_MESSAGE_BYTES {
        return message;
    }
    let mut end = MAX_RECEIPT_MESSAGE_BYTES - 3;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message.truncate(end);
    message.push_str("...");
    message
}

pub fn resolve_native_printer_job(
    plan: &HardcopyPlan,
    capabilities: &PrinterCapabilitySnapshot,
) -> Result<ResolvedNativePrinterJob, HardcopyPrintError> {
    let RenderTarget::SystemPrinter { printer_id, job } = plan.setup().render().target() else {
        return Err(HardcopyPrintError::NativePrinterPlanRequired);
    };
    if plan.setup().render().format() != OutputFormat::NativePrinter {
        return Err(HardcopyPrintError::NativePrinterPlanRequired);
    }
    if printer_id != capabilities.device_id() {
        return Err(HardcopyPrintError::PrinterIdentityMismatch {
            expected: printer_id.clone(),
            observed: capabilities.device_id().to_owned(),
        });
    }
    if job.capabilities_digest() != capabilities.content_digest() {
        return Err(HardcopyPrintError::PrinterCapabilitiesChanged);
    }
    resolve_job_settings(plan, job, capabilities)
}

fn resolve_job_settings(
    plan: &HardcopyPlan,
    job: &PrinterJobSettings,
    capabilities: &PrinterCapabilitySnapshot,
) -> Result<ResolvedNativePrinterJob, HardcopyPrintError> {
    if let PaperSize::MatchAuthoredSheets(media) = plan.setup().physical_page().paper()
        && media.first().is_some_and(|first| {
            media
                .iter()
                .skip(1)
                .any(|entry| entry.dimensions() != first.dimensions())
        })
    {
        return Err(HardcopyPrintError::MixedAuthoredMediaUnsupported);
    }
    let (paper_width, paper_height) = plan.setup().physical_page().paper().portrait_dimensions();
    let selected_paper_id = job.selected_paper_id().parse::<i16>().map_err(|_| {
        HardcopyPrintError::UnsupportedPaperIdentity(job.selected_paper_id().to_owned())
    })?;
    let paper = capabilities
        .papers
        .iter()
        .find(|paper| paper.platform_id == selected_paper_id)
        .ok_or_else(|| {
            HardcopyPrintError::UnsupportedPaperIdentity(job.selected_paper_id().to_owned())
        })?;
    if !within_paper_tolerance(paper.portrait_width_um, paper_width.micrometres())
        || !within_paper_tolerance(paper.portrait_height_um, paper_height.micrometres())
    {
        return Err(HardcopyPrintError::UnsupportedPaper);
    }
    if !capabilities.resolutions.iter().any(|resolution| {
        resolution.horizontal_dpi == job.resolution_dpi()
            && resolution.vertical_dpi == job.resolution_dpi()
    }) {
        return Err(HardcopyPrintError::UnsupportedResolution(
            job.resolution_dpi(),
        ));
    }
    if !capabilities.duplex_modes.contains(&job.duplex()) {
        return Err(HardcopyPrintError::UnsupportedDuplex(job.duplex()));
    }
    if job.copies() > capabilities.maximum_copies {
        return Err(HardcopyPrintError::UnsupportedCopyCount {
            requested: job.copies(),
            supported: capabilities.maximum_copies,
        });
    }
    if job.collate() && !capabilities.supports_collation {
        return Err(HardcopyPrintError::UnsupportedCollation);
    }
    let source_platform_id =
        match job.media_source() {
            PrinterMediaSource::AutomaticCompatibleTray => None,
            PrinterMediaSource::NamedTray(name) => Some(
                capabilities
                    .trays
                    .iter()
                    .find(|tray| tray.display_name == *name)
                    .ok_or_else(|| HardcopyPrintError::UnsupportedMediaSource(name.clone()))?
                    .platform_id,
            ),
            PrinterMediaSource::ManualFeed => Some(
                capabilities
                    .trays
                    .iter()
                    .find(|tray| matches!(tray.platform_id, 4 | 6))
                    .ok_or_else(|| {
                        HardcopyPrintError::UnsupportedMediaSource("manual feed".to_owned())
                    })?
                    .platform_id,
            ),
            PrinterMediaSource::Roll { width } => {
                if capabilities.papers.iter().any(|paper| {
                    within_paper_tolerance(paper.portrait_width_um, width.micrometres())
                }) {
                    None
                } else {
                    return Err(HardcopyPrintError::UnsupportedMediaSource(format!(
                        "{} um roll",
                        width.micrometres()
                    )));
                }
            }
        };
    Ok(ResolvedNativePrinterJob {
        paper_platform_id: paper.platform_id,
        source_platform_id,
        resolution_dpi: job.resolution_dpi(),
        raster_geometry: job.raster_geometry(),
        orientation: plan.pagination().geometry().orientation(),
        duplex: job.duplex(),
        copies: job.copies(),
        collate: job.collate(),
    })
}

/// The pages must be the plan's, and made for the paper, the resolution and
/// the printable rectangle the driver has now: their ink was found to lie
/// inside that rectangle as the job was made.
fn validate_printer_publication(
    plan: &HardcopyPlan,
    pages: &PrinterPages,
    job: &ResolvedNativePrinterJob,
) -> Result<(), HardcopyPrintError> {
    let mismatch = |what: &str| {
        Err(HardcopyPrintError::PrinterPublicationMismatch(
            what.to_owned(),
        ))
    };
    if pages.plan().content_digest() != plan.content_digest() {
        return mismatch("the pages belong to another plan");
    }
    if pages.dpi() != job.resolution_dpi {
        return mismatch("the pages have another resolution");
    }
    if pages.geometry() != job.raster_geometry {
        return mismatch("the pages were made for another paper or printable area");
    }
    Ok(())
}

fn within_paper_tolerance(observed: u64, expected: u64) -> bool {
    observed.abs_diff(expected) <= PAPER_DIMENSION_TOLERANCE_UM
}

fn duplex_sort_key(value: DuplexMode) -> u8 {
    match value {
        DuplexMode::Off => 0,
        DuplexMode::LongEdge => 1,
        DuplexMode::ShortEdge => 2,
    }
}

fn checked_text(field: &'static str, value: String) -> Result<String, HardcopyPrintError> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > MAX_PLATFORM_TEXT_BYTES
        || value
            .chars()
            .any(|character| character == '\0' || (character.is_control() && character != '\t'))
    {
        Err(HardcopyPrintError::InvalidCapabilitySnapshot(format!(
            "its {field} is empty, too long or not text"
        )))
    } else {
        Ok(value)
    }
}

fn keep_first_of_each<T, K: Ord>(values: &mut Vec<T>, key: impl Fn(&T) -> K) {
    let mut seen = BTreeSet::new();
    values.retain(|value| seen.insert(key(value)));
}

fn canonical_digest<T: Serialize>(
    domain: &[u8],
    value: &T,
) -> Result<ContentDigest, HardcopyPrintError> {
    let bytes =
        serde_json::to_vec(value).map_err(|error| HardcopyPrintError::Digest(error.to_string()))?;
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
    Ok(ContentDigest::from_bytes(digest.finalize().into()))
}

/// The printers this computer has, without asking any of them.
pub fn list_native_printers() -> Result<PrinterList, HardcopyPrintError> {
    #[cfg(target_os = "windows")]
    return windows_backend::list_native_printers();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return cups::list_native_printers();
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    Err(HardcopyPrintError::PlatformUnavailable(
        HardcopyPlatformUnavailableReason::NativePrintingIsWindowsOnly,
    ))
}

/// What `printer_id` says of itself. One that is switched off, or on another
/// network, can take half a minute to fail.
pub fn describe_native_printer(printer_id: &str) -> Result<PrinterDescription, HardcopyPrintError> {
    #[cfg(target_os = "windows")]
    return windows_backend::describe_native_printer(printer_id);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return cups::describe_native_printer(printer_id);
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = printer_id;
        Err(HardcopyPrintError::PlatformUnavailable(
            HardcopyPlatformUnavailableReason::NativePrintingIsWindowsOnly,
        ))
    }
}

/// Whether [`resolve_native_printer_mode`] asks the printer's driver, which
/// takes as long as the printer does to answer, or reads the answer off what
/// the printer said of itself.
#[must_use]
pub(crate) fn mode_is_the_drivers(printer: &PrinterCapabilitySnapshot) -> bool {
    cfg!(target_os = "windows") && !(cfg!(test) && printer.port_name == "TESTPORT:")
}

#[cfg(target_os = "windows")]
pub fn show_native_printer_properties(
    printer_id: &str,
    job: Option<&ResolvedNativePrinterJob>,
    settings: Option<&DriverSettings>,
) -> Result<PrinterDriverPropertiesOutcome, HardcopyPrintError> {
    crate::io::native_window::never_in_a_test("printer properties", || printer_id.to_owned());
    windows_backend::show_native_printer_properties(printer_id, job, settings)
}

/// Resolve one exact native paper/orientation/DPI mode before plan
/// compilation. The returned geometry must be stored in `PrinterJobSettings`;
/// spooling re-resolves and byte-for-byte compares it against the current
/// driver mode.
#[cfg(target_os = "windows")]
pub fn resolve_native_printer_mode(
    capabilities: &PrinterCapabilitySnapshot,
    selected_paper_id: &str,
    resolution_dpi: u16,
    orientation: ResolvedOrientation,
    settings: Option<&DriverSettings>,
) -> Result<PrinterRasterGeometry, HardcopyPrintError> {
    // A printer the tests make up has no driver to ask: the margins its
    // papers state answer for it.
    #[cfg(test)]
    if capabilities.port_name == "TESTPORT:" {
        return cups::resolve_native_printer_mode(
            capabilities,
            selected_paper_id,
            resolution_dpi,
            orientation,
        );
    }
    windows_backend::resolve_native_printer_mode(
        capabilities,
        selected_paper_id,
        resolution_dpi,
        orientation,
        settings,
    )
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn resolve_native_printer_mode(
    capabilities: &PrinterCapabilitySnapshot,
    selected_paper_id: &str,
    resolution_dpi: u16,
    orientation: ResolvedOrientation,
    _settings: Option<&DriverSettings>,
) -> Result<PrinterRasterGeometry, HardcopyPrintError> {
    cups::resolve_native_printer_mode(capabilities, selected_paper_id, resolution_dpi, orientation)
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub fn resolve_native_printer_mode(
    _capabilities: &PrinterCapabilitySnapshot,
    _selected_paper_id: &str,
    _resolution_dpi: u16,
    _orientation: ResolvedOrientation,
    _settings: Option<&DriverSettings>,
) -> Result<PrinterRasterGeometry, HardcopyPrintError> {
    Err(HardcopyPrintError::PlatformUnavailable(
        HardcopyPlatformUnavailableReason::NativePrintingIsWindowsOnly,
    ))
}

#[cfg(not(target_os = "windows"))]
pub fn show_native_printer_properties(
    _printer_id: &str,
    _job: Option<&ResolvedNativePrinterJob>,
    _settings: Option<&DriverSettings>,
) -> Result<PrinterDriverPropertiesOutcome, HardcopyPrintError> {
    Err(HardcopyPrintError::PlatformUnavailable(
        HardcopyPlatformUnavailableReason::NativePrintingIsWindowsOnly,
    ))
}

#[cfg(target_os = "windows")]
pub fn spool_native_hardcopy(
    plan: &HardcopyPlan,
    pages: &PrinterPages,
    capabilities: &PrinterCapabilitySnapshot,
    settings: Option<&DriverSettings>,
    cancellation: &HardcopyCancellationToken,
) -> HardcopySpoolResult {
    // A PDF or XPS printer asks where to save in a dialog of its own.
    crate::io::native_window::never_in_a_test("printer", || capabilities.display_name().to_owned());
    windows_backend::spool_native_hardcopy(plan, pages, capabilities, settings, cancellation)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn spool_native_hardcopy(
    plan: &HardcopyPlan,
    pages: &PrinterPages,
    capabilities: &PrinterCapabilitySnapshot,
    _settings: Option<&DriverSettings>,
    cancellation: &HardcopyCancellationToken,
) -> HardcopySpoolResult {
    crate::io::native_window::never_in_a_test("printer", || capabilities.display_name().to_owned());
    cups::spool_native_hardcopy(plan, pages, capabilities, cancellation)
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub fn spool_native_hardcopy(
    _plan: &HardcopyPlan,
    _pages: &PrinterPages,
    _capabilities: &PrinterCapabilitySnapshot,
    _settings: Option<&DriverSettings>,
    _cancellation: &HardcopyCancellationToken,
) -> HardcopySpoolResult {
    Err(HardcopySpoolFailure::new(
        HardcopyPrintError::PlatformUnavailable(
            HardcopyPlatformUnavailableReason::NativePrintingIsWindowsOnly,
        ),
        0,
    ))
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser_backend::BrowserPrintReservation;

#[cfg(target_arch = "wasm32")]
pub(crate) fn reserve_browser_print_window() -> Result<BrowserPrintReservation, HardcopyPrintError>
{
    browser_backend::reserve_browser_print_window()
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn finalize_browser_print(
    reservation: BrowserPrintReservation,
    plan: &HardcopyPlan,
    publication: &RenderedHardcopyPublication,
) -> Result<HardcopyOutcome, HardcopyPrintError> {
    browser_backend::finalize_browser_print(reservation, plan, publication)
}

/// Open a complete print-ready HTML document through the native desktop's
/// registered browser/document launcher. Success means only that the launcher
/// accepted the handoff; it is never reported as a direct spool result.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn handoff_desktop_print_document(
    plan: &HardcopyPlan,
    publication: &RenderedHardcopyPublication,
) -> Result<HardcopyOutcome, HardcopyPrintError> {
    handoff_desktop_print_document_with(
        plan,
        publication,
        &SystemDesktopPrintLauncher,
        &std::env::temp_dir().join(DESKTOP_HANDOFF_ROOT),
    )
}

#[cfg(not(target_arch = "wasm32"))]
trait DesktopPrintLauncher {
    fn launch(&self, document: &std::path::Path) -> Result<(), HardcopyPrintError>;
}

#[cfg(not(target_arch = "wasm32"))]
struct SystemDesktopPrintLauncher;

#[cfg(not(target_arch = "wasm32"))]
impl DesktopPrintLauncher for SystemDesktopPrintLauncher {
    fn launch(&self, document: &std::path::Path) -> Result<(), HardcopyPrintError> {
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = document;
            Err(HardcopyPrintError::PlatformUnavailable(
                HardcopyPlatformUnavailableReason::DesktopPrintHandoffRequiresMacOsOrLinux,
            ))
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let status = crate::io::native_window::open_document(document).map_err(|error| {
                HardcopyPrintError::DesktopHandoff {
                    operation: "starting the system document launcher",
                    message: error.to_string(),
                }
            })?;
            if !status.success() {
                return Err(HardcopyPrintError::DesktopHandoff {
                    operation: "opening the print-ready document",
                    message: format!("the system document launcher exited with {status}"),
                });
            }
            Ok(())
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn handoff_desktop_print_document_with(
    plan: &HardcopyPlan,
    publication: &RenderedHardcopyPublication,
    launcher: &impl DesktopPrintLauncher,
    root: &std::path::Path,
) -> Result<HardcopyOutcome, HardcopyPrintError> {
    let html = validate_print_document_publication(plan, publication)?;
    prepare_handoff_root(root)?;
    cleanup_expired_handoffs(root);

    let handoff_id = uuid::Uuid::new_v4().to_string();
    let directory = root.join(format!("handoff-{handoff_id}"));
    #[cfg(unix)]
    let mut directory_builder = std::fs::DirBuilder::new();
    #[cfg(not(unix))]
    let directory_builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        directory_builder.mode(0o700);
    }
    directory_builder
        .create(&directory)
        .map_err(|error| desktop_io_error("making a folder for them", error))?;
    let document = directory.join("document.html");
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options
            .open(&document)
            .map_err(|error| desktop_io_error("creating the print-ready document", error))?;
        file.write_all(html.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|error| desktop_io_error("committing the print-ready document", error))?;
        launcher.launch(&document)
    })();
    if let Err(error) = result {
        cleanup_handoff_directory(&directory);
        return Err(error);
    }

    Ok(HardcopyOutcome::DesktopPrintHandoffAccepted {
        handoff_id,
        pages_accepted: publication.page_count(),
        source_artifact_digest: publication.digest(),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_print_document_publication<'a>(
    plan: &HardcopyPlan,
    publication: &'a RenderedHardcopyPublication,
) -> Result<&'a str, HardcopyPrintError> {
    if plan.setup().render().format() != OutputFormat::BrowserPrintDocument
        || !matches!(
            plan.setup().render().target(),
            RenderTarget::BrowserPrintDialog
        )
    {
        return Err(HardcopyPrintError::BrowserPrintPlanRequired);
    }
    if publication.format() != OutputFormat::BrowserPrintDocument
        || publication.page_count() != plan.pagination().pages().len() as u32
    {
        return Err(HardcopyPrintError::BrowserPublicationMismatch(
            "the format or the number of pages".to_owned(),
        ));
    }
    let part = publication.single_part().ok_or_else(|| {
        HardcopyPrintError::BrowserPublicationMismatch("one page file".to_owned())
    })?;
    if part.media_type() != "text/html" {
        return Err(HardcopyPrintError::BrowserPublicationMismatch(
            "the kind of the file".to_owned(),
        ));
    }
    let html = std::str::from_utf8(part.bytes()).map_err(|error| {
        HardcopyPrintError::BrowserPublicationMismatch(format!("the text of the file: {error}"))
    })?;
    if !html.contains(&format!(
        "name=\"rspice-plan-digest\" content=\"{}\"",
        plan.content_digest()
    )) || !html.contains("Content-Security-Policy")
        || html.to_ascii_lowercase().contains("<script")
    {
        return Err(HardcopyPrintError::BrowserPublicationMismatch(
            "what the file refers to".to_owned(),
        ));
    }
    Ok(html)
}

#[cfg(not(target_arch = "wasm32"))]
fn prepare_handoff_root(root: &std::path::Path) -> Result<(), HardcopyPrintError> {
    if !root.exists() {
        #[cfg(unix)]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match builder.create(root) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(desktop_io_error("making a folder for them", error));
            }
        }
    }
    let metadata = std::fs::symlink_metadata(root)
        .map_err(|error| desktop_io_error("reading the folder for them", error))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(HardcopyPrintError::DesktopHandoff {
            operation: "reading the folder for them",
            message: "the temporary folder is not one of RSpice's own".to_owned(),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(HardcopyPrintError::DesktopHandoff {
                operation: "reading the folder for them",
                message: "the temporary folder is open to other users".to_owned(),
            });
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn cleanup_expired_handoffs(root: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.starts_with("handoff-") {
            continue;
        }
        let Ok(metadata) = entry.path().symlink_metadata() else {
            continue;
        };
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_none_or(|age| age < DESKTOP_HANDOFF_RETENTION)
        {
            continue;
        }
        cleanup_handoff_directory(&entry.path());
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cleanup_handoff_directory(directory: &std::path::Path) {
    let document = directory.join("document.html");
    let safe_document = document
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink());
    let entries = std::fs::read_dir(directory).ok().map(|entries| {
        entries
            .flatten()
            .map(|entry| entry.file_name())
            .collect::<Vec<_>>()
    });
    if entries.as_ref().is_some_and(Vec::is_empty) {
        let _ = std::fs::remove_dir(directory);
        return;
    }
    let only_expected_entry =
        entries.is_some_and(|names| names.len() == 1 && names[0] == "document.html");
    if safe_document && only_expected_entry {
        let _ = std::fs::remove_file(&document);
        let _ = std::fs::remove_dir(directory);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn desktop_io_error(operation: &'static str, error: std::io::Error) -> HardcopyPrintError {
    HardcopyPrintError::DesktopHandoff {
        operation,
        message: error.to_string(),
    }
}

trait NativeSpoolBackend {
    fn start_job(&mut self) -> Result<(), HardcopyPrintError>;
    fn start_page(&mut self) -> Result<(), HardcopyPrintError>;
    /// Send the next rows of the page, giving their pixels up.
    fn write_rows(&mut self, rows: PrinterRows) -> Result<(), HardcopyPrintError>;
    fn end_page(&mut self) -> Result<(), HardcopyPrintError>;
    /// Hand the whole job over. Once this succeeds the job is the spooler's
    /// and will print, so an id that could not be read is no failure: it is
    /// answered as `None`.
    fn finish_job(&mut self) -> Result<Option<String>, HardcopyPrintError>;
    fn abort_job(&mut self) -> Result<(), HardcopyPrintError>;
}

fn abort_after_error<B: NativeSpoolBackend>(
    backend: &mut B,
    original: HardcopyPrintError,
) -> HardcopyPrintError {
    match backend.abort_job() {
        Ok(()) => original,
        Err(cleanup) => HardcopyPrintError::SpoolCleanupFailed {
            original: original.to_string(),
            cleanup: cleanup.to_string(),
        },
    }
}

fn abort_for_cancellation<B: NativeSpoolBackend>(
    backend: &mut B,
    pages_completed: u32,
) -> Result<(), HardcopySpoolFailure> {
    backend.abort_job().map_err(|cleanup| {
        HardcopySpoolFailure::new(
            HardcopyPrintError::SpoolCleanupFailed {
                original: "cancellation requested".to_owned(),
                cleanup: cleanup.to_string(),
            },
            pages_completed,
        )
    })
}

/// Draw one page and send it, its rows as they are drawn, adding what was
/// sent to `digest`.
fn spool_page<B: NativeSpoolBackend>(
    backend: &mut B,
    page: PrinterPage<'_>,
    digest: &mut Sha256,
) -> Result<(), HardcopyPrintError> {
    let not_drawn = |error: HardcopyRenderError| HardcopyPrintError::PageNotRendered {
        page: page.number(),
        message: error.to_string(),
    };
    let drawn = page.rows().map_err(not_drawn)?;
    let (width, height) = page.size();
    digest.update(page.number().to_le_bytes());
    digest.update(width.to_le_bytes());
    digest.update(height.to_le_bytes());
    backend.start_page()?;
    for rows in drawn {
        let rows = rows.map_err(not_drawn)?;
        digest.update(rows.rgba());
        backend.write_rows(rows)?;
    }
    backend.end_page()
}

fn spool_transaction<B: NativeSpoolBackend>(
    backend: &mut B,
    pages: &PrinterPages,
    device_id: &str,
    cancellation: &HardcopyCancellationToken,
) -> HardcopySpoolResult {
    if cancellation.is_cancelled() {
        return Ok(HardcopyOutcome::Cancelled {
            phase: CancellationPhase::Preparing,
            pages_completed: 0,
            reason: Some("Cancelled before the job was sent to the printer".to_owned()),
        });
    }
    backend
        .start_job()
        .map_err(|error| HardcopySpoolFailure::new(error, 0))?;
    let mut digest = Sha256::new();
    digest.update(b"rspice-hardcopy-printer-pages-v1");
    digest.update(pages.dpi().to_le_bytes());
    let mut pages_completed = 0_u32;
    for page in pages.pages() {
        if cancellation.is_cancelled() {
            abort_for_cancellation(backend, pages_completed)?;
            return Ok(HardcopyOutcome::Cancelled {
                phase: CancellationPhase::Spooling,
                pages_completed,
                reason: Some("Cancelled while the pages were sent to the printer".to_owned()),
            });
        }
        if let Err(error) = spool_page(backend, page, &mut digest) {
            return Err(HardcopySpoolFailure::new(
                abort_after_error(backend, error),
                pages_completed,
            ));
        }
        pages_completed += 1;
    }
    if cancellation.is_cancelled() {
        abort_for_cancellation(backend, pages_completed)?;
        return Ok(HardcopyOutcome::Cancelled {
            phase: CancellationPhase::Spooling,
            pages_completed,
            reason: Some("Cancelled before the last page was sent to the printer".to_owned()),
        });
    }
    let job_id = match backend.finish_job() {
        Ok(job_id) => job_id,
        Err(error) => {
            return Err(HardcopySpoolFailure::new(
                abort_after_error(backend, error),
                pages_completed,
            ));
        }
    };
    Ok(HardcopyOutcome::SpoolAccepted {
        device_id: device_id.to_owned(),
        job_id,
        pages_accepted: pages_completed,
        source_artifact_digest: ContentDigest::from_bytes(digest.finalize().into()),
    })
}

#[cfg(target_os = "windows")]
mod windows_backend;
#[cfg(target_arch = "wasm32")]
mod browser_backend {
    use std::cell::Cell;
    use std::rc::Rc;

    use js_sys::{Array, Uint8Array};
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;
    use web_sys::{Blob, BlobPropertyBag, Url};

    use super::*;

    pub(crate) struct BrowserPrintReservation {
        popup: Option<web_sys::Window>,
    }

    impl BrowserPrintReservation {
        pub(crate) fn cancel(mut self) {
            if let Some(popup) = self.popup.take() {
                close_or_log(&popup, "closing reserved print window");
            }
        }

        fn take_popup(&mut self) -> Result<web_sys::Window, HardcopyPrintError> {
            self.popup
                .take()
                .ok_or_else(|| HardcopyPrintError::Browser {
                    operation: "using reserved print window",
                    message: "the reserved browser print window was already consumed".to_owned(),
                })
        }
    }

    impl Drop for BrowserPrintReservation {
        fn drop(&mut self) {
            if let Some(popup) = self.popup.take() {
                close_or_log(&popup, "closing abandoned reserved print window");
            }
        }
    }

    pub(super) fn reserve_browser_print_window()
    -> Result<BrowserPrintReservation, HardcopyPrintError> {
        let host = web_sys::window().ok_or(HardcopyPrintError::PlatformUnavailable(
            HardcopyPlatformUnavailableReason::BrowserWindowApiUnavailable,
        ))?;
        match host.open_with_url_and_target("about:blank#rspice-print-reserved", "_blank") {
            Ok(Some(popup)) => Ok(BrowserPrintReservation { popup: Some(popup) }),
            Ok(None) => Err(HardcopyPrintError::Browser {
                operation: "reserving print window",
                message: "the browser blocked the user-initiated print window".to_owned(),
            }),
            Err(error) => Err(browser_error("reserving print window", error)),
        }
    }

    pub(super) fn finalize_browser_print(
        mut reservation: BrowserPrintReservation,
        plan: &HardcopyPlan,
        publication: &RenderedHardcopyPublication,
    ) -> Result<HardcopyOutcome, HardcopyPrintError> {
        if plan.setup().render().format() != OutputFormat::BrowserPrintDocument
            || !matches!(
                plan.setup().render().target(),
                RenderTarget::BrowserPrintDialog
            )
        {
            return Err(HardcopyPrintError::BrowserPrintPlanRequired);
        }
        if publication.format() != OutputFormat::BrowserPrintDocument
            || publication.page_count() != plan.pagination().pages().len() as u32
        {
            return Err(HardcopyPrintError::BrowserPublicationMismatch(
                "the format or the number of pages".to_owned(),
            ));
        }
        let part = publication.single_part().ok_or_else(|| {
            HardcopyPrintError::BrowserPublicationMismatch("one page file".to_owned())
        })?;
        if part.media_type() != "text/html" {
            return Err(HardcopyPrintError::BrowserPublicationMismatch(
                "the kind of the file".to_owned(),
            ));
        }
        let html = std::str::from_utf8(part.bytes()).map_err(|error| {
            HardcopyPrintError::BrowserPublicationMismatch(format!("the text of the file: {error}"))
        })?;
        if !html.contains(&format!(
            "name=\"rspice-plan-digest\" content=\"{}\"",
            plan.content_digest()
        )) || !html.contains("Content-Security-Policy")
            || html.contains("<script")
        {
            return Err(HardcopyPrintError::BrowserPublicationMismatch(
                "what the file refers to".to_owned(),
            ));
        }

        let host = web_sys::window().ok_or(HardcopyPrintError::PlatformUnavailable(
            HardcopyPlatformUnavailableReason::BrowserWindowApiUnavailable,
        ))?;
        let array = Array::new();
        let bytes = Uint8Array::new_with_length(part.bytes().len() as u32);
        bytes.copy_from(part.bytes());
        array.push(&bytes);
        let options = BlobPropertyBag::new();
        options.set_type("text/html;charset=utf-8");
        let blob = match Blob::new_with_u8_array_sequence_and_options(&array, &options) {
            Ok(blob) => blob,
            Err(error) => return Err(browser_error("creating print document Blob", error)),
        };
        let blob_url = match Url::create_object_url_with_blob(&blob) {
            Ok(url) => url,
            Err(error) => return Err(browser_error("creating print document URL", error)),
        };
        let popup = match reservation.take_popup() {
            Ok(popup) => popup,
            Err(error) => {
                revoke_or_log(&blob_url, "revoking unclaimed print document URL");
                return Err(error);
            }
        };

        let lifecycle_complete = Rc::new(Cell::new(false));
        let load_window = popup.clone();
        let load_url = blob_url.clone();
        let load_complete = lifecycle_complete.clone();
        let on_load = Closure::once_into_js(move |_event: web_sys::Event| {
            print_loaded_document(&load_window, &load_url, &load_complete);
        });
        if let Err(error) = popup.add_event_listener_with_callback("load", on_load.unchecked_ref())
        {
            lifecycle_complete.set(true);
            close_or_log(&popup, "closing print window after load-handler failure");
            revoke_or_log(
                &blob_url,
                "revoking print document URL after load-handler failure",
            );
            return Err(browser_error("installing print load handler", error));
        }

        if popup.closed().unwrap_or(true) {
            lifecycle_complete.set(true);
            revoke_or_log(&blob_url, "revoking print URL for a closed reservation");
            return Err(HardcopyPrintError::Browser {
                operation: "using reserved print window",
                message: "the reserved browser print window was closed before rendering finished"
                    .to_owned(),
            });
        }
        if let Err(error) = popup.location().set_href(&blob_url) {
            lifecycle_complete.set(true);
            close_or_log(&popup, "closing print window after navigation failure");
            revoke_or_log(
                &blob_url,
                "revoking print document URL after navigation failure",
            );
            return Err(browser_error("navigating reserved print window", error));
        }

        // Browser navigation and load errors are asynchronous and cannot alter
        // the synchronous navigation receipt. A bounded watchdog nevertheless
        // guarantees cleanup and emits a truthful diagnostic when no load
        // event arrives.
        let timeout_window = popup.clone();
        let timeout_url = blob_url.clone();
        let timeout_complete = lifecycle_complete.clone();
        let on_timeout = Closure::once_into_js(move || {
            if timeout_complete.replace(true) {
                return;
            }
            web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(
                "RSpice browser print document did not finish loading within 60 seconds",
            ));
            close_or_log(&timeout_window, "closing timed-out browser print window");
            revoke_or_log(&timeout_url, "revoking timed-out print document URL");
        });
        if let Err(error) = host.set_timeout_with_callback_and_timeout_and_arguments_0(
            on_timeout.unchecked_ref(),
            60_000,
        ) {
            lifecycle_complete.set(true);
            close_or_log(&popup, "closing print window after watchdog failure");
            revoke_or_log(
                &blob_url,
                "revoking print document URL after watchdog failure",
            );
            return Err(browser_error("installing print navigation watchdog", error));
        }

        let navigation_id = uuid::Uuid::new_v4().to_string();
        Ok(HardcopyOutcome::BrowserPrintNavigationAccepted {
            navigation_id,
            pages_accepted: publication.page_count(),
            source_artifact_digest: publication.digest(),
        })
    }

    fn print_loaded_document(window: &web_sys::Window, url: &str, complete: &Cell<bool>) {
        if complete.replace(true) {
            return;
        }
        let print_result = window
            .focus()
            .map_err(|error| ("focusing print window", error))
            .and_then(|()| {
                window
                    .print()
                    .map_err(|error| ("opening browser print dialog", error))
            });
        if let Err((operation, error)) = print_result {
            log_browser_exception(operation, error);
            close_or_log(window, "closing print window after print failure");
        }
        revoke_or_log(url, "revoking loaded print document URL");
    }

    fn close_or_log(window: &web_sys::Window, operation: &'static str) {
        if let Err(error) = window.close() {
            log_browser_exception(operation, error);
        }
    }

    fn revoke_or_log(url: &str, operation: &'static str) {
        if let Err(error) = Url::revoke_object_url(url) {
            log_browser_exception(operation, error);
        }
    }

    fn log_browser_exception(operation: &'static str, error: wasm_bindgen::JsValue) {
        web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(
            &browser_error(operation, error).to_string(),
        ));
    }

    fn browser_error(operation: &'static str, error: wasm_bindgen::JsValue) -> HardcopyPrintError {
        HardcopyPrintError::Browser {
            operation,
            message: error
                .as_string()
                .unwrap_or_else(|| "browser API returned a non-text exception".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests;

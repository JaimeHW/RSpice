//! Raw Waveform Export
//!
//! Provides standard .raw file export for simulation results.
//! Supports both binary (fast, compact) and ASCII (human-readable) formats.
//!
//! # Format Specification
//! .raw files have a header followed by data:
//! ```text
//! Title: <simulation name>
//! Date: <date>
//! Plotname: Transient Analysis
//! Flags: real forward double
//! No. Variables: <N>
//! No. Points: <M>
//! Variables:
//!     0   time    time
//!     1   V(1)    voltage
//!     ...
//! Binary: / Values:
//! <data>
//! ```
//!
//! # More than one plot
//!
//! A rawfile is a *sequence* of blocks like the one above: each `Plotname:`
//! opens a plot with its own variables, and that plot's data ends where its
//! own `No. Points` says it does. [`write_event_plots`] uses that to append
//! the event histories a transient captured, one plot per node, after the
//! analysis plot — which is left byte-identical, so a reader that wants only
//! the analysis reads the first plot and stops exactly where it stopped
//! before. [`crate::io::parse_raw_plots_bytes_with_limits`] is the reader that
//! returns all of them, and
//! `execution::decode_event_plots` turns the appended ones back into
//! event histories.
//!
//! Those plots declare their version in their *name* rather than in a header
//! key or a `Command:` line, for the reason `RawEventKind::plot_name` gives:
//! ngspice executes any `Command:` line it does not recognise as its own and
//! aborts the load on a header key it cannot resolve, while a plot name is
//! free text to every reader of the format.
//!
//! A third family carries a *declared digital bus*: one plot per bus, its
//! members as its variables in declaration order, and the declaration itself
//! in `Title:` — an existing header key, and free text to every reader for the
//! same reason a plot name is. The member plots are written beside it and stay
//! the authoritative copy, so a reader that has never heard of the family
//! passes the bus plot over and sees exactly the nodes it saw before.

use crate::Value;
use std::io::{self, Write};

/// Export format for raw files
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawFormat {
    /// Binary format (compact, fast to load)
    Binary,
    /// ASCII format (human-readable)
    Ascii,
}

/// Variable type in raw file
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableType {
    Time,
    Frequency,
    Voltage,
    Current,
    /// Event-driven digital node, carrying one XSPICE event code per point.
    Digital,
    /// Event-driven real-valued node, carrying its value at each event.
    Real,
}

impl VariableType {
    /// The rawfile spelling of this type, as it appears in a variable line.
    #[doc(hidden)]
    pub fn as_str(&self) -> &'static str {
        match self {
            VariableType::Time => "time",
            VariableType::Frequency => "frequency",
            VariableType::Voltage => "voltage",
            VariableType::Current => "current",
            VariableType::Digital => "digital",
            VariableType::Real => "real",
        }
    }
}

/// Which event family an appended rawfile plot carries.
///
/// Event histories are irregular: a node's value changes when it changes, at
/// times of its own, so it cannot share the analysis plot's row grid without
/// being resampled onto it. Each node therefore gets its own plot, holding its
/// own time column and its own value column, appended after the analysis plot
/// a rawfile opens with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawEventKind {
    /// XSPICE digital events. Values are the event codes
    /// `xspice::DigitalValue::event_code` produces, `0..=12`, which
    /// name the resolved state and drive strength exactly.
    Digital,
    /// XSPICE real-valued events. Values are the event values themselves.
    Real,
    /// One declared digital bus: the members of one word, in declaration
    /// order, sharing the row grid of the times any of them changed at. The
    /// values are digital event codes, as [`Self::Digital`]'s are; what
    /// differs is that a plot carries N of them and its `Title:` names the
    /// declaration the columns belong to.
    ///
    /// The member plots are written too, and they remain the authoritative
    /// copy: this family adds the grouping a reader could not otherwise
    /// recover, and adding it must not cost a reader that ignores it anything.
    Bus,
}

impl RawEventKind {
    /// The `Plotname:` this family writes.
    ///
    /// The plot name is the version carrier. A rawfile has no header key for
    /// a private extension: ngspice executes any `Command:` line it does not
    /// recognise as its own and aborts the load on any header line it cannot
    /// key, while a plot name is free text to every reader of the format.
    #[doc(hidden)]
    pub const fn plot_name(self) -> &'static str {
        match self {
            Self::Digital => "Digital Events (rspice-digital-events/1)",
            Self::Real => "Real Events (rspice-real-events/1)",
            Self::Bus => "Digital Bus (rspice-digital-bus/1)",
        }
    }

    /// The family a plot name declares, or `None` for an ordinary plot.
    #[doc(hidden)]
    pub fn from_plot_name(plot_name: &str) -> Option<Self> {
        let plot_name = plot_name.trim();
        [Self::Digital, Self::Real, Self::Bus]
            .into_iter()
            .find(|kind| kind.plot_name() == plot_name)
    }

    /// The rawfile variable type of this family's value column.
    #[doc(hidden)]
    pub const fn variable_type(self) -> VariableType {
        match self {
            Self::Digital | Self::Bus => VariableType::Digital,
            Self::Real => VariableType::Real,
        }
    }

    /// The variable name one node's timeline is declared under.
    ///
    /// `D(..)` for digital and `E(..)` for real is the spelling the workbench
    /// event sheet already reads, so a rawfile written here is one an existing
    /// reader recognises rather than a second convention.
    pub(crate) fn variable_name(self, node_name: &str) -> String {
        match self {
            Self::Digital | Self::Bus => format!("D({node_name})"),
            Self::Real => format!("E({node_name})"),
        }
    }

    /// The node one variable name spells, when it is spelled for this family.
    #[doc(hidden)]
    pub fn node_name(self, variable_name: &str) -> Option<&str> {
        let prefix = match self {
            Self::Digital | Self::Bus => "D(",
            Self::Real => "E(",
        };
        variable_name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(')'))
    }
}

/// One node's event timeline, ready to be written as its own rawfile plot.
///
/// The times are the accepted event times the run recorded, kept exactly as
/// recorded; nothing here is resampled, decimated, or interpolated.
#[derive(Debug, Clone, PartialEq)]
pub struct RawEventTimeline {
    /// Event family this timeline belongs to.
    pub kind: RawEventKind,
    /// Netlist node name, wrapped in the family's spelling on the way out.
    pub node_name: String,
    /// Event times in seconds, one per event.
    pub times: Vec<Value>,
    /// Value at each event time: an event code for
    /// [`RawEventKind::Digital`], the value itself for [`RawEventKind::Real`].
    pub values: Vec<Value>,
    /// The time precision, in seconds, of the HDL that reads or drives this
    /// node, if one does. Written as an inert `Option:` metadata line in the
    /// plot's header, so the times stay what the run recorded and a reader
    /// that does not know the key reads the plot exactly as before.
    pub hdl_time_precision: Option<Value>,
}

/// The `Option:` metadata an event plot of an HDL-observed node carries: the
/// JSON object `{"hdl_time_precision": <seconds>}`.
pub(crate) fn hdl_time_precision_metadata(precision: Value) -> String {
    let mut object = serde_json::Map::new();
    object.insert(HDL_TIME_PRECISION_KEY.to_string(), precision.into());
    serde_json::Value::Object(object).to_string()
}

/// The key [`hdl_time_precision_metadata`] writes the precision under.
#[doc(hidden)]
pub const HDL_TIME_PRECISION_KEY: &str = "hdl_time_precision";

/// One declared bus's event plot: the declaration in its title, one column per
/// member.
///
/// The rows are the union of the members' own change times and the columns are
/// what each member held at those times, so a bus plot is a complete answer to
/// "what did this word hold, and when did it change" without the reader
/// joining anything. The member plots are written anyway and stay the
/// authoritative copy; this plot exists for the grouping and the order, which
/// nothing else in a rawfile could carry.
#[derive(Debug, Clone, PartialEq)]
pub struct RawBusTimeline {
    /// Bus name, without any range suffix.
    pub name: String,
    /// Declared most significant index.
    pub msb: i64,
    /// Declared least significant index.
    pub lsb: i64,
    /// Member node names in declaration order, declared MSB first.
    pub members: Vec<String>,
    /// Row times in seconds: every time at least one member changed.
    pub times: Vec<Value>,
    /// One column per member, in the order `members` lists them, each aligned
    /// with `times`.
    pub values: Vec<Vec<Value>>,
}

impl RawBusTimeline {
    /// The `Title:` this plot is published under: `name[msb:lsb]`.
    ///
    /// `Title:` is an existing header key, free text to every reader of the
    /// format, which is why the declaration rides there rather than in a new
    /// header line an ngspice-compatible reader would abort on.
    pub(crate) fn title(&self) -> String {
        format!("{}[{}:{}]", self.name, self.msb, self.lsb)
    }
}

/// A variable (signal) in the raw file
#[derive(Debug, Clone)]
pub struct RawVariable {
    /// Variable name (e.g., "V(1)", "I(R1)")
    pub name: String,
    /// Variable type
    pub var_type: VariableType,
}

impl RawVariable {
    /// Create a time variable
    pub fn time() -> Self {
        Self {
            name: "time".to_string(),
            var_type: VariableType::Time,
        }
    }

    /// Create a voltage variable
    pub fn voltage(node: &str) -> Self {
        Self {
            name: format!("V({})", node),
            var_type: VariableType::Voltage,
        }
    }

    /// Create a current variable
    pub fn current(element: &str) -> Self {
        Self {
            name: format!("I({})", element),
            var_type: VariableType::Current,
        }
    }

    /// Create the value variable of one node's event plot.
    pub(crate) fn event(kind: RawEventKind, node_name: &str) -> Self {
        Self {
            name: kind.variable_name(node_name),
            var_type: kind.variable_type(),
        }
    }
}

/// Raw file writer for exporting simulation results
pub struct RawExporter {
    /// Title of the simulation
    title: String,
    /// Plot name (e.g., "Transient Analysis")
    plot_name: String,
    /// Variables in the file
    variables: Vec<RawVariable>,
    /// Data points (time/freq values in column 0, then signals)
    data: Vec<Vec<Value>>,
    /// Inert RSpice metadata written as `Option:` chunks after `Plotname:`.
    metadata: Option<String>,
}

impl RawExporter {
    /// Create a new raw exporter for transient analysis
    pub fn new_transient(title: &str) -> Self {
        Self {
            title: title.to_string(),
            plot_name: "Transient Analysis".to_string(),
            variables: vec![RawVariable::time()],
            data: Vec::new(),
            metadata: None,
        }
    }

    /// Create an exporter for one node's event timeline.
    ///
    /// The plot carries exactly two variables — the node's own event times and
    /// its values — so an event plot is a complete, self-describing plot and
    /// not a private layout appended to somebody else's.
    pub(crate) fn new_event_plot(kind: RawEventKind, node_name: &str) -> Self {
        Self {
            title: kind.plot_name().to_string(),
            plot_name: kind.plot_name().to_string(),
            variables: vec![RawVariable::time(), RawVariable::event(kind, node_name)],
            data: Vec::new(),
            metadata: None,
        }
    }

    /// Create an exporter for one bus's plot.
    ///
    /// Unlike a node plot, the title is not the plot name: it carries the
    /// declaration, `name[msb:lsb]`, because the member order is in the
    /// variable list and the range has nowhere else to go.
    pub(crate) fn new_bus_plot(bus: &RawBusTimeline) -> Self {
        let mut variables = Vec::with_capacity(bus.members.len() + 1);
        variables.push(RawVariable::time());
        variables.extend(
            bus.members
                .iter()
                .map(|member| RawVariable::event(RawEventKind::Bus, member)),
        );
        Self {
            title: bus.title(),
            plot_name: RawEventKind::Bus.plot_name().to_string(),
            variables,
            data: Vec::new(),
            metadata: None,
        }
    }

    /// Add a voltage variable
    pub fn add_voltage(&mut self, node: &str) {
        self.variables.push(RawVariable::voltage(node));
    }

    /// Add a current variable
    pub fn add_current(&mut self, element: &str) {
        self.variables.push(RawVariable::current(element));
    }

    /// Add data from transient result
    pub fn add_transient_data(
        &mut self,
        times: &[Value],
        waveforms: &[Vec<Value>],
    ) -> io::Result<()> {
        validate_series_lengths("time", times.len(), &self.variables[1..], waveforms)?;
        for (i, &t) in times.iter().enumerate() {
            let mut point = vec![t];
            for waveform in waveforms {
                point.push(waveform[i]);
            }
            self.data.push(point);
        }
        Ok(())
    }

    /// Write to any writer
    pub fn write<W: Write + ?Sized>(&self, writer: &mut W, format: RawFormat) -> io::Result<()> {
        self.validate_data_shape()?;
        self.with_layout(|layout| {
            write_raw_plot(
                writer,
                layout,
                format,
                write_raw_exponent,
                |point, variable| (self.data[point][variable], 0.0),
            )
        })
    }

    /// Write Xyce-compatible ASCII RAW data.
    ///
    /// Xyce writes one variable value per physical line: the first line of a
    /// point contains its index and axis value, followed by one line for each
    /// dependent variable. This is distinct from the row-oriented ASCII
    /// layout emitted by [`RawFormat::Ascii`], while sharing the same header
    /// and typed variable schema.
    pub fn write_xyce_ascii<W: Write + ?Sized>(&self, writer: &mut W) -> io::Result<()> {
        self.validate_data_shape()?;
        self.with_layout(|layout| {
            write_raw_header(writer, layout, RawFormat::Ascii, false, false)
        })?;
        writeln!(writer, "Values:")?;
        for (index, point) in self.data.iter().enumerate() {
            let Some((axis, signals)) = point.split_first() else {
                return Err(invalid_data(format!(
                    "raw point {index} contains no axis value"
                )));
            };
            writeln!(writer, "{index}\t{axis:.8e}")?;
            for value in signals {
                writeln!(writer, "\t{value:.8e}")?;
            }
            writeln!(writer)?;
        }
        Ok(())
    }

    /// This exporter's header, handed to `write`.
    fn with_layout<R>(
        &self,
        write: impl FnOnce(&RawPlotLayout<'_>) -> io::Result<R>,
    ) -> io::Result<R> {
        self.with_layout_of(self.data.len(), write)
    }

    /// [`Self::with_layout`] of a plot of `points` points whose data is not held here.
    fn with_layout_of<R>(
        &self,
        points: usize,
        write: impl FnOnce(&RawPlotLayout<'_>) -> io::Result<R>,
    ) -> io::Result<R> {
        let mut options = Vec::new();
        if let Some(metadata) = &self.metadata {
            crate::io::ltspice_raw::write_raw_metadata_options(&mut options, metadata)?;
        }
        let variables: Vec<(&str, &str)> = self
            .variables
            .iter()
            .map(|variable| (variable.name.as_str(), variable.var_type.as_str()))
            .collect();
        write(&RawPlotLayout {
            title: &self.title,
            date: RAW_DATE,
            plot_name: &self.plot_name,
            options: &options,
            complex: false,
            logarithmic: false,
            variables: &variables,
            points,
        })
    }

    fn validate_data_shape(&self) -> io::Result<()> {
        for (idx, point) in self.data.iter().enumerate() {
            if point.len() != self.variables.len() {
                return Err(invalid_data(format!(
                    "raw point {idx} has {} values for {} variables",
                    point.len(),
                    self.variables.len()
                )));
            }
        }
        Ok(())
    }
}

/// One plot as its rawfile header declares it.
pub struct RawPlotLayout<'a> {
    pub title: &'a str,
    /// The `Date:` text.
    pub date: &'a str,
    pub plot_name: &'a str,
    /// Inert `Option:` lines, already rendered, written between `Plotname:`
    /// and `Flags:`.
    pub options: &'a [u8],
    /// `Flags: complex`: every value is a real/imaginary pair.
    pub complex: bool,
    /// `Flags: log`: the analysis swept its scale logarithmically, by decade
    /// or by octave. Set only by a caller that knows how the scale was
    /// swept; `false` when it does not, since the flag is never inferred
    /// from the values.
    pub logarithmic: bool,
    /// The `(name, type)` of every variable, scale first.
    pub variables: &'a [(&'a str, &'a str)],
    pub points: usize,
}

/// Every bit of the value, `{:.17e}`, as the engine and the CLI write it.
pub fn write_raw_exponent(writer: &mut dyn Write, value: Value) -> io::Result<()> {
    write!(writer, "{value:.17e}")
}

/// Write one plot: its header, then `layout.points` rows of
/// `value(point, variable)` as `(real, imaginary)`.
///
/// A real plot writes only the real half. A complex one writes both, as two
/// little-endian doubles or as `re,im` in ASCII, each number spelled by
/// `number`.
///
/// A binary plot's `value` is read once more for every scale sample, before
/// the header, to decide `forward`, so it must be a lookup that answers the
/// same each time.
pub fn write_raw_plot<W: Write + ?Sized>(
    writer: &mut W,
    layout: &RawPlotLayout<'_>,
    format: RawFormat,
    number: fn(&mut dyn Write, Value) -> io::Result<()>,
    mut value: impl FnMut(usize, usize) -> (Value, Value),
) -> io::Result<()> {
    write_raw_plot_with_steps(writer, layout, format, false, number, &mut value)
}

/// Bytes of a binary plot's values handed to its writer at once: a call for each value would cost
/// more than reading it. A whole number of real and of complex values.
const GATHERED_BYTES: usize = 8 << 10;

/// The points of a plot, as a raw writer asks for them.
pub trait RawPoints {
    /// Variable `variable` of point `point`, and its imaginary half.
    fn value(&mut self, point: usize, variable: usize) -> (Value, Value);

    /// Whether variable 0, the scale, never decreases over the plot's
    /// `points` points.
    fn scale_never_decreases(&mut self, points: usize) -> bool {
        never_decreases((0..points).map(|point| self.value(point, 0).0))
    }

    /// Write the first of a real plot's `points` points as a binary plot
    /// holds them, for a source that has them at hand as columns. The answer
    /// is how many it wrote; the rest are asked for one value at a time.
    fn write_first(&mut self, _points: usize, _writer: &mut dyn Write) -> io::Result<usize> {
        Ok(0)
    }
}

impl<F: FnMut(usize, usize) -> (Value, Value)> RawPoints for F {
    fn value(&mut self, point: usize, variable: usize) -> (Value, Value) {
        self(point, variable)
    }
}

/// Write one plot, retaining LTspice's `stepped` flag when the input
/// declares a series of runs that restart at the first scale value.
/// A falling scale alone is insufficient evidence of a stepped plot.
pub fn write_raw_plot_with_steps<W: Write + ?Sized>(
    writer: &mut W,
    layout: &RawPlotLayout<'_>,
    format: RawFormat,
    stepped: bool,
    number: fn(&mut dyn Write, Value) -> io::Result<()>,
    points: &mut impl RawPoints,
) -> io::Result<()> {
    let mut writer = writer;
    let forward = format == RawFormat::Binary
        && (layout.variables.is_empty() || points.scale_never_decreases(layout.points));
    write_raw_header(&mut writer, layout, format, forward, stepped)?;
    let variables = layout.variables.len();
    match format {
        RawFormat::Binary => {
            writeln!(writer, "Binary:")?;
            let written = if layout.complex {
                0
            } else {
                points.write_first(layout.points, &mut writer)?
            };
            let mut gathered = Vec::with_capacity(GATHERED_BYTES);
            for point in written..layout.points {
                for variable in 0..variables {
                    let (re, im) = points.value(point, variable);
                    gathered.extend_from_slice(&re.to_le_bytes());
                    if layout.complex {
                        gathered.extend_from_slice(&im.to_le_bytes());
                    }
                    if gathered.len() >= GATHERED_BYTES {
                        writer.write_all(&gathered)?;
                        gathered.clear();
                    }
                }
            }
            writer.write_all(&gathered)?;
        }
        RawFormat::Ascii => {
            writeln!(writer, "Values:")?;
            for point in 0..layout.points {
                write!(writer, "{point}")?;
                for variable in 0..variables {
                    let (re, im) = points.value(point, variable);
                    writer.write_all(b"\t")?;
                    number(&mut writer, re)?;
                    if layout.complex {
                        writer.write_all(b",")?;
                        number(&mut writer, im)?;
                    }
                }
                writeln!(writer)?;
            }
        }
    }
    Ok(())
}

/// The `Flags:` a plot is written under.
///
/// `real` or `complex` says how many numbers each value is. `log` says the
/// sweep was logarithmic and is written only when the caller knows it was
/// ([`RawPlotLayout::logarithmic`]).
///
/// A binary plot also carries the flags LTspice's readers decode it by.
/// LTspice's binary format stores a real plot's scale as a double and every
/// other column as single precision unless `double` is present, and the
/// readers built for LTspice's files (PyLTSpice, spicelib) switch to all
/// doubles only on that flag. Every value written here is a double, so every
/// real binary plot says `double`. A complex plot does not: every reader takes
/// complex values as pairs of doubles, as LTspice writes them under
/// `complex forward log`. `forward` says the scale never decreases, as LTspice
/// writes on a transient or a sweep, and is written only when the scale as
/// written never does.
///
/// An ASCII plot carries neither: no reader decodes text by them, and ngspice
/// warns about each flag it does not know and loads the plot as it would
/// without it.
fn raw_flags(layout: &RawPlotLayout<'_>, format: RawFormat, forward: bool) -> String {
    let binary = format == RawFormat::Binary;
    let mut flags = String::from(if layout.complex { "complex" } else { "real" });
    if binary && forward {
        flags.push_str(" forward");
    }
    if layout.logarithmic {
        flags.push_str(" log");
    }
    if binary && !layout.complex {
        flags.push_str(" double");
    }
    flags
}

/// Whether a scale never decreases: every sample at least the one before.
/// A NaN breaks the order, since it compares with nothing.
pub fn never_decreases(scale: impl IntoIterator<Item = Value>) -> bool {
    let mut previous = Value::NEG_INFINITY;
    scale.into_iter().all(|sample| {
        let ordered = sample >= previous;
        previous = sample;
        ordered
    })
}

fn write_raw_header<W: Write + ?Sized>(
    writer: &mut W,
    layout: &RawPlotLayout<'_>,
    format: RawFormat,
    forward: bool,
    stepped: bool,
) -> io::Result<()> {
    writeln!(writer, "Title: {}", layout.title)?;
    writeln!(writer, "Date: {}", layout.date)?;
    writeln!(writer, "Plotname: {}", layout.plot_name)?;
    writer.write_all(layout.options)?;
    let steps = if stepped { " stepped" } else { "" };
    writeln!(
        writer,
        "Flags: {}{steps}",
        raw_flags(layout, format, forward)
    )?;
    writeln!(writer, "No. Variables: {}", layout.variables.len())?;
    writeln!(writer, "No. Points: {}", layout.points)?;
    writeln!(writer, "Variables:")?;
    for (index, (name, var_type)) in layout.variables.iter().enumerate() {
        writeln!(writer, "\t{index}\t{name}\t{var_type}")?;
    }
    Ok(())
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn validate_series_lengths(
    axis_name: &str,
    axis_len: usize,
    variables: &[RawVariable],
    series: &[Vec<Value>],
) -> io::Result<()> {
    if series.len() != variables.len() {
        return Err(invalid_data(format!(
            "raw export has {} signal vectors for {} variables",
            series.len(),
            variables.len()
        )));
    }
    for (variable, values) in variables.iter().zip(series) {
        if values.len() != axis_len {
            return Err(invalid_data(format!(
                "raw export variable {} has {} samples but {axis_name} axis has {axis_len}",
                variable.name,
                values.len()
            )));
        }
    }
    Ok(())
}

/// The `Date:` text of every plot this module's exporter writes: the one the
/// CLI's analysis plots carry, so the event plots appended after one agree
/// with it. No wall-clock time, so one deck run twice on one build writes the
/// same bytes. Readers keep the line as free text.
const RAW_DATE: &str = "Generated by RSpice";

//=============================================================================
// Convenience functions for engine integration
//=============================================================================

/// Append event timelines to an open rawfile, one plot per node.
///
/// The writer is called after an analysis plot's data block and leaves that
/// plot byte-identical: a rawfile is a sequence of plots, each bounded by its
/// own `No. Points`, so a reader that wants only the analysis reads the first
/// plot and stops exactly where it stopped before.
///
/// A timeline is refused rather than written when it cannot be read back:
/// mismatched time and value counts, no events at all — a plot declaring zero
/// points has no boundary a reader can find — or a node name carrying
/// whitespace, which rawfile variable declarations have no way to quote.
///
/// Bus plots are appended after the node plots, and the node plots of a bus's
/// members are written too. A bus plot is the grouping and the order, which
/// nothing else in a rawfile carries; the member plots are what a reader that
/// has never heard of the family keeps reading, so adding the grouping costs
/// such a reader nothing.
pub fn write_event_plots<W: Write + ?Sized>(
    writer: &mut W,
    timelines: &[RawEventTimeline],
    buses: &[RawBusTimeline],
    format: RawFormat,
) -> io::Result<()> {
    for timeline in timelines {
        check_event_plot(timeline.kind, &timeline.node_name, timeline.times.len())?;
        if timeline.values.len() != timeline.times.len() {
            return Err(invalid_data(format!(
                "raw export variable {} has {} samples but time axis has {}",
                timeline.kind.variable_name(&timeline.node_name),
                timeline.values.len(),
                timeline.times.len()
            )));
        }
        write_event_plot_streamed(
            writer,
            timeline.kind,
            &timeline.node_name,
            timeline.hdl_time_precision,
            timeline.times.len(),
            format,
            |point| (timeline.times[point], timeline.values[point]),
        )?;
    }
    write_bus_plots(writer, buses, format)
}

/// One node's event plot as [`write_event_plots`] writes it, its `points` events read through
/// `event` rather than held: `event(point)` is the point's `(time, value)`. The points are asked
/// for in order from the first, twice: once for the scale's `forward` flag before the header,
/// and once as they are written.
pub fn write_event_plot_streamed<W: Write + ?Sized>(
    writer: &mut W,
    kind: RawEventKind,
    node_name: &str,
    hdl_time_precision: Option<Value>,
    points: usize,
    format: RawFormat,
    mut event: impl FnMut(usize) -> (Value, Value),
) -> io::Result<()> {
    check_event_plot(kind, node_name, points)?;
    let mut exporter = RawExporter::new_event_plot(kind, node_name);
    exporter.metadata = hdl_time_precision.map(hdl_time_precision_metadata);
    exporter.with_layout_of(points, |layout| {
        write_raw_plot(
            writer,
            layout,
            format,
            write_raw_exponent,
            |point, variable| {
                let (time, value) = event(point);
                (if variable == 0 { time } else { value }, 0.0)
            },
        )
    })
}

/// Refuse a node plot a reader could not read back: a bus's, which has a plot of its own, one
/// whose name a declaration cannot carry, or one of no points.
fn check_event_plot(kind: RawEventKind, node_name: &str, points: usize) -> io::Result<()> {
    if kind == RawEventKind::Bus {
        return Err(invalid_data(format!(
            "'{node_name}' is declared as a bus but carries one column; a bus plot is written from a RawBusTimeline"
        )));
    }
    checked_event_node_name(node_name)?;
    if points == 0 {
        return Err(invalid_data(format!(
            "event plot for '{node_name}' carries no events; a plot declaring zero points has no boundary a reader can find"
        )));
    }
    Ok(())
}

/// Append bus plots to an open rawfile, as [`write_event_plots`] does after its node plots.
pub fn write_bus_plots<W: Write + ?Sized>(
    writer: &mut W,
    buses: &[RawBusTimeline],
    format: RawFormat,
) -> io::Result<()> {
    for bus in buses {
        if bus.members.len() != bus.values.len() {
            return Err(invalid_data(format!(
                "digital bus '{}' declares {} member(s) but carries {} column(s)",
                bus.name,
                bus.members.len(),
                bus.values.len()
            )));
        }
        if bus.members.is_empty() {
            return Err(invalid_data(format!(
                "digital bus '{}' declares no member, so its plot would carry only a time column",
                bus.name
            )));
        }
        checked_event_node_name(&bus.name)?;
        for member in &bus.members {
            checked_event_node_name(member)?;
        }
        if bus.times.is_empty() {
            return Err(invalid_data(format!(
                "bus plot for '{}' carries no events; a plot declaring zero points has no boundary a reader can find",
                bus.name
            )));
        }
        let mut exporter = RawExporter::new_bus_plot(bus);
        exporter.add_transient_data(&bus.times, &bus.values)?;
        exporter.write(writer, format)?;
    }
    Ok(())
}

/// Refuse a name a rawfile variable declaration has no way to quote.
fn checked_event_node_name(name: &str) -> io::Result<()> {
    if name.chars().any(char::is_whitespace) {
        return Err(invalid_data(format!(
            "event node name '{name}' contains whitespace, which a rawfile variable declaration cannot carry"
        )));
    }
    Ok(())
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod export_tests {
    use super::*;
    use crate::io::parse_raw_reader;
    use std::io::Cursor;

    fn analysis_plot(format: RawFormat) -> Vec<u8> {
        let mut exporter = RawExporter::new_transient("Transient Analysis");
        exporter.add_voltage("out");
        exporter
            .add_transient_data(&[0.0, 1.0e-9], &[vec![1.0, 2.5]])
            .expect("add shaped transient data");
        let mut bytes = Vec::new();
        exporter
            .write(&mut bytes, format)
            .expect("write the analysis plot");
        bytes
    }

    fn event_timelines() -> Vec<RawEventTimeline> {
        vec![
            RawEventTimeline {
                kind: RawEventKind::Digital,
                node_name: "clk".to_string(),
                times: vec![0.0, 2.5e-10, 7.0e-10],
                values: vec![9.0, 1.0, 12.0],
                hdl_time_precision: None,
            },
            RawEventTimeline {
                kind: RawEventKind::Real,
                node_name: "vctrl".to_string(),
                times: vec![0.0, 5.0e-10],
                values: vec![-1.234_567_890_123_456_7e-3, 9.876_543_210_987_654e6],
                hdl_time_precision: None,
            },
        ]
    }

    #[test]
    fn an_event_plot_declares_a_versioned_plot_name_and_nothing_a_reader_would_execute() {
        let mut bytes = Vec::new();
        write_event_plots(
            &mut bytes,
            std::slice::from_ref(&event_timelines()[0]),
            &[],
            RawFormat::Ascii,
        )
        .expect("write one digital event plot");
        let text = std::str::from_utf8(&bytes).expect("ASCII event plot is UTF-8");
        let lines: Vec<&str> = text.lines().collect();

        assert_eq!(lines[0], "Title: Digital Events (rspice-digital-events/1)");
        // No wall-clock time: one run writes the same bytes on every run.
        assert_eq!(lines[1], "Date: Generated by RSpice");
        assert_eq!(
            lines[2],
            "Plotname: Digital Events (rspice-digital-events/1)"
        );
        assert_eq!(lines[3], "Flags: real");
        assert_eq!(lines[4], "No. Variables: 2");
        assert_eq!(lines[5], "No. Points: 3");
        assert_eq!(lines[6], "Variables:");
        assert_eq!(lines[7], "\t0\ttime\ttime");
        assert_eq!(lines[8], "\t1\tD(clk)\tdigital");
        assert_eq!(lines[9], "Values:");
        // ngspice executes any `Command:` line that is not its own, so an
        // extension must not carry its version there.
        assert!(
            !lines.iter().any(|line| line.starts_with("Command:")),
            "an event plot must not write a Command: line"
        );
    }

    #[test]
    fn appended_event_plots_leave_the_analysis_plot_exactly_as_written() {
        for format in [RawFormat::Binary, RawFormat::Ascii] {
            let alone = analysis_plot(format);
            let mut events = Vec::new();
            write_event_plots(&mut events, &event_timelines(), &[], format)
                .expect("write the event plots on their own");

            let mut combined = analysis_plot(format);
            write_event_plots(&mut combined, &event_timelines(), &[], format)
                .expect("append the event plots");

            // The event writer contributes its own plots and nothing else: no
            // separator, no trailing marker, nothing that reaches backwards.
            let mut expected = alone.clone();
            expected.extend_from_slice(&events);
            assert_eq!(combined, expected, "{format:?}");

            // And the reader every existing caller uses still sees the
            // analysis plot, unchanged.
            let single = parse_raw_reader(&mut Cursor::new(combined))
                .expect("the first plot still parses on its own");
            let reference =
                parse_raw_reader(&mut Cursor::new(alone)).expect("reference plot parses");
            assert_eq!(single.header.no_points, reference.header.no_points);
            assert_eq!(single.header.no_variables, reference.header.no_variables);
            assert_eq!(
                single.waveforms[0].y, reference.waveforms[0].y,
                "{format:?}"
            );
            assert_eq!(
                single.waveforms[1].y, reference.waveforms[1].y,
                "{format:?}"
            );
        }
    }

    #[test]
    fn event_plot_times_and_values_survive_both_encodings_exactly() {
        for format in [RawFormat::Binary, RawFormat::Ascii] {
            let mut bytes = analysis_plot(format);
            write_event_plots(&mut bytes, &event_timelines(), &[], format)
                .expect("append the event plots");

            let file = crate::io::parse_raw_plots_bytes_with_limits(
                &bytes,
                crate::resource::ResourceLimits::default(),
            )
            .expect("parse every plot");
            assert_eq!(file.plots.len(), 3, "{format:?}");

            for (plot, timeline) in file.plots.iter().skip(1).zip(event_timelines()) {
                assert_eq!(
                    plot.header.plotname,
                    timeline.kind.plot_name(),
                    "{format:?}"
                );
                assert_eq!(
                    plot.variables[1].name,
                    timeline.kind.variable_name(&timeline.node_name),
                    "{format:?}"
                );
                assert_eq!(
                    plot.variables[1].var_type,
                    timeline.kind.variable_type().as_str(),
                    "{format:?}"
                );
                assert_eq!(plot.waveforms[0].y, timeline.times, "{format:?}");
                assert_eq!(plot.waveforms[1].y, timeline.values, "{format:?}");
            }
        }
    }

    #[test]
    fn a_timeline_a_reader_could_not_bound_is_refused_before_anything_is_written() {
        let unwritable = [
            RawEventTimeline {
                kind: RawEventKind::Digital,
                node_name: "quiet".to_string(),
                times: Vec::new(),
                values: Vec::new(),
                hdl_time_precision: None,
            },
            RawEventTimeline {
                kind: RawEventKind::Digital,
                node_name: "two words".to_string(),
                times: vec![0.0],
                values: vec![1.0],
                hdl_time_precision: None,
            },
            RawEventTimeline {
                kind: RawEventKind::Real,
                node_name: "vctrl".to_string(),
                times: vec![0.0, 1.0e-9],
                values: vec![1.0],
                hdl_time_precision: None,
            },
        ];

        for timeline in unwritable {
            let mut bytes = Vec::new();
            let error = write_event_plots(&mut bytes, &[timeline], &[], RawFormat::Ascii)
                .expect_err("an unreadable event plot must not be written");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(bytes.is_empty(), "refusal must not leave a partial plot");
        }
    }

    /// The `Flags:` line of one plot written by [`write_raw_plot`] over
    /// `scale`, with one signal of `signal`, and the plot read back when the
    /// reader admits it (it refuses a NaN).
    fn written_plot(
        format: RawFormat,
        complex: bool,
        logarithmic: bool,
        scale: &[Value],
        signal: &[(Value, Value)],
    ) -> (String, Option<crate::io::ltspice_raw::RawWaveformData>) {
        let variables = [("frequency", "frequency"), ("V(out)", "voltage")];
        let layout = RawPlotLayout {
            title: "flags",
            date: "now",
            plot_name: "AC Analysis",
            options: &[],
            complex,
            logarithmic,
            variables: &variables,
            points: scale.len(),
        };
        let mut bytes = Vec::new();
        write_raw_plot(
            &mut bytes,
            &layout,
            format,
            write_raw_exponent,
            |point, variable| match variable {
                0 => (scale[point], 0.0),
                _ => signal[point],
            },
        )
        .expect("write the plot");
        let flags = bytes
            .split(|byte| *byte == b'\n')
            .find_map(|line| line.strip_prefix(b"Flags: "))
            .map(|flags| String::from_utf8(flags.to_vec()).expect("flags are UTF-8"))
            .expect("the plot has a Flags: line");
        (flags, parse_raw_reader(&mut Cursor::new(bytes)).ok())
    }

    #[test]
    fn a_plot_longer_than_what_is_written_at_once_keeps_every_value() {
        let points = GATHERED_BYTES / 8 + 3;
        let scale: Vec<f64> = (0..points).map(|point| point as f64).collect();
        let signal: Vec<_> = scale.iter().map(|at| (0.5 - at, 0.25 * at)).collect();
        for complex in [false, true] {
            let (_, parsed) = written_plot(RawFormat::Binary, complex, false, &scale, &signal);
            let parsed = parsed.expect("read the plot back");
            assert_eq!(parsed.waveforms[1].x, scale);
            let real: Vec<_> = signal.iter().map(|value| value.0).collect();
            assert_eq!(parsed.waveforms[1].y, real);
            let imaginary = complex.then(|| signal.iter().map(|value| value.1).collect());
            assert_eq!(parsed.waveforms[1].y_imag, imaginary);
        }
    }

    #[test]
    fn flags_carry_what_ltspice_readers_need_to_decode_the_values() {
        let adjacent = f64::from_bits(1.0_f64.to_bits() + 1);
        for (format, rising, falling, complex) in [
            (
                RawFormat::Binary,
                "real forward double",
                "real double",
                ["complex forward log", "complex forward"],
            ),
            (RawFormat::Ascii, "real", "real", ["complex log", "complex"]),
        ] {
            // Real binary values are doubles, which LTspice's readers decode
            // as doubles only on `double`; a binary scale that never
            // decreases, repeated samples included, is `forward`. ASCII says
            // neither, since no reader decodes text by them and ngspice warns
            // on both, and its text keeps every bit all the same.
            let (flags, parsed) = written_plot(
                format,
                false,
                false,
                &[0.0, 1.0e-9, 1.0e-9, 2.0e-9],
                &[(adjacent, 0.0), (-0.0, 0.0), (1.0e-300, 0.0), (-7.5, 0.0)],
            );
            assert_eq!(flags, rising, "{format:?}");
            let parsed = parsed.expect("read the plot back");
            assert_eq!(parsed.header.is_double, format == RawFormat::Binary);
            let bits = |values: &[f64]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
            assert_eq!(
                bits(&parsed.waveforms[1].y),
                bits(&[adjacent, -0.0, 1.0e-300, -7.5])
            );

            // A DC sweep stepped downward, or a scale with a NaN, is not.
            for scale in [[5.0, 2.5, 0.0], [0.0, f64::NAN, 2.0]] {
                let (flags, _) = written_plot(format, false, false, &scale, &[(1.0, 0.0); 3]);
                assert_eq!(flags, falling, "{format:?} {scale:?}");
            }

            // A log sweep says `log` when the caller knows it; complex values
            // are pairs of doubles to every reader and carry no `double`.
            let signal = [(1.0, -0.0), (adjacent, -2.5e-12)];
            for (logarithmic, expected) in [true, false].into_iter().zip(complex) {
                let (flags, parsed) =
                    written_plot(format, true, logarithmic, &[1.0, 1.0e3], &signal);
                assert_eq!(flags, expected, "{format:?}");
                let parsed = parsed.expect("read the plot back");
                assert!(parsed.header.is_complex);
                assert_eq!(bits(&parsed.waveforms[1].y), bits(&[1.0, adjacent]));
                assert_eq!(
                    bits(
                        parsed.waveforms[1]
                            .y_imag
                            .as_deref()
                            .expect("imaginary part")
                    ),
                    bits(&[-0.0, -2.5e-12])
                );
            }
            let (flags, _) = written_plot(format, true, true, &[1.0e3, 1.0], &signal);
            assert_eq!(flags, "complex log", "{format:?}");
        }
    }

    #[test]
    fn xyce_ascii_export_uses_vertical_layout_and_roundtrips() {
        let mut exporter = RawExporter::new_transient("Xyce ASCII regression");
        exporter.add_voltage("1");
        exporter.add_current("R1");
        exporter
            .add_transient_data(&[0.0, 1.0], &[vec![0.0, 1.0], vec![-0.0, 1.0]])
            .expect("add shaped transient data");

        let mut bytes = Vec::new();
        exporter
            .write_xyce_ascii(&mut bytes)
            .expect("write Xyce-layout ASCII RAW");
        let text = std::str::from_utf8(&bytes).expect("ASCII RAW is UTF-8");
        assert!(text.contains(
            "Values:\n0\t0.00000000e0\n\t0.00000000e0\n\t-0.00000000e0\n\n1\t1.00000000e0"
        ));

        let parsed = parse_raw_reader(&mut Cursor::new(bytes))
            .expect("parse exported Xyce-layout ASCII RAW");
        assert!(!parsed.header.is_binary);
        assert_eq!(parsed.header.no_variables, 3);
        assert_eq!(parsed.header.no_points, 2);
        assert_eq!(
            parsed
                .variables
                .iter()
                .map(|variable| variable.name.as_str())
                .collect::<Vec<_>>(),
            ["time", "V(1)", "I(R1)"]
        );
        assert_eq!(parsed.waveforms[0].y, [0.0, 1.0]);
        assert_eq!(parsed.waveforms[1].y, [0.0, 1.0]);
        assert_eq!(parsed.waveforms[2].y, [-0.0, 1.0]);
    }
}

//! Process-level logging and correlation metadata.

use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rspice_simulation::engine_log::{
    WarningLimiter, WarningVerdict, last_warning, with_canonical_metadata, with_canonical_target,
};

use crate::cli::{CliError, LogFormat};

static MACHINE_DIAGNOSTICS: OnceLock<bool> = OnceLock::new();

static RUN_ID: OnceLock<String> = OnceLock::new();

/// Correlation identifier shared by logs, fatal diagnostics, and run summaries.
pub fn run_id() -> &'static str {
    RUN_ID.get_or_init(|| {
        let epoch_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        format!("{:x}-{epoch_nanos:x}", std::process::id())
    })
}

/// Select one stderr grammar for nonfatal and fatal process diagnostics.
pub fn set_machine_diagnostics(enabled: bool) {
    let _ = MACHINE_DIAGNOSTICS.set(enabled);
}

pub(crate) fn machine_diagnostics() -> bool {
    MACHINE_DIAGNOSTICS.get().copied().unwrap_or(false)
}

pub fn diagnostic(code: &str, line: Option<usize>, message: impl std::fmt::Display) {
    if MACHINE_DIAGNOSTICS.get().copied().unwrap_or(false) {
        crate::console::diagnostic_line(format_args!(
            "{}",
            envelope(
                "rspice.diagnostic",
                serde_json::json!({
                    "diagnostic": { "code": code, "line": line, "message": message.to_string() },
                })
            )
        ));
    } else {
        crate::console::diagnostic_line(format_args!("{message}"));
    }
}

/// Nonfatal compiler diagnostics use the same stderr grammar as other process
/// diagnostics, retaining their source ranges and severity in JSON records.
pub fn compiler_diagnostic(diagnostic: &rspice_veriloga::SourceCompileDiagnostic) {
    if MACHINE_DIAGNOSTICS.get().copied().unwrap_or(false) {
        crate::console::diagnostic_line(format_args!(
            "{}",
            envelope(
                "rspice.diagnostic",
                serde_json::json!({"diagnostic": diagnostic})
            )
        ));
    } else {
        compiler_diagnostic_text(diagnostic);
    }
}

pub fn compiler_diagnostic_text(diagnostic: &rspice_veriloga::SourceCompileDiagnostic) {
    crate::console::diagnostic_line(format_args!("{diagnostic}"));
    if let Some(excerpt) = source_excerpt(diagnostic) {
        crate::console::diagnostic_line(format_args!("{excerpt}"));
    }
}

/// The source line a diagnostic is about, numbered, with a marker under its
/// column, when the line can be read from its file.
fn source_excerpt(diagnostic: &rspice_veriloga::SourceCompileDiagnostic) -> Option<String> {
    static FILES: OnceLock<Mutex<std::collections::HashMap<String, Option<String>>>> =
        OnceLock::new();
    let path = diagnostic.path.as_deref()?;
    let number = diagnostic.line.filter(|line| *line > 0)?;
    let mut files = FILES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let text = files
        .entry(path.to_owned())
        .or_insert_with(|| std::fs::read_to_string(path).ok())
        .as_deref()?;
    let line = text.lines().nth(number - 1)?.trim_end();
    let gutter = number.to_string();
    let mut excerpt = format!("  {gutter} | {line}");
    if let Some(column) = diagnostic.column.filter(|column| *column > 0) {
        // Tabs stay tabs, so the marker lines up however they are shown.
        let indent = line
            .chars()
            .take(column - 1)
            .map(|c| if c == '\t' { '\t' } else { ' ' })
            .collect::<String>();
        excerpt.push_str(&format!("\n  {} | {indent}^", " ".repeat(gutter.len())));
    }
    Some(excerpt)
}

/// Add version and process correlation to a command's existing JSON fields.
pub fn envelope(schema: &str, payload: serde_json::Value) -> serde_json::Value {
    versioned_envelope(schema, 1, payload)
}

/// [`envelope`] for a schema whose fields have changed shape since version 1.
pub fn versioned_envelope(
    schema: &str,
    version: u32,
    mut payload: serde_json::Value,
) -> serde_json::Value {
    if let Some(object) = payload.as_object_mut() {
        object.insert("schema".into(), schema.into());
        object.insert("schema_version".into(), version.into());
        object.insert("run_id".into(), run_id().into());
        crate::commands::run::campaign::attach_job(object);
        object.insert(
            "tool".into(),
            serde_json::json!({
                "name": "rspice", "version": env!("CARGO_PKG_VERSION"),
                "target": env!("RSPICE_BUILD_TARGET"), "profile": env!("RSPICE_BUILD_PROFILE"),
                "commit": env!("RSPICE_BUILD_COMMIT"),
            }),
        );
    }
    payload
}

/// Initialize the process logger once using the requested production format.
pub fn init(level: Option<&str>, format: LogFormat) -> Result<(), CliError> {
    let config_error = |error: crate::cli::config::ConfigError| CliError::ConfigError {
        message: error.to_string(),
    };
    // Select the filter before parsing it: environment module directives and
    // regexes must not weaken an explicit CLI level or --verbose override.
    let filter = match level {
        Some(level) => level.to_owned(),
        None => crate::cli::config::text_env("RUST_LOG")
            .map_err(config_error)?
            .unwrap_or_else(|| "warn".into()),
    };
    // env_logger's compatibility parser prints warnings directly to stderr and
    // silently discards invalid directives. Validate with its underlying parser
    // first so malformed filters use the selected CLI diagnostic format.
    env_filter::Builder::new()
        .try_parse(&filter)
        .map_err(|error| CliError::ConfigError {
            message: format!("Invalid RUST_LOG filter {filter:?}: {error}"),
        })?;
    let mut builder = env_logger::Builder::new();
    builder.parse_filters(&filter);
    if let Some(style) = crate::cli::config::text_env("RUST_LOG_STYLE").map_err(config_error)? {
        if !matches!(style.as_str(), "auto" | "always" | "never") {
            return Err(CliError::ConfigError {
                message: format!(
                    "Invalid RUST_LOG_STYLE={style:?}: expected auto, always, or never"
                ),
            });
        }
        builder.parse_write_style(&style);
    }

    if format == LogFormat::Json {
        format_json(&mut builder);
    }

    let inner = builder.build();
    let max_level = inner.filter();
    log::set_boxed_logger(Box::new(LimitedLogger {
        inner,
        warnings: Mutex::new(WarningLimiter::default()),
    }))
    .map(|()| log::set_max_level(max_level))
    .map_err(|error| CliError::InternalError {
        message: format!("failed to initialize diagnostic logging: {error}"),
    })
}

/// Write each record as one JSON object on a line of its own.
fn format_json(builder: &mut env_logger::Builder) {
    builder.format(move |buffer, record| {
        use std::io::Write as _;

        let timestamp = buffer.timestamp_millis().to_string();
        let thread = std::thread::current();
        let payload = serde_json::json!({
            "timestamp": timestamp,
            "level": record.level().as_str(),
            "target": record.target(),
            "module": record.module_path(),
            "file": record.file(),
            "line": record.line(),
            "message": record.args().to_string(),
            "process_id": std::process::id(),
            "thread": thread.name(),
        });
        serde_json::to_writer(&mut *buffer, &envelope("rspice.log", payload))
            .map_err(std::io::Error::other)?;
        writeln!(buffer)
    });
}

/// The process logger: `env_logger`'s filter and format, with each call site
/// held to the engine's warning limit for the life of the command, as a
/// studio run's Console is.
///
/// Records are filtered and written under their canonical target and module
/// path, so a `RUST_LOG` directive and a log line, text or JSON, name an engine
/// module the same way whichever crate of the engine's family holds it.
struct LimitedLogger {
    inner: env_logger::Logger,
    warnings: Mutex<WarningLimiter>,
}

impl log::Log for LimitedLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        with_canonical_metadata(metadata, |metadata| self.inner.enabled(metadata))
    }

    fn log(&self, record: &log::Record<'_>) {
        with_canonical_target(record, |record| self.log_canonical(record));
    }

    fn flush(&self) {
        self.inner.flush();
    }
}

impl LimitedLogger {
    /// Filter, limit and write a record already under its canonical target.
    fn log_canonical(&self, record: &log::Record<'_>) {
        use log::Log as _;

        if !self.inner.matches(record) {
            return;
        }
        let verdict = self
            .warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .judge(record);
        match verdict {
            WarningVerdict::Show => self.inner.log(record),
            WarningVerdict::ShowLast => {
                let message = last_warning(record.args());
                self.inner.log(
                    &log::Record::builder()
                        .level(record.level())
                        .target(record.target())
                        .module_path(record.module_path())
                        .file(record.file())
                        .line(record.line())
                        .args(format_args!("{message}"))
                        .build(),
                );
            }
            WarningVerdict::Withhold => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_id_is_stable_and_nonempty_within_the_process() {
        let first = run_id();
        let second = run_id();
        assert!(!first.is_empty());
        assert_eq!(first, second);
    }

    /// What the JSON format wrote, shared with the test reading it back.
    #[derive(Clone, Default)]
    struct Written(std::sync::Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Written {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A record from another crate of the engine's family is filtered and
    /// written under the `rspice_core` target and module the same module has
    /// in `rspice_core`.
    #[test]
    fn json_logs_name_an_engine_module_by_its_canonical_target() {
        let written = Written::default();
        let mut builder = env_logger::Builder::new();
        builder.parse_filters("warn,rspice_core::netlist=info");
        format_json(&mut builder);
        builder.target(env_logger::Target::Pipe(Box::new(written.clone())));
        let logger = LimitedLogger {
            inner: builder.build(),
            warnings: Mutex::new(WarningLimiter::default()),
        };

        let info = |target: &'static str| {
            log::Metadata::builder()
                .level(log::Level::Info)
                .target(target)
                .build()
        };
        assert!(log::Log::enabled(
            &logger,
            &info("rspice_core_netlist::netlist::parser")
        ));
        assert!(!log::Log::enabled(
            &logger,
            &info("rspice_core_devices::device::diode")
        ));

        for target in [
            "rspice_core_netlist::netlist::parser",
            "rspice_core::netlist::parser",
            "rspice_core_devices::device::diode",
        ] {
            log::Log::log(
                &logger,
                &log::Record::builder()
                    .level(log::Level::Info)
                    .target(target)
                    .module_path(Some(target))
                    .args(format_args!("Loading netlist"))
                    .build(),
            );
        }

        let text = String::from_utf8(written.0.lock().unwrap().clone()).unwrap();
        let records: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("each line is one JSON record"))
            .collect();
        // The device record is held to the default `warn`, as `rspice_core`'s
        // own device modules are.
        assert_eq!(records.len(), 2, "{text}");
        for record in &records {
            assert_eq!(record["schema"], "rspice.log");
            assert_eq!(record["schema_version"], 1);
            assert_eq!(record["run_id"], run_id());
            assert_eq!(record["tool"]["name"], "rspice");
            assert_eq!(record["target"], "rspice_core::netlist::parser");
            assert_eq!(record["module"], "rspice_core::netlist::parser");
            assert_eq!(record["message"], "Loading netlist");
        }
    }
}

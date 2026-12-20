//! Scaffolding shared by the CLI integration-test binaries.
//!
//! Every test here drives the packaged `rspice` binary and reads what it
//! wrote, so each one needs an isolated directory, the fixture deck root, and
//! a JSON reader. Those had been copied into each test file, which is how
//! several copies of "isolated" came to mean different things: some removed
//! the directory when the test ended and some leaked it into the temporary
//! directory, and several composed a name with no per-call serial, so two
//! tests using one tag in one binary shared a directory and raced.
//!
//! Each test binary compiles this module and uses the part it needs, so an
//! item unused by one binary is not unused by the suite. That is what the
//! `dead_code` allowances below say; there is no crate- or module-scope
//! allowance.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

/// A directory that exists for one test and is removed when it ends.
pub struct TestDirectory(PathBuf);

impl TestDirectory {
    // Callers use `test_dir`; the constructor is private to this module.
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        // `CARGO_CRATE_NAME` is this test binary's own name, so two binaries
        // running the same tag concurrently cannot collide either.
        let path = std::env::temp_dir().join(format!(
            "rspice_{}_{}_{tag}_{serial}",
            env!("CARGO_CRATE_NAME"),
            std::process::id()
        ));
        std::fs::create_dir_all(&path)
            .unwrap_or_else(|error| panic!("create test directory {}: {error}", path.display()));
        Self(path)
    }

    // Callers that hold the directory by value use `Deref` instead.
    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.0
    }

    // Callers that build one path use `Deref` to `Path::join` instead.
    #[allow(dead_code)]
    pub fn join(&self, path: impl AsRef<Path>) -> PathBuf {
        self.0.join(path)
    }
}

impl std::ops::Deref for TestDirectory {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TestDirectory {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An isolated directory for one test, named after this binary and `tag`.
///
/// The name carries the test binary, the process id, the caller's tag, and a
/// process-wide serial, so two tests in one binary, two binaries in one suite
/// run, and two suite runs on one machine never share a directory.
// Not every test binary creates directories.
#[allow(dead_code)]
pub fn test_dir(tag: &str) -> TestDirectory {
    TestDirectory::new(tag)
}

/// A checked-in regression deck, by file name.
// Not every test binary reads a checked-in deck.
#[allow(dead_code)]
pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("audit_regressions")
        .join(name)
}

/// One JSON artifact the CLI published, parsed.
// Not every test binary reads a JSON artifact.
#[allow(dead_code)]
pub fn read_json(path: &Path) -> serde_json::Value {
    let bytes =
        std::fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

/// Read numeric records while validating optional final table metadata.
#[allow(dead_code)]
pub fn read_numeric_csv(path: &Path) -> (Vec<String>, Vec<Vec<Option<f64>>>) {
    let text = std::fs::read_to_string(path).unwrap();
    let mut reader =
        csv::ReaderBuilder::new().from_reader(delimited_data_text(&text, b',').as_bytes());
    let headers = reader
        .headers()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record.unwrap();
        let fields = record.iter().collect::<Vec<_>>();
        rows.push(
            fields
                .into_iter()
                .map(|field| (!field.is_empty()).then(|| field.parse().expect("numeric field")))
                .collect(),
        );
    }
    (headers, rows)
}

/// Keep the exact header/sample text for format and numerical assertions,
/// consuming only a validated, unique final metadata record.
#[allow(dead_code)]
pub fn delimited_data_text(text: &str, delimiter: u8) -> &str {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .from_reader(text.as_bytes());
    let headers = reader
        .headers()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut end = None;
    for record in reader.records() {
        assert!(end.is_none(), "table metadata must be unique and final");
        let record = record.unwrap();
        let fields = record.iter().collect::<Vec<_>>();
        if rspice_formats::delimited::metadata::parse_table_record(&headers, &fields)
            .unwrap()
            .is_some()
        {
            end = Some(usize::try_from(record.position().unwrap().byte()).unwrap());
        } else {
            assert_eq!(fields.len(), headers.len(), "ragged delimited data record");
        }
    }
    &text[..end.unwrap_or(text.len())]
}

/// One numeric column of a CSV the CLI wrote, by case-insensitive header.
// Not every test binary reads a CSV column.
#[allow(dead_code)]
pub fn csv_column(csv: &str, name: &str) -> Vec<f64> {
    let mut lines = delimited_data_text(csv, b',').lines();
    let header = lines.next().expect("CSV header");
    let index = header
        .split(',')
        .position(|column| column.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("missing column {name} in {header}"));
    lines
        .map(|line| {
            line.split(',')
                .nth(index)
                .expect("CSV cell")
                .parse()
                .expect("numeric CSV value")
        })
        .collect()
}

/// One named signal of a JSON table the CLI wrote.
// Not every test binary reads a JSON table.
#[allow(dead_code)]
pub fn column<'a>(table: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    table["signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|column| column["name"] == name)
        .unwrap_or_else(|| panic!("missing {name}: {table}"))
}

/// `rspice <args>`.
// Each test binary drives the CLI through the one helper its cases need.
#[allow(dead_code)]
pub fn run_rspice(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(args)
        .output()
        .expect("run rspice")
}

/// `rspice --quiet <args>`.
#[allow(dead_code)]
pub fn quiet(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("--quiet")
        .args(args)
        .output()
        .unwrap()
}

/// `rspice --quiet <args>`, which must succeed.
#[allow(dead_code)]
pub fn quiet_ok(args: &[&str]) {
    let output = quiet(args);
    assert!(
        output.status.success(),
        "rspice {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `rspice --quiet --error-format json <args>`.
#[allow(dead_code)]
pub fn quiet_json_errors(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json"])
        .args(args)
        .output()
        .unwrap()
}

/// Assert the CLI exited successfully, showing its stderr if not.
#[allow(dead_code)]
pub fn passed(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Require one final typed error preceded only by correlated diagnostics.
#[allow(dead_code)]
pub fn error_after_warnings(output: &Output, expected: &[&str]) -> serde_json::Value {
    let records = std::str::from_utf8(&output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    let (error, warnings) = records.split_last().expect("a final diagnostic");
    assert!(error["run_id"].as_str().is_some_and(|id| !id.is_empty()));
    for warning in warnings {
        assert_eq!(warning["schema"], "rspice.diagnostic", "{warning}");
        assert!(warning["diagnostic"]["code"].is_string(), "{warning}");
        assert!(warning.get("error").is_none(), "{warning}");
        assert_eq!(warning["run_id"], error["run_id"]);
        assert_eq!(warning["tool"], error["tool"]);
    }
    for code in expected {
        assert_eq!(
            warnings
                .iter()
                .filter(|w| w["diagnostic"]["code"] == *code)
                .count(),
            1,
            "{records:?}"
        );
    }
    assert_eq!(error["error"]["exit_code"], output.status.code().unwrap());
    error.clone()
}

/// The one JSON diagnostic document a failing `--error-format json` run
/// wrote to stderr.
#[allow(dead_code)]
pub fn stderr_document(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stderr).unwrap_or_else(|error| {
        panic!(
            "stderr must be exactly one JSON document: {error}; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// `rspice --quiet run <deck> -o <output> -f <format>`.
#[allow(dead_code)]
pub fn run_to(deck: &Path, output: &Path, format: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "run"])
        .arg(deck)
        .arg("-o")
        .arg(output)
        .args(["-f", format])
        .output()
        .unwrap()
}

/// [`run_to`] a JSON result.
#[allow(dead_code)]
pub fn run_to_json(deck: &Path, output: &Path) -> Output {
    run_to(deck, output, "json")
}

/// `rspice --quiet convert <input> <output> --to <format> <flags>`.
#[allow(dead_code)]
pub fn convert_with_flags(input: &Path, output: &Path, format: &str, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "convert"])
        .arg(input)
        .arg(output)
        .args(["--to", format])
        .args(flags)
        .output()
        .unwrap()
}

/// `rspice --quiet --error-format json convert <input> <output> --to json`.
#[allow(dead_code)]
pub fn convert_to_json(input: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "convert"])
        .arg(input)
        .arg(output)
        .args(["--to", "json"])
        .output()
        .unwrap()
}

/// Convert `source` to `destination` as `format`, which must succeed.
#[allow(dead_code)]
pub fn convert(source: &Path, destination: &Path, format: &str) {
    let output = convert_with_flags(source, destination, format, &[]);
    assert!(output.status.success(), "{output:?}");
}

/// `rspice --quiet compare <result> <golden> --json <flags>`.
#[allow(dead_code)]
pub fn compare(result: &Path, golden: &Path, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "compare"])
        .arg(result)
        .arg(golden)
        .arg("--json")
        .args(flags)
        .output()
        .unwrap()
}

/// The CLI refused a value that would underflow its output format.
// Not every test binary writes a precision-limited format.
#[allow(dead_code)]
pub fn assert_underflow(result: Output) {
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("underflow"),
        "{result:?}"
    );
}

/// Where an axis run commits the manifest that names its complete coordinate
/// set, and where it publishes the coordinate schema union.
///
/// These two are the only artifact names a test composes for itself, because
/// they are how it finds what the run published. Everything else a coordinate
/// published is read out of the run-set manifest rather than derived a second
/// time from the plan and the coordinate-tag sanitizer, which is how a test's
/// idea of a file name used to drift from the production one.
// Not every test binary runs an axis deck.
#[allow(dead_code)]
pub fn axis_run_set_path(requested: &Path) -> PathBuf {
    sibling_json(requested, "run_set")
}

// Not every test binary runs an axis deck.
#[allow(dead_code)]
pub fn axis_schema_manifest_path(requested: &Path) -> PathBuf {
    sibling_json(requested, "step_schema")
}

/// `<requested stem>.<tag>.json` beside `requested`.
pub fn sibling_json(requested: &Path, tag: &str) -> PathBuf {
    let stem = requested
        .file_stem()
        .expect("output stem")
        .to_string_lossy();
    requested.with_file_name(format!("{stem}.{tag}.json"))
}

/// One coordinate of an axis run, exactly as the run-set manifest names it.
#[derive(Debug)]
pub struct AxisCoordinate {
    // Read by the tests that assert on coordinate identity, not by all of
    // them; the manifest declares all four and this type carries all four.
    #[allow(dead_code)]
    pub coordinate_id: String,
    pub ordinal: usize,
    pub tag: String,
    /// Artifacts this coordinate published, in publication order.
    pub artifacts: Vec<PathBuf>,
    /// The results stores its transients left, one directory beside each
    /// transient artifact.
    pub stores: Vec<PathBuf>,
}

impl AxisCoordinate {
    /// The single artifact this coordinate published.
    // Not every test binary runs a one-analysis axis deck.
    #[allow(dead_code)]
    pub fn only_artifact(&self) -> &Path {
        match self.artifacts.as_slice() {
            [artifact] => artifact,
            other => panic!(
                "coordinate {} published {} artifacts, not one: {other:?}",
                self.tag,
                other.len()
            ),
        }
    }

    /// The artifact this coordinate published for one analysis identity.
    // Not every test binary runs a multi-analysis axis deck.
    #[allow(dead_code)]
    pub fn artifact(&self, analysis_tag: &str) -> &Path {
        self.artifacts
            .iter()
            .find(|artifact| {
                artifact
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(&format!(".{analysis_tag}.")))
            })
            .unwrap_or_else(|| {
                panic!(
                    "coordinate {} published no {analysis_tag} artifact: {:?}",
                    self.tag, self.artifacts
                )
            })
    }
}

/// The transaction manifest an axis run commits after every coordinate
/// artifact: a reader that finds it knows every artifact it names is present
/// and complete.
#[derive(Debug)]
pub struct AxisRunSet {
    // Read by the tests that assert which axes a deck declared.
    #[allow(dead_code)]
    pub axes: Vec<String>,
    pub coordinates: Vec<AxisCoordinate>,
}

impl AxisRunSet {
    /// Read the manifest an axis run published beside `requested`.
    // Not every test binary runs an axis deck.
    #[allow(dead_code)]
    pub fn read(requested: &Path) -> Self {
        Self::try_read(requested).unwrap_or_else(|| {
            panic!(
                "no run-set manifest at {}",
                axis_run_set_path(requested).display()
            )
        })
    }

    /// The manifest, when the run committed one. A failed or cancelled axis
    /// run commits nothing, so its absence is the evidence that no coordinate
    /// set was published.
    // Not every test binary runs an axis deck.
    #[allow(dead_code)]
    pub fn try_read(requested: &Path) -> Option<Self> {
        let path = axis_run_set_path(requested);
        if !path.exists() {
            return None;
        }
        let document = read_json(&path);
        assert_eq!(
            document["kind"],
            "axis_coordinate_set",
            "{}",
            path.display()
        );
        let directory = path.parent().expect("manifest parent").to_path_buf();
        let coordinates = document["coordinates"]
            .as_array()
            .expect("manifest coordinates")
            .iter()
            .map(|coordinate| AxisCoordinate {
                coordinate_id: coordinate["coordinate_id"]
                    .as_str()
                    .expect("coordinate id")
                    .to_owned(),
                ordinal: usize::try_from(coordinate["ordinal"].as_u64().expect("ordinal"))
                    .expect("ordinal fits"),
                tag: coordinate["tag"]
                    .as_str()
                    .expect("coordinate tag")
                    .to_owned(),
                artifacts: coordinate["artifacts"]
                    .as_array()
                    .expect("coordinate artifacts")
                    .iter()
                    .map(|name| directory.join(name.as_str().expect("artifact name")))
                    .collect(),
                stores: coordinate["stores"]
                    .as_array()
                    .expect("coordinate stores")
                    .iter()
                    .map(|name| directory.join(name.as_str().expect("store name")))
                    .collect(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            coordinates.len(),
            usize::try_from(
                document["coordinate_count"]
                    .as_u64()
                    .expect("coordinate count")
            )
            .expect("coordinate count fits"),
            "the manifest's coordinate count disagrees with its own list"
        );
        Some(Self {
            axes: document["axes"]
                .as_array()
                .expect("manifest axes")
                .iter()
                .map(|axis| axis.as_str().expect("axis kind").to_owned())
                .collect(),
            coordinates,
        })
    }

    /// One coordinate by its one-based ordinal.
    // Not every test binary indexes coordinates.
    #[allow(dead_code)]
    pub fn coordinate(&self, one_based: usize) -> &AxisCoordinate {
        let coordinate = self
            .coordinates
            .get(one_based.checked_sub(1).expect("one-based ordinal"))
            .unwrap_or_else(|| {
                panic!(
                    "the run set has {} coordinates, not {one_based}",
                    self.coordinates.len()
                )
            });
        assert_eq!(coordinate.ordinal, one_based, "manifest ordinals are dense");
        coordinate
    }

    /// Every artifact the set published, in coordinate then publication order.
    // Not every test binary enumerates artifacts.
    #[allow(dead_code)]
    pub fn artifacts(&self) -> Vec<PathBuf> {
        self.coordinates
            .iter()
            .flat_map(|coordinate| coordinate.artifacts.iter().cloned())
            .collect()
    }

    /// Everything a completed axis run leaves in its output directory: every
    /// coordinate artifact and results store, the coordinate schema union, and
    /// this manifest.
    // Not every test binary compares directory contents.
    #[allow(dead_code)]
    pub fn published_files(&self, requested: &Path) -> Vec<PathBuf> {
        let mut files = self.artifacts();
        files.extend(
            self.coordinates
                .iter()
                .flat_map(|coordinate| coordinate.stores.iter().cloned()),
        );
        files.push(axis_schema_manifest_path(requested));
        files.push(axis_run_set_path(requested));
        files.sort();
        files
    }
}

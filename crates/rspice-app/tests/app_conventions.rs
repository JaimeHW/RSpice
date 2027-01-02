//! The application crates' conventions, and the shell's own layering.
//!
//! # Conventions every application crate keeps
//!
//! Each of these reads every source of every application crate: the shell and
//! each `rspice-app-*` crate, discovered under `crates/` and checked against
//! [`KNOWN_APP_CRATES`]. Each fails if it read no source of one, so a crate a
//! scan stops reaching fails instead of passing on nothing.
//!
//! - No source starts with a byte-order mark.
//! - Every module opens with a `//!` header that says what it is.
//! - A module's file sits beside its directory (`foo.rs` beside `foo/`), never
//!   in a `mod.rs`.
//! - Every production dialog states its purpose.
//! - A row painted with words reaches the accessibility tree, or is listed as
//!   debt in [`UNPUBLISHED_PAINTED_ROWS`].
//! - Every peer a feature's context lends is read by a feature.
//! - Every window opened outside RSpice's own goes through the services'
//!   `native_window`, and every crate whose tests can reach it builds it with
//!   the test build's refusal on.
//! - A module is public only where [`PUBLIC_MODULES`] lists it: nowhere in the
//!   shell, and exactly the listed ones in each crate below it.
//!
//! # The shell's layering
//!
//! The crate graph orders the application crates
//! (`tools/ci/check_app_crate_dependencies.py`), and the compiler holds it.
//! Nothing holds the order inside the shell, so this file declares it and
//! fails when a module reaches sideways or upward through `crate::`.
//! [`LAYERS`] orders the shell's top-level modules and [`WORKBENCH_LAYERS`]
//! the modules inside its `workbench`; both orders are checked the same way.
//!
//! Every edge that violates an order today is listed in [`ALLOWED_VIOLATIONS`]
//! or [`ALLOWED_WORKBENCH_VIOLATIONS`]:
//!
//! - A **new** violating edge fails the build.
//! - A listed edge that no longer exists fails the build until its entry is
//!   deleted, so the allowlist cannot rot into a list of problems that no
//!   longer exist.
//!
//! Each entry carries the remediation that retires it.
//!
//! # What counts as a reference
//!
//! An occurrence of `crate::<module>` in a `.rs` file under `src/`, after
//! line comments are stripped. Doc comments describing a relationship are
//! not a dependency, so they are excluded. `use`, type positions, and paths
//! all count equally: the metric tracks coupling, not import style.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Intended layer order, lowest first.
///
/// A module may reference any module in a strictly lower layer. Referencing
/// the same layer or a higher one is a violation: same-layer edges are how
/// cycles reappear, so the ordering is total by construction.
///
/// The ordering encodes the target architecture, not today's reality —
/// [`ALLOWED_VIOLATIONS`] carries the gap between the two.
const LAYERS: &[(&str, u32)] = &[
    // Every other application crate sits below the shell, where the crate
    // graph orders them, so each module here may reference any of them.
    //
    // Locating the production half of a source file that inspects itself.
    // It references nothing, so the bottom layer clears every inbound edge
    // at once.
    ("source_guard", 0),
    // The application shell: `RSpiceApp`, chrome, dialogs, surfaces, and the
    // workflows that mutate them. Its interior is ordered separately by
    // [`WORKBENCH_LAYERS`] — see `workbench_references_respect_the_layer_order`.
    ("workbench", 9),
    // Test-only: whole-application tests of one slice's behaviour, which
    // construct `AppState` or `RSpiceApp` and so sit above the shell.
    ("feature_tests", 10),
];

/// Layer-order violations present in the tree today.
///
/// Do not add entries to unblock new code — a new violation means the code is
/// in the wrong module.
const ALLOWED_VIOLATIONS: &[(&str, &str)] = &[
    // The `common` <-> `workbench` cycle is retired.
    //
    // It could not be broken by moving a module. `workbench` reached for
    // `RSpiceApp` 861 times and `AppState` 356 times, and the workflows in
    // `common` reached back for `AppState` just as hard (project_lifecycle
    // 109, menu_bar 90, project_workflow 62). Hoisting the application root
    // would only have renamed the edge; pushing state down was blocked because
    // `UiSessionState` aggregates the document engines' own session state.
    //
    // The boundary was not describing a real seam, so the two modules were
    // merged: `workbench` is now the whole application shell. 294 upward
    // references became internal. Do not recreate the split.
    //
    // `state -> workbench` is also retired. It started at 39 and was cleared
    // by moving what the project actually persists out of the shell: the
    // engineering-table views (39 -> 37), the page-setup contract and print
    // mappings (-> 16), the schematic visibility policy (-> 9), the hardcopy
    // source-set records (-> 2), and the netlist document (-> 0). The merge
    // briefly reintroduced three via the wasm clock shim, which now sits at
    // layer 0 as `crate::time_compat`.

    // These were recorded as signature-narrowing work — modules reaching up
    // for `RSpiceApp` instead of the state they use. That was wrong about
    // what the edges contain. Only 11 of `schematic`'s references were
    // `AppState`; the bulk were types and functions parked in the shell that
    // belong further down, and no amount of narrowing would have moved them.
    // They are retired by relocating what is misplaced, not by rewriting
    // signatures: the armed-tool lifecycle moved to `state::schematic`
    // (124 -> 102), since it only ever read and wrote `SchematicState`, and
    // the console/log models moved to `crate::diagnostics` (schematic
    // 102 -> 98, simulation 87 -> 60).
    //
    // `schematic -> workbench` retired with the design feature's crate: the
    // schematic binding compiles in rspice-app-design now, which reaches the
    // shell's hubs through its own root. `services -> simulation` retired with
    // it, because the design rule checks' tests, its last reference, moved too.
];

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// File stems of the crate's entry points, read from `Cargo.toml`.
///
/// A `[lib]` or `[[bin]]` root is not a module: it links against the whole
/// crate, declares no position of its own, and nothing can reference it.
/// This used to be the hardcoded pair `lib`/`main`, which silently excluded
/// `src/worker_main.rs` — the `rspice-ui-worker` bin root — and demanded a
/// layer for a file that has no place in the order. Resolving the roots from
/// the manifest that defines them keeps the exemption honest: adding a bin
/// exempts exactly that root, and renaming one cannot leave a stale name
/// behind.
///
/// Only roots sitting directly in `src/` are collected, because those are the
/// only ones the two callers can mistake for a top-level module. Cargo's own
/// defaults — `src/lib.rs` and `src/main.rs`, which need no explicit `path` —
/// are seeded for the same reason.
fn crate_root_stems() -> &'static [String] {
    static ROOTS: OnceLock<Vec<String>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let manifest = fs::read_to_string(&manifest_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", manifest_path.display()));
        let mut stems = vec!["lib".to_owned(), "main".to_owned()];
        let mut section = String::new();
        for line in manifest.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line.to_owned();
                continue;
            }
            if section != "[lib]" && section != "[[bin]]" {
                continue;
            }
            let Some(value) = line
                .strip_prefix("path")
                .map(str::trim_start)
                .and_then(|rest| rest.strip_prefix('='))
            else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            let path = Path::new(value);
            if path.parent() != Some(Path::new("src")) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !stems.iter().any(|known| known == stem) {
                stems.push(stem.to_owned());
            }
        }
        stems
    })
}

fn is_crate_root_stem(stem: &str) -> bool {
    crate_root_stems().iter().any(|root| root == stem)
}

fn rust_sources(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries =
            fs::read_dir(&dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()));
        for entry in entries {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }
    // A root that moved leaves an empty directory or none; either way every
    // check over it would pass on nothing.
    assert!(
        !found.is_empty(),
        "{} holds no Rust source; a scan that reaches nothing passes forever",
        root.display()
    );
    found.sort();
    found
}

/// The application crates every whole-file scan must find: this crate and the
/// fifteen split out of it so far. Discovery may find more, never fewer.
const KNOWN_APP_CRATES: [&str; 16] = [
    "rspice-app",
    "rspice-app-cloud",
    "rspice-app-code",
    "rspice-app-design",
    "rspice-app-hardcopy",
    "rspice-app-models",
    "rspice-app-project",
    "rspice-app-publish",
    "rspice-app-results",
    "rspice-app-runs",
    "rspice-app-services",
    "rspice-app-settings",
    "rspice-app-sheets",
    "rspice-app-simulate",
    "rspice-app-state",
    "rspice-app-workbench",
];

/// Every application crate's `src`: this crate's and each `rspice-app-*`
/// crate's, the model, the services, the run tier, the workbench framework and
/// the features that compile as crates of their own.
///
/// The whole-file conventions below hold in all of them. A module that moves
/// to another application crate keeps its path under that crate's `src` and is
/// read there, so a move neither drops it from a scan nor renames its entries
/// here, and a new application crate is read without an edit. A crate the
/// discovery misses fails here rather than leaving every scan to pass without
/// it.
fn app_src_dirs() -> Vec<PathBuf> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let mut dirs: Vec<PathBuf> = fs::read_dir(crates)
        .unwrap_or_else(|error| panic!("read {}: {error}", crates.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "rspice-app" || name.starts_with("rspice-app-"))
                && path.join("Cargo.toml").is_file()
        })
        .map(|path| path.join("src"))
        .collect();
    dirs.sort();
    let found: BTreeSet<String> = dirs.iter().map(|dir| crate_of(dir)).collect();
    for known in KNOWN_APP_CRATES {
        assert!(
            found.contains(known),
            "application crate {known} was not found under {}; every whole-file \
             scan would pass without reading it",
            crates.display()
        );
    }
    dirs
}

/// The crate a `src` directory belongs to.
fn crate_of(src: &Path) -> String {
    src.parent()
        .and_then(Path::file_name)
        .expect("a crate directory")
        .to_string_lossy()
        .into_owned()
}

/// One application source: the file, its crate and the name a report gives it.
struct AppSource {
    file: PathBuf,
    krate: String,
    shown: String,
}

/// Every Rust source of every application crate.
fn app_sources() -> Vec<AppSource> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    app_src_dirs()
        .iter()
        .flat_map(|root| {
            let krate = crate_of(root);
            rust_sources(root).into_iter().map(move |file| {
                let shown = file
                    .strip_prefix(crates)
                    .unwrap_or(&file)
                    .display()
                    .to_string()
                    .replace('\\', "/");
                AppSource {
                    file,
                    krate: krate.clone(),
                    shown,
                }
            })
        })
        .collect()
}

/// Fails unless `scan` read a source of every discovered application crate,
/// so a crate a scan stops reaching fails instead of passing on nothing.
fn assert_reads_every_app_crate<'a>(scan: &str, read: impl IntoIterator<Item = &'a str>) {
    let read: BTreeSet<&str> = read.into_iter().collect();
    let missed: Vec<String> = app_src_dirs()
        .iter()
        .map(|dir| crate_of(dir))
        .filter(|krate| !read.contains(krate.as_str()))
        .collect();
    assert!(
        missed.is_empty(),
        "{scan} read no source of {}; a scan that reaches nothing there passes forever",
        missed.join(", ")
    );
}

/// The top-level module a source file belongs to.
///
/// The crate roots — `lib.rs` and every `[[bin]]` entry point, resolved by
/// [`crate_root_stems`] — are allowed to see everything, so they belong to no
/// module. Every *other* file sitting directly in `src/` is a module in its
/// own right and is layered like a directory: both the `foo.rs` half of the
/// `foo.rs`-beside-`foo/` convention, and standalone modules such as
/// `output_spec` that have no directory at all.
///
/// This used to return `None` for every root-level file, which meant the
/// `mod.rs`-replacement files — `state.rs`, `simulation.rs`, `workbench.rs`
/// and the rest — had their outbound edges counted nowhere, and a module
/// with no directory escaped the order entirely in both directions.
fn owning_module(root: &Path, file: &Path) -> Option<String> {
    let relative = file.strip_prefix(root).ok()?;
    let mut components = relative.components();
    let first = components.next()?.as_os_str().to_str()?.to_owned();
    if components.next().is_none() {
        let stem = Path::new(&first).file_stem()?.to_str()?;
        if is_crate_root_stem(stem) {
            return None;
        }
        return Some(stem.to_owned());
    }
    Some(first)
}

/// Strip line comments so prose describing a relationship is not counted as
/// one. A `//` inside a string literal costs at most an undercount, which
/// can only make this test more permissive, never falsely red.
fn strip_line_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| match line.find("//") {
            Some(index) => &line[..index],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn count_occurrences(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut count = 0;
    let mut rest = haystack;
    while let Some(index) = rest.find(needle) {
        let after = &rest[index + needle.len()..];
        // Reject a longer identifier: `crate::state` must not match
        // `crate::statement`.
        let boundary = after
            .chars()
            .next()
            .is_none_or(|next| !next.is_alphanumeric() && next != '_');
        if boundary {
            count += 1;
        }
        rest = &rest[index + needle.len()..];
    }
    count
}

/// Reference counts between top-level modules, keyed `(from, to)`.
fn edge_counts() -> BTreeMap<(String, String), usize> {
    let root = src_dir();
    let modules: Vec<&str> = LAYERS.iter().map(|(name, _)| *name).collect();
    let mut edges: BTreeMap<(String, String), usize> = BTreeMap::new();

    for file in rust_sources(&root) {
        let Some(from) = owning_module(&root, &file) else {
            continue;
        };
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        let code = strip_line_comments(&source);
        for to in &modules {
            if *to == from {
                continue;
            }
            let count = count_occurrences(&code, &format!("crate::{to}"));
            if count > 0 {
                *edges.entry((from.clone(), (*to).to_owned())).or_default() += count;
            }
        }
    }
    edges
}

fn layer_of(module: &str) -> u32 {
    LAYERS
        .iter()
        .find(|(name, _)| *name == module)
        .map(|(_, layer)| *layer)
        .unwrap_or_else(|| {
            panic!(
                "module `{module}` has no declared layer.\n\
                 Add it to LAYERS in tests/app_conventions.rs, placing it \
                 strictly above everything it may reference."
            )
        })
}

#[test]
fn every_top_level_module_declares_a_layer() {
    let root = src_dir();
    let entries = fs::read_dir(&root).expect("read src/");
    let mut undeclared = Vec::new();
    let mut checked = 0_usize;
    for entry in entries {
        let path = entry.expect("directory entry").path();
        // A top-level module is either a directory or a `.rs` file sitting
        // directly in `src/`. Checking only directories let `output_spec`
        // sit in the tree with no declared position at all.
        let name = if path.is_dir() {
            path.file_name()
                .and_then(|name| name.to_str())
                .expect("module directory name")
                .to_owned()
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("module file name");
            // Crate roots are entry points, not modules — see
            // `crate_root_stems`.
            if is_crate_root_stem(stem) {
                continue;
            }
            stem.to_owned()
        } else {
            continue;
        };
        checked += 1;
        if !LAYERS.iter().any(|(declared, _)| *declared == name) && !undeclared.contains(&name) {
            undeclared.push(name);
        }
    }
    assert!(
        checked > 0,
        "{} holds no module; a scan that reaches nothing passes forever",
        root.display()
    );
    assert!(
        undeclared.is_empty(),
        "new top-level modules without a declared layer: {undeclared:?}\n\
         Add them to LAYERS in tests/app_conventions.rs. A module with no \
         declared position in the architecture is a module nobody decided \
         the position of."
    );
}

#[test]
fn module_references_respect_the_layer_order() {
    let edges = edge_counts();
    let mut allowed: BTreeSet<(&str, &str)> = ALLOWED_VIOLATIONS.iter().copied().collect();
    assert_eq!(
        allowed.len(),
        ALLOWED_VIOLATIONS.len(),
        "ALLOWED_VIOLATIONS contains a duplicate (from, to) pair"
    );

    let mut new_violations = Vec::new();

    for ((from, to), count) in &edges {
        if layer_of(from) > layer_of(to) {
            continue;
        }
        if !allowed.remove(&(from.as_str(), to.as_str())) {
            new_violations.push(format!(
                "  {from} -> {to} ({count} references, layer {} -> layer {})",
                layer_of(from),
                layer_of(to)
            ));
        }
    }

    // Entries left over describe edges that no longer exist. Deleting them
    // is the point of the exercise, so the allowlist must be kept honest.
    let retired: Vec<String> = allowed
        .iter()
        .map(|(from, to)| format!("  {from} -> {to}"))
        .collect();

    let mut failures = String::new();
    if !new_violations.is_empty() {
        failures.push_str(&format!(
            "\nNew layer-order violations:\n{}\n\
             This code reaches sideways or upward through the architecture. \
             Move it to a module that sits above what it needs, or take the \
             state it uses as a parameter instead of reaching for it.\n",
            new_violations.join("\n")
        ));
    }
    if !retired.is_empty() {
        failures.push_str(&format!(
            "\nAllowlist entries for edges that no longer exist:\n{}\n\
             Delete them from ALLOWED_VIOLATIONS in \
             tests/app_conventions.rs.\n",
            retired.join("\n")
        ));
    }
    assert!(failures.is_empty(), "{failures}");
}

// =============================================================================
// The interior of `workbench`
// =============================================================================

/// Intended order inside the shell's `workbench`, lowest first. Position is
/// the rank.
///
/// Only the shell's own modules are ranked. The workbench framework and the
/// features keep the paths they had here, but in crates of their own, and the
/// crate graph orders those.
///
/// Unlike [`LAYERS`], this order is total: a module may reference anything
/// earlier in this list and nothing at or after it. Ties are what let a cycle
/// hide inside a layer, and one has hidden in this interior before.
const WORKBENCH_LAYERS: &[&str] = &[
    // Whether the system runs a contrast theme, and the colours it set. It
    // names nothing of the shell.
    "system_contrast",
    // The workbench session's tests. The session is the workbench
    // framework's, and the tests name only lower crates.
    "state",
    // The logging defaults the native entry points share.
    "logging",
    // The link the system starts RSpice with, which is handed to the window
    // that runs. It names nothing of the shell.
    "start_link",
    // The window a desktop dialog belongs to. It names nothing of the shell.
    "dialog_owner",
    // The command vocabulary: what commands exist, their portable identity,
    // and the label a menu shows. Shortcut profiles, preferences, and the
    // artifact writers name a command without reaching the dispatcher that
    // runs it, which is up at `commands`.
    "commands/vocabulary",
    // The session aggregate: the design, the simulation, the document engines'
    // session state, and the dialogs' visibility. It sits directly below the
    // frame loop because it aggregates the whole session; a module that only
    // needs one part of it should take that part as a parameter.
    "app_state",
    // The shared hierarchy reference and the example circuits' tests populate
    // AppState through its APIs. They do not depend on the application root;
    // application validation tests can use the same authored projects.
    "examples",
    // The application root. Everything above operates on it; everything below
    // is operated on by it.
    "app",
    // The computer's shutdown and log off, which reach the application root
    // from outside its frames.
    "session_end",
    // Workflows that mutate application state.
    "workflows/foreign_schematic_workflow",
    "workflows/file_actions",
    // The shell's transactions over the whole project, run where a feature's
    // work asks for one: they take the project workflows and the feature that
    // asked, so they sit above both.
    "session/project_transactions",
    // Opening a deck over the whole application state: it adds the file to
    // the open project or makes a project around it, as the project
    // transactions do.
    "session/deck_transactions",
    // Command dispatch.
    "commands",
    // Following a finding to the object it is about. It reads a route a page
    // recorded and opens its destination, which takes the command vocabulary
    // and the document engines — so it sits above the commands and below
    // every surface that offers one, none of which it references.
    "diagnostic_routes",
    // The status bar's platform segment, and the actions behind the menus.
    "chrome",
    "menu_bar",
    // What the shell does for a live session: it opens and closes the host's
    // project through the project transactions, and leaves the application as
    // the menu does.
    "session/live_session",
    // The state each feature owns, one slot per feature. A slot names the
    // dialog and draft types its feature renders, so it ranks above them;
    // the session aggregate that holds the slots reaches up to it.
    "slots",
    // The shell's list of registered features, which builds each one's
    // context from the application state.
    "features",
    // Following somebody in a live session: it moves the features to what the
    // other person looks at, and lends the cloud feature its context.
    "session/live_follow",
    // Another version of the cloud takes the place of the open project: it asks
    // about unsaved changes as the menu does, and lends the cloud feature its
    // context.
    "session/cloud_version",
    // The one dispatcher every command runs through: its prologue, then the
    // feature that declares the command, the part a routed command goes to,
    // or the shell itself for its own commands.
    "dispatch",
    // The project feature's compositions over the whole application: they
    // lend the feature its context and carry out what it returns, so they
    // rank above its surfaces, its launcher and the transactions they run.
    "shell_host/project",
    // The shell's host: which owner draws at each contribution point the
    // docks and surfaces leave to one. It names every owner it resolves to,
    // so it ranks above all of them; the containers reach it only through
    // the framework's trait.
    "shell_host",
    // The frame is painted last and may reach anything below it.
    "frame",
    // Runs driven through whole frames: they open an example project and
    // read what the frame drew, so they rank above both.
    "app/run_flow_tests",
    "app/part_sweep_flow_tests",
];

/// Order violations inside the shell's `workbench` today.
///
/// Same rules as [`ALLOWED_VIOLATIONS`]: a new edge fails, and an entry whose
/// edge is gone fails until it is deleted. A new edge means the code is in the
/// wrong module rather than that the table needs another row.
const ALLOWED_WORKBENCH_VIOLATIONS: &[(&str, &str)] = &[
    // `app` is the frame loop, and it drives everything. These are the calls
    // out of `RSpiceApp` into the presentation and workflow layers it renders.
    // They retire as the frame loop stops calling and starts setting state
    // that the called module reads — the pattern `frame` already follows.
    ("app", "workflows/file_actions"),
    ("app", "frame"),
    // `AppState` is the session aggregate, split out of the root, and it
    // still reaches up: `-> app` is the preference runtime, which runs on the
    // application root, and `-> slots` the shell's own slot, which ranks with
    // the slots of the features.
    ("app_state", "app"),
    ("app_state", "slots"),
    // Dispatch reaching up into what it renders. A command should name a
    // route or a state transition, not the widget that draws the result.
    ("commands", "menu_bar"),
];

fn workbench_dir() -> PathBuf {
    src_dir().join("workbench")
}

/// A source's path under the shell's `src/workbench`.
fn workbench_relative(file: &Path) -> Option<PathBuf> {
    file.strip_prefix(workbench_dir())
        .ok()
        .map(Path::to_path_buf)
}

/// Every source under the shell's `src/workbench`.
fn workbench_sources() -> Vec<PathBuf> {
    rust_sources(&workbench_dir())
}

fn workbench_rank(module: &str) -> usize {
    WORKBENCH_LAYERS
        .iter()
        .position(|declared| *declared == module)
        .unwrap_or_else(|| {
            panic!(
                "workbench module `{module}` has no declared rank.\n\
                 Add it to WORKBENCH_LAYERS in tests/app_conventions.rs, \
                 placing it strictly after everything it may reference."
            )
        })
}

/// The `workbench` submodule that owns a file under `src/workbench/`.
///
/// `src/workbench/app.rs` and `src/workbench/app/dialogs/state.rs` both belong
/// to `app`. `src/workbench.rs` is the module root and is not scanned: like
/// the crate root, it is allowed to see everything it declares.
///
/// Declared names may be nested — `session/project_transactions` — so that
/// grouping files into a directory does not collapse their ranks into one. The
/// longest declared prefix wins, which keeps `app/run_flow_tests` distinct from
/// the rest of `app` while a bare `app` still owns everything else beneath it.
fn workbench_owning_module(file: &Path) -> Option<String> {
    let relative = workbench_relative(file)?;
    let path = relative
        .to_str()?
        .replace('\\', "/")
        .trim_end_matches(".rs")
        .to_owned();
    longest_declared_prefix(&path)
}

/// The longest entry of [`WORKBENCH_LAYERS`] that is a component-wise prefix
/// of `path`, which is itself `/`-separated.
fn longest_declared_prefix(path: &str) -> Option<String> {
    WORKBENCH_LAYERS
        .iter()
        .filter(|declared| {
            path == **declared
                || path
                    .strip_prefix(*declared)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|declared| declared.len())
        .map(|declared| (*declared).to_owned())
}

/// Map each name re-exported by `workbench.rs` back to the module that owns it.
///
/// `crate::workbench::RSpiceApp` and `crate::workbench::app::RSpiceApp` are
/// the same edge written two ways. Resolving the short form here keeps this
/// test measuring coupling rather than import style.
fn workbench_reexports() -> BTreeMap<String, String> {
    let source = fs::read_to_string(src_dir().join("workbench.rs")).expect("read workbench.rs");
    let declared: Vec<&str> = WORKBENCH_LAYERS.to_vec();
    let mut map = BTreeMap::new();

    for statement in strip_line_comments(&source).split(';') {
        let Some(rest) = statement
            .trim_start()
            .strip_prefix("pub")
            .map(|rest| rest.trim_start().trim_start_matches("(crate)"))
        else {
            continue;
        };
        let Some(path) = rest.trim_start().strip_prefix("use ") else {
            continue;
        };
        let path = path.trim_start();
        let Some((module, names)) = path.split_once("::") else {
            continue;
        };
        let module = module.trim();
        if !declared.contains(&module) {
            continue;
        }
        for name in names.replace(['{', '}'], " ").split(',') {
            let name = name.trim();
            // `pub use foo::bar::Baz;` re-exports through a nested path; the
            // owning top-level module is still `foo`.
            let leaf = name.rsplit("::").next().unwrap_or(name).trim();
            if !leaf.is_empty() && leaf != "self" {
                map.insert(leaf.to_owned(), module.to_owned());
            }
        }
    }
    map
}

/// Normalize a Rust path tail to the `/`-separated form the layer table uses,
/// keeping only the leading identifier run: `hardcopy::sources::Foo` becomes
/// `hardcopy/sources/Foo`, which [`longest_declared_prefix`] then resolves.
fn path_segments(item: &str) -> String {
    item.split("::")
        .map(|segment| {
            segment
                .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_')
                .trim()
        })
        .take_while(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Reference counts between `workbench` submodules, keyed `(from, to)`.
fn workbench_edge_counts() -> BTreeMap<(String, String), usize> {
    const PREFIX: &str = "crate::workbench::";
    let reexports = workbench_reexports();
    let mut edges: BTreeMap<(String, String), usize> = BTreeMap::new();

    for file in workbench_sources() {
        let Some(from) = workbench_owning_module(&file) else {
            continue;
        };
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        let mut code = strip_line_comments(&source);

        // `super::` is the same edge written the short way, and 310
        // references took that form — about 15% of the shell's interior —
        // while this test read only `crate::workbench::`. Resolve it against
        // the file's own module so grouping files into a directory cannot
        // hide the edges between them: in `workbench/lifecycle/x.rs`,
        // `super::y` is `crate::workbench::lifecycle::y`.
        if let Some(relative) = workbench_relative(&file) {
            let module: Vec<&str> = relative
                .to_str()
                .unwrap_or_default()
                .trim_end_matches(".rs")
                .split(['\\', '/'])
                .collect();
            code = resolve_super_chains(&code, &module);
        }

        let mut rest = code.as_str();
        while let Some(index) = rest.find(PREFIX) {
            rest = &rest[index + PREFIX.len()..];

            // `use crate::workbench::{A, b::C};` names two modules in one
            // occurrence. Expanding the group keeps the metric on coupling
            // rather than on whether the author happened to merge imports.
            let names: Vec<String> = if rest.starts_with('{') {
                let Some(close) = rest.find('}') else {
                    continue;
                };
                let group = &rest[1..close];
                rest = &rest[close + 1..];
                group
                    .split(',')
                    .map(|item| path_segments(item.trim()))
                    .filter(|name| !name.is_empty())
                    .collect()
            } else {
                let end = rest
                    .find(|c: char| !c.is_alphanumeric() && c != '_' && c != ':')
                    .unwrap_or(rest.len());
                let path = &rest[..end];
                rest = &rest[end..];
                vec![path_segments(path)]
            };

            for name in names {
                // A path names either a submodule — possibly nested, as
                // `hardcopy::sources` — or a type the root re-exports from
                // one. Anything else is a function defined in `workbench.rs`
                // itself, which belongs to the root, not a module.
                let to = if let Some(module) = longest_declared_prefix(&name) {
                    module
                } else if let Some(owner) = reexports.get(name.as_str()) {
                    owner.clone()
                } else {
                    continue;
                };
                if to != from {
                    *edges.entry((from.clone(), to)).or_default() += 1;
                }
            }
        }
    }
    edges
}

/// Rewrite every `super::` chain in `code` as the `crate::workbench::` path it
/// names, in a file whose module under `workbench` is `module`.
///
/// A chain climbs one module per `super`: in `workbench/a/b/c.rs`,
/// `super::super::d` is `crate::workbench::a::d`. Rewriting each `super::` as
/// the file's parent, as this once did, glued the two parents of such a chain
/// into one path that named the file's own module, so about a hundred
/// references between workbench modules went unseen. Inside an inline
/// `mod tests { .. }` the chain starts from that block, one module deeper than
/// the file. A chain that climbs out of `workbench` names no workbench module,
/// and is written from `crate::` so the scan passes over it.
fn resolve_super_chains(code: &str, module: &[&str]) -> String {
    const SUPER: &str = "super::";
    let mut resolved = String::with_capacity(code.len());
    let mut inline: Vec<(&str, i64)> = Vec::new();
    let mut depth: i64 = 0;
    for line in code.lines() {
        if let Some(name) = inline_module_name(line) {
            inline.push((name, depth));
        }
        let mut rest = line;
        while let Some(index) = rest.find(SUPER) {
            resolved.push_str(&rest[..index]);
            let starts_a_path = rest[..index]
                .chars()
                .next_back()
                .is_none_or(|previous| !previous.is_alphanumeric() && previous != '_');
            let mut tail = &rest[index..];
            if !starts_a_path {
                resolved.push_str(SUPER);
                rest = &tail[SUPER.len()..];
                continue;
            }
            let mut climb = 0;
            while let Some(after) = tail.strip_prefix(SUPER) {
                climb += 1;
                tail = after;
            }
            let mut here: Vec<&str> = module.to_vec();
            here.extend(inline.iter().map(|(name, _)| *name));
            if climb <= here.len() {
                here.truncate(here.len() - climb);
                resolved.push_str("crate::workbench::");
                for segment in here {
                    resolved.push_str(segment);
                    resolved.push_str("::");
                }
            } else {
                resolved.push_str("crate::");
            }
            rest = tail;
        }
        resolved.push_str(rest);
        resolved.push('\n');
        depth += line.matches('{').count() as i64 - line.matches('}').count() as i64;
        while inline
            .last()
            .is_some_and(|(_, opened_at)| depth <= *opened_at)
        {
            inline.pop();
        }
    }
    resolved
}

/// The name of the inline module `line` opens, as in `mod tests {` or
/// `#[cfg(test)] pub(crate) mod helpers {`, and `None` for any other line,
/// including a `mod name;` that declares a file.
fn inline_module_name(line: &str) -> Option<&str> {
    let mut rest = line.trim_start();
    while rest.starts_with("#[") {
        rest = rest[rest.find(']')? + 1..].trim_start();
    }
    if let Some(after) = rest.strip_prefix("pub") {
        rest = after.trim_start();
        if rest.starts_with('(') {
            rest = rest[rest.find(')')? + 1..].trim_start();
        }
    }
    let rest = rest.strip_prefix("mod ")?.trim_start();
    let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
    let (name, after) = rest.split_at(end);
    (!name.is_empty() && after.trim_start().starts_with('{')).then_some(name)
}

/// A `super::` chain names the module it climbs to: one module per `super`,
/// counted from inside any inline module, and from `crate::` once it leaves
/// `workbench`. A word that merely ends in `super` is not a chain.
#[test]
fn super_chains_resolve_to_the_module_they_name() {
    let file = ["a", "b", "c"];
    assert_eq!(
        resolve_super_chains("use super::d::X;", &file),
        "use crate::workbench::a::b::d::X;\n"
    );
    assert_eq!(
        resolve_super_chains("use super::super::d::X;", &file),
        "use crate::workbench::a::d::X;\n"
    );
    assert_eq!(
        resolve_super_chains(
            "#[cfg(test)]\nmod tests {\n    use super::super::d;\n}\nuse super::e;",
            &file
        ),
        "#[cfg(test)]\nmod tests {\n    use crate::workbench::a::b::d;\n}\nuse crate::workbench::a::b::e;\n"
    );
    assert_eq!(
        resolve_super_chains("use super::super::super::super::f;", &file),
        "use crate::f;\n"
    );
    assert_eq!(resolve_super_chains("my_super::g", &file), "my_super::g\n");
}

/// Whether `file` is the module file of a directory beside it that does
/// nothing but declare that directory's modules. Such a file holds no code to
/// rank; each module it declares is ranked on its own.
fn declares_only_submodules(file: &Path) -> bool {
    if !file.with_extension("").is_dir() {
        return false;
    }
    let source =
        fs::read_to_string(file).unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
    strip_line_comments(&source)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .all(|line| line.starts_with("#[") || is_module_declaration(line))
}

/// `mod x;` behind any visibility: `pub`, `pub(crate)`, `pub(in path)`.
fn is_module_declaration(line: &str) -> bool {
    let Some(declaration) = line.strip_suffix(';') else {
        return false;
    };
    let words = declaration.split_whitespace().collect::<Vec<_>>();
    let [visibility @ .., "mod", _] = words.as_slice() else {
        return false;
    };
    visibility
        .iter()
        .all(|word| word.starts_with("pub") || word.ends_with(')'))
}

/// A file the order cannot place is a file whose references nothing counts:
/// [`workbench_edge_counts`] skips every file with no owning module. So every
/// source file under `src/workbench/` must have one, at any depth, other than
/// a directory's module file that only declares the directory's modules.
#[test]
fn every_workbench_module_declares_a_layer() {
    let mut undeclared = Vec::new();
    for file in workbench_sources() {
        if workbench_owning_module(&file).is_none() && !declares_only_submodules(&file) {
            let relative = workbench_relative(&file)
                .expect("a source under src/workbench/")
                .with_extension("");
            undeclared.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    undeclared.sort();
    undeclared.dedup();
    assert!(
        undeclared.is_empty(),
        "new workbench modules without a declared rank: {undeclared:?}\n\
         Add them to WORKBENCH_LAYERS in tests/app_conventions.rs. A module \
         with no position in the shell is a module nobody decided the \
         position of."
    );
}

#[test]
fn workbench_references_respect_the_layer_order() {
    let edges = workbench_edge_counts();
    let mut allowed: BTreeSet<(&str, &str)> =
        ALLOWED_WORKBENCH_VIOLATIONS.iter().copied().collect();
    assert_eq!(
        allowed.len(),
        ALLOWED_WORKBENCH_VIOLATIONS.len(),
        "ALLOWED_WORKBENCH_VIOLATIONS contains a duplicate (from, to) pair"
    );

    let mut new_violations = Vec::new();

    for ((from, to), count) in &edges {
        if workbench_rank(from) > workbench_rank(to) {
            continue;
        }
        if !allowed.remove(&(from.as_str(), to.as_str())) {
            new_violations.push(format!(
                "  {from} -> {to} ({count} references, rank {} -> rank {})",
                workbench_rank(from),
                workbench_rank(to)
            ));
        }
    }

    let retired: Vec<String> = allowed
        .iter()
        .map(|(from, to)| format!("  {from} -> {to}"))
        .collect();

    let mut failures = String::new();
    if !new_violations.is_empty() {
        failures.push_str(&format!(
            "\nNew layer-order violations inside `workbench`:\n{}\n\
             This code reaches sideways or upward through the shell. Move it \
             below what needs it, or take the state it uses as a parameter \
             instead of reaching for the module that holds it.\n",
            new_violations.join("\n")
        ));
    }
    if !retired.is_empty() {
        failures.push_str(&format!(
            "\nAllowlist entries for workbench edges that no longer exist:\n{}\n\
             Delete them from ALLOWED_WORKBENCH_VIOLATIONS in \
             tests/app_conventions.rs.\n",
            retired.join("\n")
        ));
    }
    assert!(failures.is_empty(), "{failures}");
}

/// The crate has no `pub mod` declarations, and must not gain one.
///
/// `rspice-app` is an application, not a library: its only consumers are its
/// own `main.rs`, the three wasm entry points in `lib.rs`, and the integration
/// tests. Everything they need is re-exported from the crate root, so no
/// module needs to be public at all.
///
/// This is not a style preference. A `pub` module is one the compiler must
/// assume has callers it cannot see, so it will not report an unreachable
/// item inside it. While the eight domain roots were `pub`, dead-code
/// analysis was disabled across 262k lines -- 45% of the crate -- and the
/// layering tables above were standing in for a visibility boundary the
/// compiler could have enforced. Closing them took reported dead code from
/// 259 to 1531.
///
/// To reach something from a test, add a re-export in `lib.rs`. Adding a
/// `pub mod` re-opens the hole for that whole subtree.
///
/// The crates below the shell do make modules public, for the shell and the
/// crates above to reach; [`PUBLIC_MODULES`] holds each to its exact list.
#[test]
fn no_module_is_public() {
    let root = src_dir();
    let mut public = Vec::new();
    for file in rust_sources(&root) {
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        if strip_line_comments(&source)
            .lines()
            .any(|line| line.trim_start().starts_with("pub mod "))
        {
            public.push(file.display().to_string());
        }
    }
    assert!(
        public.is_empty(),
        "these files declare a `pub mod`:\n  {}\n\
         A public module cannot be refactored without checking the whole \
         world. Use `pub(crate) mod`, and re-export from the crate root if an \
         integration test or example genuinely needs the item.",
        public.join("\n  ")
    );
}

/// Every `pub mod` of each application crate below the shell, as (crate,
/// [(file relative to the crate's `src/`, module name)]).
///
/// The shell and the crates above reach a lower crate's modules by their
/// paths in its mirrored `workbench` tree, so a module reached that way has to
/// be `pub mod`, and that is the only reason one is public. A name a file
/// declares twice, under two `cfg`s or two parents, is one entry.
const PUBLIC_MODULES: &[(&str, &[(&str, &str)])] = &[
    (
        "rspice-app-cloud",
        &[
            ("lib.rs", "account_organization"),
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "chrome"),
            ("lib.rs", "cloud"),
            ("lib.rs", "cloud_account"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "dpapi"),
            ("lib.rs", "followed"),
            ("lib.rs", "live_panel"),
            ("lib.rs", "live_session"),
            ("lib.rs", "live_sessions"),
            ("lib.rs", "presence"),
            ("lib.rs", "publish"),
            ("lib.rs", "saves"),
            ("lib.rs", "services"),
            ("lib.rs", "shared_page"),
            ("lib.rs", "slots"),
            ("lib.rs", "update_check"),
            ("lib.rs", "workbench"),
            ("services/saves.rs", "test_cloud"),
            ("workbench/cloud.rs", "commands"),
            ("workbench/live_session.rs", "together"),
        ],
    ),
    (
        "rspice-app-code",
        &[
            ("lib.rs", "actions"),
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "browser"),
            ("lib.rs", "chrome"),
            ("lib.rs", "code"),
            ("lib.rs", "code_context"),
            ("lib.rs", "source_editing"),
            ("lib.rs", "commands"),
            ("lib.rs", "deck_files"),
            ("lib.rs", "deck_import"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "docks"),
            ("lib.rs", "document_bar"),
            ("lib.rs", "documents"),
            ("lib.rs", "inspector"),
            ("lib.rs", "library"),
            ("lib.rs", "menu_bar"),
            ("lib.rs", "navigator"),
            ("lib.rs", "netlist"),
            ("lib.rs", "netlist_actions"),
            ("lib.rs", "netlist_document"),
            ("lib.rs", "netlist_export"),
            ("lib.rs", "netlist_tabs"),
            ("lib.rs", "netlist_workflow"),
            ("lib.rs", "new_veriloga_device"),
            ("lib.rs", "services"),
            ("lib.rs", "simulation"),
            ("lib.rs", "slots"),
            ("lib.rs", "source_bundle"),
            ("lib.rs", "source_document"),
            ("lib.rs", "source_language_tools"),
            ("lib.rs", "state"),
            ("lib.rs", "status_bar"),
            ("lib.rs", "surfaces"),
            ("lib.rs", "title_bar"),
            ("lib.rs", "veriloga"),
            ("lib.rs", "veriloga_build_settings"),
            ("lib.rs", "veriloga_import"),
            ("lib.rs", "veriloga_placement"),
            ("lib.rs", "veriloga_symbol"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workflows"),
            ("workbench/code.rs", "commands"),
            ("workbench/code.rs", "deck_run"),
            ("workbench/code.rs", "deck_setup"),
            ("workbench/code.rs", "netlist_first"),
            ("workbench/code.rs", "requests"),
            ("workbench/code.rs", "toolbar"),
            ("workbench/documents/deck_files.rs", "discard"),
            ("workbench/documents/deck_files.rs", "include_reads"),
            ("workbench/documents/deck_files.rs", "save_as"),
            ("workbench/documents/deck_files.rs", "utf8_question"),
            ("workbench/documents/netlist_document.rs", "cross_probe"),
            ("workbench/documents/netlist_document.rs", "fixtures"),
            ("workbench/documents/netlist_document.rs", "language"),
            ("workbench/documents/source_editing.rs", "disk_changes"),
            ("workbench/surfaces/netlist.rs", "fixtures"),
            ("workbench/surfaces/netlist.rs", "generation"),
            ("workbench/surfaces/netlist.rs", "source_menu"),
            ("workbench/surfaces/netlist.rs", "transfer"),
        ],
    ),
    (
        "rspice-app-design",
        &[
            ("lib.rs", "actions"),
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "chrome"),
            ("lib.rs", "cross_probe"),
            ("lib.rs", "design"),
            ("lib.rs", "design_request"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "docks"),
            ("lib.rs", "document_bar"),
            ("lib.rs", "find_replace"),
            ("lib.rs", "grid_snap_routing"),
            ("lib.rs", "hierarchy"),
            ("lib.rs", "hierarchy_net_highlight"),
            ("lib.rs", "interaction_state"),
            ("lib.rs", "navigator"),
            ("lib.rs", "object_properties"),
            ("lib.rs", "pasting"),
            ("lib.rs", "placement"),
            ("lib.rs", "properties"),
            ("lib.rs", "property_dialog"),
            ("lib.rs", "property_edit"),
            ("lib.rs", "renumber"),
            ("lib.rs", "replace_instance"),
            ("lib.rs", "rule_setup"),
            ("lib.rs", "schematic"),
            ("lib.rs", "selection"),
            ("lib.rs", "slots"),
            ("lib.rs", "state"),
            ("lib.rs", "status_bar"),
            ("lib.rs", "stimulus"),
            ("lib.rs", "stimulus_browser_state"),
            ("lib.rs", "stimulus_editor"),
            ("lib.rs", "stimulus_exchange"),
            ("lib.rs", "stimulus_link"),
            ("lib.rs", "stimulus_placement"),
            ("lib.rs", "subcircuit_symbol"),
            ("lib.rs", "surfaces"),
            ("lib.rs", "symbol"),
            ("lib.rs", "symbol_definition"),
            ("lib.rs", "title_bar"),
            ("lib.rs", "visibility_options"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workspace"),
            ("properties.rs", "property_bridge"),
            ("properties.rs", "source_preview"),
            ("schematic.rs", "symbol_editor"),
            ("schematic.rs", "view"),
            ("schematic/symbol_editor.rs", "interaction"),
            ("schematic/symbol_editor/interaction.rs", "tests"),
            ("schematic/view.rs", "array_interaction"),
            ("schematic/view.rs", "context_menu"),
            ("schematic/view.rs", "frame_cost"),
            ("schematic/view.rs", "gesture_commits"),
            ("schematic/view.rs", "interaction"),
            ("schematic/view.rs", "keyboard_navigation"),
            ("schematic/view.rs", "mobile_controls"),
            ("schematic/view.rs", "move_interaction"),
            ("schematic/view.rs", "requests"),
            ("schematic/view.rs", "scene"),
            ("schematic/view.rs", "selection_drag"),
            ("schematic/view.rs", "selection_transform"),
            ("schematic/view.rs", "sheet_visibility"),
            ("schematic/view.rs", "stretch_interaction"),
            ("schematic/view.rs", "violations"),
            ("schematic/view/keyboard_navigation.rs", "tests"),
            ("schematic/view/scene.rs", "tests"),
            ("schematic/view/stretch_interaction.rs", "tests"),
            ("workbench/app/actions/workspace.rs", "design_checks"),
            ("workbench/app/actions/workspace.rs", "history"),
            ("workbench/app/actions/workspace.rs", "symbol_document"),
            ("workbench/app/actions/workspace.rs", "symbol_in_place"),
            ("workbench/app/actions/workspace.rs", "tests"),
            ("workbench/app/actions/workspace.rs", "waivers"),
            ("workbench/app/dialogs/find_replace.rs", "found_objects"),
            ("workbench/app/dialogs/find_replace.rs", "tests"),
            ("workbench/app/dialogs/hierarchy.rs", "create"),
            ("workbench/app/dialogs/hierarchy.rs", "descend"),
            ("workbench/app/dialogs/object_properties.rs", "tests"),
            ("workbench/app/dialogs/placement.rs", "bus_tap"),
            ("workbench/app/dialogs/placement.rs", "design_note"),
            ("workbench/app/dialogs/placement.rs", "net_label"),
            ("workbench/app/dialogs/placement.rs", "pin_port"),
            ("workbench/app/dialogs/placement/bus_tap.rs", "tests"),
            ("workbench/app/dialogs/placement/design_note.rs", "tests"),
            ("workbench/app/dialogs/placement/net_label.rs", "tests"),
            ("workbench/app/dialogs/placement/pin_port.rs", "tests"),
            ("workbench/app/dialogs/selection.rs", "array"),
            ("workbench/app/dialogs/selection.rs", "bulk_edit"),
            ("workbench/app/dialogs/selection.rs", "bulk_filter"),
            ("workbench/app/dialogs/selection.rs", "commands"),
            ("workbench/app/dialogs/selection.rs", "move_selection"),
            ("workbench/app/dialogs/selection.rs", "rename"),
            ("workbench/app/dialogs/selection.rs", "shared_properties"),
            ("workbench/app/dialogs/selection.rs", "stretch"),
            ("workbench/app/dialogs/selection/bulk_edit.rs", "tests"),
            ("workbench/app/dialogs/selection/commands.rs", "floating"),
            ("workbench/app/dialogs/selection/rename.rs", "tests"),
            ("workbench/app/dialogs/stimulus_link.rs", "use_stimulus"),
            (
                "workbench/app/dialogs/symbol_definition.rs",
                "import_workflow",
            ),
            ("workbench/app/dialogs/symbol_definition.rs", "state"),
            ("workbench/app/schematic.rs", "conductor_routes"),
            ("workbench/app/schematic.rs", "named_net"),
            ("workbench/app/schematic.rs", "placement"),
            ("workbench/design.rs", "commands"),
            ("workbench/design.rs", "inspector"),
            ("workbench/design.rs", "navigator"),
            ("workbench/design.rs", "surface"),
            ("workbench/design.rs", "test_host"),
            ("workbench/design.rs", "toolbar"),
            ("workbench/design/inspector.rs", "component"),
            ("workbench/design/inspector.rs", "inline_instance"),
            ("workbench/design/inspector.rs", "model_bin"),
            ("workbench/design/inspector.rs", "model_evidence"),
            ("workbench/design/inspector.rs", "stimulus"),
            ("workbench/design/inspector.rs", "symbol"),
            ("workbench/design/inspector.rs", "tests"),
            ("workbench/design/navigator.rs", "excitations"),
            ("workbench/design/navigator.rs", "hierarchy_tree"),
            ("workbench/design/navigator.rs", "lists"),
            ("workbench/design/navigator.rs", "shelf"),
            ("workbench/design/navigator.rs", "stimulus"),
            ("workbench/design/navigator.rs", "symbol"),
            ("workbench/design/navigator.rs", "tests"),
            ("workbench/design/navigator/stimulus.rs", "tests"),
            ("workbench/design/navigator/tests.rs", "shelf"),
            ("workbench/design/surface.rs", "tests"),
            ("workbench/surfaces/stimulus.rs", "tests"),
        ],
    ),
    (
        "rspice-app-hardcopy",
        &[
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "hardcopy"),
            ("lib.rs", "hardcopy_adapters"),
            ("lib.rs", "slots"),
            ("lib.rs", "workbench"),
            ("workbench/app/dialogs/hardcopy.rs", "execution"),
            ("workbench/app/dialogs/hardcopy.rs", "publish"),
            ("workbench/app/dialogs/hardcopy.rs", "render"),
            ("workbench/app/dialogs/hardcopy.rs", "wording"),
            (
                "workbench/app/dialogs/hardcopy/render.rs",
                "content_options",
            ),
            ("workbench/hardcopy.rs", "commands"),
            ("workbench/hardcopy_adapters.rs", "print"),
            ("workbench/hardcopy_adapters.rs", "sources"),
            ("workbench/hardcopy_adapters.rs", "tests"),
        ],
    ),
    (
        "rspice-app-models",
        &[
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "chrome"),
            ("lib.rs", "document_bar"),
            ("lib.rs", "models"),
            ("lib.rs", "slots"),
            ("lib.rs", "surfaces"),
            ("lib.rs", "toolbar"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workspace"),
            ("workbench/models.rs", "commands"),
            ("workbench/models.rs", "model_files"),
            ("workbench/models.rs", "pdk_workflow"),
            ("workbench/models.rs", "tests"),
            ("workbench/models.rs", "workspace_state"),
        ],
    ),
    (
        "rspice-app-project",
        &[
            ("lib.rs", "app"),
            ("lib.rs", "chrome"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "docks"),
            ("lib.rs", "document_bar"),
            ("lib.rs", "examples_browser"),
            ("lib.rs", "file_workflow"),
            ("lib.rs", "inspector"),
            ("lib.rs", "library"),
            ("lib.rs", "project"),
            ("lib.rs", "project_launcher"),
            ("lib.rs", "project_workflow"),
            ("lib.rs", "slots"),
            ("lib.rs", "surfaces"),
            ("lib.rs", "toolbar"),
            ("lib.rs", "tools"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workflows"),
            ("workbench/app/dialogs/project.rs", "configuration"),
            ("workbench/app/dialogs/project.rs", "configuration_dialogs"),
            ("workbench/app/dialogs/project.rs", "new_project"),
            ("workbench/app/dialogs/project.rs", "save_conflict"),
            ("workbench/docks/inspector/project.rs", "configuration"),
            ("workbench/project.rs", "commands"),
            ("workbench/project.rs", "configuration_state"),
            ("workbench/project.rs", "health"),
            ("workbench/project.rs", "library_dialogs"),
            ("workbench/project.rs", "properties"),
            ("workbench/project.rs", "workspace_state"),
            ("workbench/project/library_dialogs.rs", "cell_ops"),
            ("workbench/project/library_dialogs.rs", "deletion"),
            ("workbench/project/library_dialogs.rs", "library_files"),
            ("workbench/project/library_dialogs.rs", "library_ops"),
            ("workbench/project/library_dialogs.rs", "new_cell"),
            ("workbench/project/library_dialogs.rs", "new_view"),
            ("workbench/project/library_dialogs.rs", "properties"),
            ("workbench/project/library_dialogs.rs", "rename_view"),
            ("workbench/project/library_dialogs.rs", "transfer"),
            ("workbench/surfaces/project.rs", "configuration"),
            ("workbench/surfaces/project.rs", "dependencies"),
            ("workbench/surfaces/project.rs", "landing"),
            ("workbench/surfaces/project.rs", "library"),
            ("workbench/surfaces/project.rs", "overview"),
            ("workbench/surfaces/project/library.rs", "builtin_models"),
            ("workbench/tools/project_launcher.rs", "recent_rows"),
        ],
    ),
    ("rspice-app-publish", &[("lib.rs", "preview")]),
    (
        "rspice-app-results",
        &[
            ("analysis.rs", "calculator"),
            ("lib.rs", "activity_rail"),
            ("lib.rs", "analysis"),
            ("lib.rs", "app_state"),
            ("lib.rs", "calculator"),
            ("lib.rs", "chrome"),
            ("lib.rs", "commands"),
            ("lib.rs", "docks"),
            ("lib.rs", "document_bar"),
            ("lib.rs", "documents"),
            ("lib.rs", "inspector"),
            ("lib.rs", "menu_bar"),
            ("lib.rs", "navigator"),
            ("lib.rs", "plan_provenance"),
            ("lib.rs", "result_authority"),
            ("lib.rs", "result_document"),
            ("lib.rs", "result_import_workflow"),
            ("lib.rs", "result_navigation"),
            ("lib.rs", "results"),
            ("lib.rs", "results_actions"),
            ("lib.rs", "results_rows"),
            ("lib.rs", "run_details"),
            ("lib.rs", "schematic_cross_probe"),
            ("lib.rs", "session"),
            ("lib.rs", "slots"),
            ("lib.rs", "state"),
            ("lib.rs", "status_bar"),
            ("lib.rs", "toolbar"),
            ("lib.rs", "viewer_capabilities"),
            ("lib.rs", "waveform_export"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workflows"),
            ("workbench/documents/result_document.rs", "create_document"),
            ("workbench/documents/result_document.rs", "document_edit"),
            ("workbench/documents/result_document.rs", "frame_work"),
            ("workbench/documents/result_document.rs", "import"),
            ("workbench/documents/result_document.rs", "manifest"),
            ("workbench/documents/result_document.rs", "notes"),
            ("workbench/documents/result_document.rs", "op_inspector"),
            (
                "workbench/documents/result_document.rs",
                "operational_state",
            ),
            (
                "workbench/documents/result_document.rs",
                "persistent_document",
            ),
            ("workbench/documents/result_document.rs", "smith"),
            ("workbench/documents/result_document.rs", "test_fixtures"),
            ("workbench/documents/result_document.rs", "view_context"),
            ("workbench/documents/result_document.rs", "waves"),
            ("workbench/documents/result_document.rs", "working_view"),
            (
                "workbench/documents/result_document/document_edit.rs",
                "compare",
            ),
            (
                "workbench/documents/result_document/document_edit.rs",
                "family",
            ),
            (
                "workbench/documents/result_document/document_edit.rs",
                "links",
            ),
            (
                "workbench/documents/result_document/document_edit.rs",
                "measurement",
            ),
            (
                "workbench/documents/result_document/document_edit.rs",
                "measurement_reading",
            ),
            ("workbench/results.rs", "calculator"),
            ("workbench/results.rs", "commands"),
        ],
    ),
    (
        "rspice-app-runs",
        &[
            ("lib.rs", "app_state"),
            ("lib.rs", "controller"),
            ("lib.rs", "enabled_tests"),
            ("lib.rs", "kept_trials"),
            ("lib.rs", "manual_run"),
            ("lib.rs", "model_bins"),
            ("lib.rs", "multi_run"),
            ("lib.rs", "output_contract"),
            ("lib.rs", "preflight"),
            ("lib.rs", "results"),
            ("lib.rs", "run_preflight"),
            ("lib.rs", "runs"),
            ("lib.rs", "simulation"),
            ("lib.rs", "slots"),
            ("lib.rs", "spice_export"),
            ("lib.rs", "status"),
            ("lib.rs", "veriloga_tests"),
            ("lib.rs", "waiting"),
            ("lib.rs", "workbench"),
            ("simulation/controller.rs", "prepared_run"),
            ("simulation/controller.rs", "results_post"),
            ("simulation/controller.rs", "test_execution"),
            ("simulation/controller.rs", "test_host"),
            ("simulation/controller.rs", "transient_post"),
            ("simulation/controller/prepared_run.rs", "fixtures"),
            (
                "simulation/controller/prepared_run.rs",
                "thread_preparations",
            ),
            ("simulation/controller/test_execution.rs", "dc_history"),
            ("simulation/controller/test_execution.rs", "pvt"),
            ("simulation/controller/test_execution.rs", "saved_outputs"),
            ("simulation/output_contract.rs", "fixtures"),
            ("simulation/veriloga_tests.rs", "test_support"),
        ],
    ),
    (
        "rspice-app-services",
        &[
            ("io.rs", "file_exchange"),
            ("io.rs", "deck_bundle"),
            ("io.rs", "native_window"),
            ("io.rs", "project_io"),
            ("io.rs", "project_pack"),
            ("io.rs", "result_segments"),
            ("io.rs", "schematic_io"),
            ("io.rs", "waveform_io"),
            ("io/project_io.rs", "fixtures"),
            ("lib.rs", "accessibility"),
            ("lib.rs", "app_state"),
            ("lib.rs", "autosave"),
            ("lib.rs", "background_alerts"),
            ("lib.rs", "browser"),
            ("lib.rs", "browser_session"),
            ("lib.rs", "build_identity"),
            ("lib.rs", "clipboard"),
            ("lib.rs", "download"),
            ("lib.rs", "durable_records"),
            ("lib.rs", "export_workflow"),
            ("lib.rs", "file_import"),
            ("lib.rs", "folder_upload"),
            ("lib.rs", "io"),
            ("lib.rs", "lifecycle"),
            ("lib.rs", "model_files"),
            ("lib.rs", "open_windows"),
            ("lib.rs", "platform"),
            ("lib.rs", "project_checkpoint"),
            ("lib.rs", "project_lifecycle"),
            ("lib.rs", "qualification"),
            ("lib.rs", "recent_files"),
            ("lib.rs", "recovery"),
            ("lib.rs", "recovery_checkpoint"),
            ("lib.rs", "results_job"),
            ("lib.rs", "services"),
            ("lib.rs", "session"),
            ("lib.rs", "slots"),
            ("lib.rs", "system_notification"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workflows"),
            ("workbench/app_state/session/browser_session.rs", "tabs"),
        ],
    ),
    (
        "rspice-app-settings",
        &[
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "preferences"),
            ("lib.rs", "preferences_file"),
            ("lib.rs", "session"),
            ("lib.rs", "settings"),
            ("lib.rs", "shortcut_library"),
            ("lib.rs", "shortcuts"),
            ("lib.rs", "slots"),
            ("lib.rs", "workbench"),
            ("workbench/app/dialogs/preferences.rs", "preference_pages"),
            ("workbench/app/dialogs/preferences.rs", "preferences_shell"),
            (
                "workbench/app/dialogs/preferences.rs",
                "shortcut_preferences",
            ),
            (
                "workbench/app/dialogs/preferences/preference_pages.rs",
                "libraries",
            ),
            (
                "workbench/app/dialogs/preferences/preference_pages.rs",
                "paths",
            ),
            (
                "workbench/app/dialogs/preferences/preference_pages.rs",
                "simulation",
            ),
            (
                "workbench/app/dialogs/preferences/shortcut_preferences.rs",
                "capture",
            ),
            ("workbench/settings.rs", "commands"),
            ("workbench/shortcuts.rs", "library_persistence"),
        ],
    ),
    (
        "rspice-app-sheets",
        &[
            ("lib.rs", "actions"),
            ("lib.rs", "app"),
            ("lib.rs", "chrome"),
            ("lib.rs", "delete_sheet"),
            ("lib.rs", "design"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "docks"),
            ("lib.rs", "drawing_sheet_defaults"),
            ("lib.rs", "drawing_sheet_edit"),
            ("lib.rs", "drawing_sheet_overflow"),
            ("lib.rs", "drawing_sheet_preview"),
            ("lib.rs", "inspector"),
            ("lib.rs", "sheet"),
            ("lib.rs", "sheets"),
            ("lib.rs", "slots"),
            ("lib.rs", "status_bar"),
            ("lib.rs", "workbench"),
            ("workbench/app/drawing_sheet_edit.rs", "transaction"),
            ("workbench/sheets.rs", "commands"),
        ],
    ),
    (
        "rspice-app-simulate",
        &[
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "chrome"),
            ("lib.rs", "dialog"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "docks"),
            ("lib.rs", "document_bar"),
            ("lib.rs", "inspector"),
            ("lib.rs", "navigator"),
            ("lib.rs", "plan_removal"),
            ("lib.rs", "run_config_chip"),
            ("lib.rs", "setup_panel"),
            ("lib.rs", "simulate"),
            ("lib.rs", "simulate_session"),
            ("lib.rs", "simulation"),
            ("lib.rs", "slots"),
            ("lib.rs", "state"),
            ("lib.rs", "surfaces"),
            ("lib.rs", "toolbar"),
            ("lib.rs", "verify"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workflow_drafts"),
            ("simulation/dialog.rs", "options"),
            ("workbench/simulate.rs", "chrome"),
            ("workbench/simulate.rs", "commands"),
            ("workbench/simulate.rs", "enabled_tests"),
            ("workbench/simulate.rs", "run_host"),
            ("workbench/simulate.rs", "toolbar"),
            ("workbench/surfaces/simulate.rs", "catalog"),
            ("workbench/surfaces/simulate.rs", "checkpoint_exchange"),
            ("workbench/surfaces/simulate.rs", "fixtures"),
            ("workbench/surfaces/simulate.rs", "lifecycle"),
            ("workbench/surfaces/simulate.rs", "page_kit"),
            ("workbench/surfaces/simulate.rs", "page_models"),
            ("workbench/surfaces/simulate.rs", "page_outputs"),
            ("workbench/surfaces/simulate.rs", "page_runset"),
            ("workbench/surfaces/simulate.rs", "pages"),
            ("workbench/surfaces/simulate.rs", "participation"),
            (
                "workbench/surfaces/simulate.rs",
                "transient_checkpoint_exchange",
            ),
            ("workbench/surfaces/simulate.rs", "variable_import"),
            ("workbench/surfaces/simulate.rs", "workflows"),
            ("workbench/surfaces/simulate.rs", "workload"),
            ("workbench/surfaces/verify.rs", "raster"),
            ("workbench/surfaces/verify.rs", "toolbar"),
        ],
    ),
    (
        "rspice-app-state",
        &[
            ("diagnostics.rs", "engine_log"),
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "browser_store"),
            ("lib.rs", "cell_usage"),
            ("lib.rs", "design_checks"),
            ("lib.rs", "design_history"),
            ("lib.rs", "design_names"),
            ("lib.rs", "design_parameter_uses"),
            ("lib.rs", "diagnostic_store"),
            ("lib.rs", "diagnostics"),
            ("lib.rs", "edit_authority"),
            ("lib.rs", "examples"),
            ("lib.rs", "files_copied"),
            ("lib.rs", "files_named"),
            ("lib.rs", "files_read"),
            ("lib.rs", "fixture_root"),
            ("lib.rs", "import_report"),
            ("lib.rs", "model"),
            ("lib.rs", "parts_index"),
            ("lib.rs", "placed_sources"),
            ("lib.rs", "placement"),
            ("lib.rs", "plan"),
            ("lib.rs", "preferences"),
            ("lib.rs", "product"),
            ("lib.rs", "quantity"),
            ("lib.rs", "results"),
            ("lib.rs", "rule_deck"),
            ("lib.rs", "run_identity"),
            ("lib.rs", "schematic"),
            ("lib.rs", "schematic_preferences"),
            ("lib.rs", "sim_setup"),
            ("lib.rs", "simulation"),
            ("lib.rs", "source_revision"),
            ("lib.rs", "state"),
            ("lib.rs", "stimulus_realize"),
            ("lib.rs", "symbol_contract"),
            ("lib.rs", "table_route"),
            ("lib.rs", "time_compat"),
            ("lib.rs", "veriloga_library"),
            ("lib.rs", "waivers"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workspace"),
            ("results.rs", "safety"),
            ("simulation/plan.rs", "connect_rules"),
            ("state.rs", "code_diagnostics"),
            ("state.rs", "command_catalog"),
            ("state.rs", "model_library"),
            ("state.rs", "netlist_diagnostics"),
            ("state.rs", "notices"),
            ("state.rs", "part_placement"),
            ("state.rs", "project_snapshot"),
            ("state.rs", "shortcuts"),
            ("state.rs", "stimulus_library"),
            ("state.rs", "workspace"),
            ("state.rs", "write_policy"),
            ("state/model_library.rs", "file_reading"),
            ("state/schematic.rs", "bulk_edit"),
            ("state/schematic.rs", "named_net"),
            ("state/schematic.rs", "operating_point_memo"),
            ("state/schematic.rs", "overflow_memo"),
            ("state/schematic.rs", "policy_labels"),
            ("state/schematic.rs", "symbol_context_cache"),
            ("state/schematic.rs", "transform_preview_memo"),
            ("state/simulation.rs", "run_reader"),
            ("state/simulation.rs", "run_store"),
            ("state/simulation/run_store.rs", "browser"),
            ("state/simulation/run_store.rs", "named"),
            ("state/stimulus_library.rs", "fixtures"),
            ("time_compat.rs", "tests"),
            ("workbench/app_state/diagnostic_store.rs", "digest_memo"),
            ("workbench/app_state/diagnostic_store.rs", "listing"),
            ("workbench/app_state/diagnostic_store.rs", "producers"),
            ("workbench/app_state/diagnostic_store.rs", "run_notices"),
            ("workbench/app_state/sim_setup.rs", "plan_catalog"),
        ],
    ),
    (
        "rspice-app-workbench",
        &[
            ("lib.rs", "accessible_mirror"),
            ("lib.rs", "app"),
            ("lib.rs", "app_state"),
            ("lib.rs", "bound_keys"),
            ("lib.rs", "browser"),
            ("lib.rs", "choose_model"),
            ("lib.rs", "chrome"),
            ("lib.rs", "command_palette"),
            ("lib.rs", "confirmation"),
            ("lib.rs", "confirmation_state"),
            ("lib.rs", "console_views"),
            ("lib.rs", "dialogs"),
            ("lib.rs", "docks"),
            ("lib.rs", "editor_font"),
            ("lib.rs", "fact_grid"),
            ("lib.rs", "framework"),
            ("lib.rs", "layout"),
            ("lib.rs", "lifecycle"),
            ("lib.rs", "localization"),
            ("lib.rs", "navigation"),
            ("lib.rs", "navigator_tree"),
            ("lib.rs", "open_field"),
            ("lib.rs", "pane_focus"),
            ("lib.rs", "parts_table"),
            ("lib.rs", "problems_view"),
            ("lib.rs", "retired_documents"),
            ("lib.rs", "reveal"),
            ("lib.rs", "review_primitives"),
            ("lib.rs", "routing"),
            ("lib.rs", "schematic_pick"),
            ("lib.rs", "session"),
            ("lib.rs", "shortcuts"),
            ("lib.rs", "state"),
            ("lib.rs", "surfaces"),
            ("lib.rs", "text_document_model"),
            ("lib.rs", "text_editor"),
            ("lib.rs", "text_editor_commands"),
            ("lib.rs", "ui"),
            ("lib.rs", "virtual_text_editor"),
            ("lib.rs", "window_session"),
            ("lib.rs", "workbench"),
            ("lib.rs", "workbench_session"),
            ("workbench/app_state/session/shortcuts.rs", "category"),
            ("workbench/app_state/session/shortcuts.rs", "resolver"),
            ("workbench/chrome.rs", "activity_rail"),
            ("workbench/chrome.rs", "document_bar"),
            ("workbench/chrome.rs", "phone_navigation"),
            ("workbench/chrome.rs", "status_bar"),
            ("workbench/chrome.rs", "title_bar"),
            ("workbench/chrome.rs", "toolbar"),
            ("workbench/chrome/title_bar.rs", "application_menus"),
            ("workbench/chrome/title_bar.rs", "menu_entries"),
            ("workbench/chrome/toolbar.rs", "overflow"),
            ("workbench/docks.rs", "console"),
            ("workbench/docks.rs", "drawers"),
            ("workbench/docks.rs", "inspector"),
            ("workbench/docks.rs", "navigator"),
            ("workbench/docks/console.rs", "log_anchor"),
            ("workbench/docks/console.rs", "problems"),
            ("workbench/docks/console.rs", "runs"),
            ("workbench/docks/console.rs", "transcript"),
            ("workbench/docks/console/problems.rs", "arrange"),
            ("workbench/docks/console/problems.rs", "grid"),
            ("workbench/docks/console/transcript.rs", "lines"),
            ("workbench/docks/inspector.rs", "cell_parameters"),
            ("workbench/docks/inspector.rs", "shared"),
            ("workbench/docks/inspector.rs", "soa"),
            ("workbench/docks/navigator.rs", "rail"),
            ("workbench/framework.rs", "command_registry"),
            ("workbench/framework.rs", "dialogs"),
            ("workbench/framework.rs", "feature"),
            ("workbench/framework.rs", "folder_presence"),
            ("workbench/framework.rs", "host"),
            ("workbench/framework.rs", "ports"),
            ("workbench/framework.rs", "requests"),
            ("workbench/framework.rs", "run_view"),
            ("workbench/framework.rs", "system_clipboard"),
            ("workbench/framework.rs", "workbench_host"),
            ("workbench/framework/command_registry.rs", "ids"),
            ("workbench/framework/feature.rs", "harness"),
            ("workbench/routing.rs", "navigation"),
            ("workbench/routing.rs", "surface_catalog"),
            ("workbench/routing.rs", "surface_route"),
            ("workbench/surfaces.rs", "axis_values"),
            ("workbench/surfaces.rs", "memory_bands"),
            (
                "workbench/text_editor/text_editor_commands.rs",
                "veriloga_blocks",
            ),
            (
                "workbench/text_editor/text_editor_commands.rs",
                "veriloga_syntax",
            ),
        ],
    ),
];

/// Each application crate below the shell makes public exactly the modules
/// [`PUBLIC_MODULES`] lists for it.
///
/// The list is exact: a module that turns public for any other reason fails
/// it, as does one that stops being reached and is left public, and so does a
/// crate with no list.
#[test]
fn only_the_modules_a_crate_above_reaches_are_public() {
    let mut listed: BTreeMap<&str, BTreeSet<(String, String)>> = BTreeMap::new();
    for (krate, modules) in PUBLIC_MODULES {
        let modules = modules
            .iter()
            .map(|(file, name)| ((*file).to_owned(), (*name).to_owned()))
            .collect();
        assert!(
            listed.insert(*krate, modules).is_none(),
            "PUBLIC_MODULES lists {krate} twice"
        );
    }

    let mut measured: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for source in app_sources() {
        if source.krate == "rspice-app" {
            continue;
        }
        let file = source
            .shown
            .strip_prefix(&format!("{}/src/", source.krate))
            .expect("a source under its crate's src")
            .to_owned();
        let text = fs::read_to_string(&source.file)
            .unwrap_or_else(|error| panic!("read {}: {error}", source.shown));
        let public = measured.entry(source.krate).or_default();
        for line in strip_line_comments(&text).lines() {
            let Some(rest) = line.trim_start().strip_prefix("pub mod ") else {
                continue;
            };
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            public.insert((file.clone(), name));
        }
    }
    let below: BTreeSet<String> = app_src_dirs()
        .iter()
        .map(|dir| crate_of(dir))
        .filter(|krate| krate != "rspice-app")
        .collect();
    let read: BTreeSet<String> = measured.keys().cloned().collect();
    assert_eq!(
        read, below,
        "the public-module scan did not read every application crate below the shell; \
         a scan that reaches nothing there passes forever"
    );

    let mut failures = Vec::new();
    for (krate, public) in &measured {
        let Some(expected) = listed.get(krate.as_str()) else {
            failures.push(format!(
                "  {krate} has no list; add one naming its {} public modules",
                public.len()
            ));
            continue;
        };
        let added: Vec<_> = public.difference(expected).collect();
        let dropped: Vec<_> = expected.difference(public).collect();
        if !added.is_empty() || !dropped.is_empty() {
            failures.push(format!(
                "  {krate}\n    newly public: {added:?}\n    no longer public: {dropped:?}"
            ));
        }
    }
    for krate in listed.keys() {
        if !measured.contains_key(*krate) {
            failures.push(format!(
                "  {krate} is listed but is not an application crate"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "the public modules changed:\n{}\n\
         A module below the shell is public only because the shell or a crate above \
         reaches it by path. Update PUBLIC_MODULES in tests/app_conventions.rs to match \
         exactly.",
        failures.join("\n")
    );
}

/// No source file starts with a UTF-8 byte-order mark.
///
/// Three did. A BOM is invisible in every editor that matters, survives
/// copy-paste, and turns the first `//!` of a module into something a doc
/// tool can misread — so it is worth a test rather than a periodic sweep.
#[test]
fn source_files_have_no_byte_order_mark() {
    const BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
    let sources = app_sources();
    assert_reads_every_app_crate(
        "the byte-order-mark scan",
        sources.iter().map(|source| source.krate.as_str()),
    );
    let offenders: Vec<String> = sources
        .into_iter()
        .filter(|source| {
            fs::read(&source.file)
                .map(|bytes| bytes.starts_with(BOM))
                .unwrap_or(false)
        })
        .map(|source| source.shown)
        .collect();
    assert!(
        offenders.is_empty(),
        "these files begin with a UTF-8 BOM:\n  {}\nStrip the leading EF BB BF bytes.",
        offenders.join("\n  ")
    );
}

/// Every Rust source of every crate under `crates`, those outside the
/// application that draw menus and controls too.
fn every_crates_sources(crates: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = fs::read_dir(crates)
        .unwrap_or_else(|error| panic!("read {}: {error}", crates.display()))
        .map(|entry| entry.expect("directory entry").path().join("src"))
        .filter(|src| src.is_dir())
        .collect();
    roots.sort();
    for drawing in ["rspice-results-ui/src", "rspice-ui-kit/src"] {
        assert!(
            roots.iter().any(|root| root.ends_with(drawing)),
            "the scan must read {drawing}"
        );
    }
    roots.iter().flat_map(|root| rust_sources(root)).collect()
}

/// No closure that reads the window's state asks the window again.
///
/// egui lends its state under one lock for as long as such a closure runs. A
/// second read inside it waits behind a background thread that has come to
/// ask for a repaint meanwhile, and that thread waits for the first read to
/// end, so the window stands still for good. What the closure needs of the
/// context is read before it.
#[test]
fn no_read_of_the_window_asks_the_window_again() {
    const READS: [&str; 12] = [
        ".input(|",
        ".input_mut(|",
        ".data(|",
        ".data_mut(|",
        ".memory(|",
        ".memory_mut(|",
        ".viewport(|",
        ".viewport_mut(|",
        ".output(|",
        ".output_mut(|",
        ".options(|",
        ".options_mut(|",
    ];
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let mut offenders = Vec::new();
    for file in every_crates_sources(crates) {
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        if !READS.iter().any(|read| source.contains(read)) {
            continue;
        }
        let code: String = literal_spans(&source).1.into_iter().collect();
        for read in READS {
            for (at, _) in code.match_indices(read) {
                let mut depth = 1;
                let inside = code[at + read.len()..].split(|ch| {
                    depth += i32::from(ch == '(') - i32::from(ch == ')');
                    depth == 0
                });
                let asks_again = inside.take(1).any(|closure| {
                    closure
                        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                        .any(|word| word == "ctx")
                });
                if asks_again {
                    let line = code[..at].matches('\n').count() + 1;
                    offenders.push(format!("{}:{line}", file.display()));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these ask the context again while they hold its lock, which can freeze the window:\n  \
         {}\nRead what the closure needs before it.",
        offenders.join("\n  ")
    );
}

/// Every submenu row draws the workbench's chevron.
///
/// egui's own submenu button marks its row with U+23F5, which no bundled face
/// has, so it draws a missing-glyph box on every platform. Every crate's
/// interface letters in the bundled faces, so every crate opens its menus
/// through `rspice_ui_kit::widgets::menu_button`, the one place egui's
/// submenu row is replaced.
#[test]
fn every_submenu_row_draws_the_workbench_chevron() {
    const EGUI_SUBMENU_ROWS: [&str; 5] = [
        ".menu_button(",
        ".menu_image_button(",
        ".menu_image_text_button(",
        "SubMenuButton::new(",
        "SubMenuButton::RIGHT_ARROW",
    ];
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let helper = crates.join("rspice-ui-kit/src/widgets/menu_button.rs");
    let mut offenders = Vec::new();
    for file in every_crates_sources(crates) {
        if file == helper {
            continue;
        }
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        let code = strip_line_comments(&source);
        for (index, line) in code.lines().enumerate() {
            if EGUI_SUBMENU_ROWS.iter().any(|row| line.contains(row)) {
                let shown = file
                    .strip_prefix(crates)
                    .unwrap_or(&file)
                    .display()
                    .to_string()
                    .replace('\\', "/");
                offenders.push(format!("{shown}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these open a menu through egui's own button, whose submenu arrow no bundled face \
         has:\n  {}\nCall rspice_ui_kit::widgets::menu_button(ui, label, contents) instead.",
        offenders.join("\n  ")
    );
}

/// The source editor's own words, its completion list over a deck, the
/// words of Rename, Find references and Format document over a deck or a
/// Verilog-A source, a deck import's refusals, why a deck or one of its
/// files was not read, saved, exported or removed, and what a check or a run
/// went past of the engine's limits come from the message catalogue: a
/// reader in another language, or in the pseudo-locale that stands for one,
/// sees none of them in English.
///
/// A string literal in these files' production code that reads as words (a
/// capitalised word, or two words) is a sentence the catalogue does not
/// hold. Identifiers, test code, panic messages and the comment lines a deck
/// is written with are not read.
#[test]
fn the_source_editor_and_the_netlist_page_write_their_words_from_the_catalogue() {
    const FILES: &[&str] = &[
        "rspice-app-code/src/workbench/chrome/document_bar/code.rs",
        "rspice-app-code/src/workbench/docks/inspector/source_editing.rs",
        "rspice-app-code/src/workbench/surfaces/netlist.rs",
        "rspice-app-workbench/src/workbench/text_editor/text_editor_commands.rs",
        "rspice-app-workbench/src/workbench/text_editor/virtual_text_editor.rs",
        "rspice-app-workbench/src/workbench/text_editor/virtual_text_editor/accessibility.rs",
        "rspice-app-workbench/src/workbench/text_editor/virtual_text_editor/context_menu.rs",
        "rspice-app-workbench/src/workbench/text_editor/virtual_text_editor/touch.rs",
        "rspice-app-code/src/workbench/documents/netlist_document/completion.rs",
        "rspice-app-code/src/workbench/documents/netlist_document/references.rs",
        "rspice-app-code/src/workbench/app/dialogs/source_language_tools.rs",
        "rspice-app-code/src/workbench/documents/source_editing/language_services.rs",
        "rspice-app-code/src/workbench/app/dialogs/source_document.rs",
        "rspice-app-code/src/workbench/code/deck_run.rs",
        "rspice-app-code/src/workbench/code/netlist_first.rs",
        "rspice-app-code/src/workbench/code/netlist_format.rs",
        "rspice-app-code/src/workbench/docks/navigator/netlist/lib_sections.rs",
        "rspice-app-code/src/workbench/documents/netlist_document.rs",
        "rspice-app-code/src/workbench/documents/netlist_document/comparison.rs",
        "rspice-app-code/src/workbench/documents/netlist_document/editor.rs",
        "rspice-app-code/src/workbench/documents/netlist_document/language.rs",
        "rspice-app-code/src/workbench/documents/netlist_document/navigation.rs",
        "rspice-app-code/src/workbench/surfaces/netlist/deck_bands.rs",
        "rspice-app-code/src/workbench/surfaces/netlist/transfer.rs",
        "rspice-app-code/src/workbench/workflows/deck_import.rs",
        "rspice-app-code/src/workbench/documents/deck_files.rs",
        "rspice-app-code/src/workbench/documents/source_editing/source_files.rs",
        "rspice-app-code/src/workbench/documents/source_editing/source_edit_history.rs",
        "rspice-app-code/src/workbench/workflows/netlist_workflow.rs",
        "rspice-app-code/src/workbench/workflows/netlist_workflow/platform.rs",
        "rspice-app-code/src/workbench/menu_bar/netlist_actions.rs",
        "rspice-app-code/src/workbench/menu_bar/netlist_export.rs",
        "rspice-app-code/src/workbench/surfaces/netlist/generation.rs",
        "rspice-app/src/workbench/session/deck_transactions.rs",
        "rspice-app-workbench/src/workbench/localization/resource_refusal.rs",
    ];
    // A literal on a line that names an id, a panic, an assertion or a debug
    // dump is never shown to a reader.
    const NOT_SHOWN: [&str; 9] = [
        "Id::new(",
        ".debug_struct(",
        ".with(",
        "expect(",
        "panic!(",
        "unreachable!(",
        "assert",
        "#[error(",
        "include_str!(",
    ];
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let mut offenders = Vec::new();
    for file in FILES {
        let path = crates.join(file);
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let code = without_test_items(&source);
        let lines = code.lines().collect::<Vec<_>>();
        for (line, text) in string_literals(&code) {
            let written = lines.get(line - 1).copied().unwrap_or_default();
            // A SPICE comment card is a line of the deck's own file.
            let deck_text = text.starts_with("* ");
            if reads_as_words(&text)
                && !deck_text
                && !NOT_SHOWN.iter().any(|mark| written.contains(mark))
            {
                offenders.push(format!("{file}:{line}: {text:?}"));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these words are written in English in the code rather than taken from the \
         message catalogue:\n  {}\nAdd a MessageId for each and write it with \
         MessageCatalog::text or format.",
        offenders.join("\n  ")
    );
}

/// The Netlist workspace says what the engineer works with, never how RSpice
/// keeps it: no catalogue entry its files write holds "owned", "seal",
/// "authority", "origin", "artifact", "primary", or the parser's "Eof".
///
/// The entries are the ones its production code names as `MessageId::...`,
/// read against the catalogue's English.
#[test]
fn the_netlist_workspace_writes_no_word_of_the_machinery() {
    const ROOTS: &[&str] = &[
        "rspice-app-code/src/workbench/surfaces/netlist.rs",
        "rspice-app-code/src/workbench/surfaces/netlist",
        "rspice-app-code/src/workbench/documents/netlist_document.rs",
        "rspice-app-code/src/workbench/documents/netlist_document",
        "rspice-app-code/src/workbench/documents/netlist_tabs.rs",
        "rspice-app-code/src/workbench/documents/deck_files.rs",
        "rspice-app-workbench/src/workbench/text_editor/virtual_text_editor.rs",
        "rspice-app-workbench/src/workbench/text_editor/virtual_text_editor",
        "rspice-app-workbench/src/workbench/text_editor/text_editor_commands.rs",
        "rspice-app-code/src/workbench/docks/navigator/netlist.rs",
        "rspice-app-code/src/workbench/docks/navigator/netlist",
        "rspice-app-code/src/workbench/docks/inspector/source_editing.rs",
        "rspice-app-code/src/workbench/chrome/document_bar/code.rs",
        "rspice-app-code/src/workbench/code",
        "rspice-app-code/src/workbench/menu_bar/netlist_actions.rs",
        "rspice-app-code/src/workbench/menu_bar/netlist_export.rs",
        "rspice-app-code/src/workbench/workflows",
        "rspice-app-code/src/workbench/app/dialogs/source_document.rs",
    ];
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let catalogue_path = crates.join("rspice-app-workbench/src/workbench/localization.rs");
    let catalogue = fs::read_to_string(&catalogue_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", catalogue_path.display()));
    let english = catalogue
        .lines()
        .filter_map(|line| {
            let (name, text) = line.trim().split_once(" => ")?;
            let text = text
                .strip_suffix(',')?
                .strip_prefix('"')?
                .strip_suffix('"')?;
            Some((name, text))
        })
        .collect::<std::collections::HashMap<_, _>>();
    let banned = |word: &str| {
        word == "owned"
            || word.starts_with("seal")
            || word.starts_with("unseal")
            || word.starts_with("authorit")
            || word == "origin"
            || word == "origins"
            || word.starts_with("artifact")
            || word == "primary"
            || word == "eof"
    };
    let mut files = Vec::new();
    for root in ROOTS {
        let path = crates.join(root);
        if path.is_dir() {
            files.extend(rust_sources(&path));
        } else {
            files.push(path);
        }
    }
    let mut read = std::collections::BTreeSet::new();
    let mut offenders = Vec::new();
    for file in files {
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name == "tests.rs" || name.ends_with("_tests.rs") {
            continue;
        }
        let source = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        let code = without_test_items(&source);
        for (at, _) in code.match_indices("MessageId::") {
            let id = code[at + "MessageId::".len()..]
                .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .next()
                .unwrap_or("");
            let Some(text) = english.get(id) else {
                continue;
            };
            if !read.insert(id.to_owned()) {
                continue;
            }
            let lower = text.to_lowercase();
            if lower.split(|ch: char| !ch.is_alphabetic()).any(banned) {
                offenders.push(format!("{id}: {text:?}"));
            }
        }
    }
    assert!(
        read.len() > 200,
        "the scan read {} catalogue entries; the Netlist workspace writes far more",
        read.len()
    );
    assert!(
        offenders.is_empty(),
        "these Netlist workspace words name RSpice's machinery rather than the \
         engineer's deck:\n  {}",
        offenders.join("\n  ")
    );
}

/// Simulate says what the engineer works with, never how RSpice keeps its
/// records.
///
/// The Simulate workspace's rule: no receipt, revision, identity, instance,
/// lifecycle, preflight, dispatch, authority, manifest, digest, budget,
/// tombstone, lineage, provenance, fail-closed, transaction, committed or
/// schema anywhere a user reads (a label, a hover, a dialog, the Console, a
/// status line, an error). Identities and revisions stay in the files and
/// the code. Nor "simulation plan" or "simulation root", the code's names for
/// the test and the design it simulates, and no refusal opens on a
/// "Correct …:" heading: it names the analysis and says the change.
///
/// The scan reads the shipped code of the crates Simulate is drawn and run
/// from, and of the files whose sentences reach it from below: the test's
/// refusals and findings, a run's preparation errors, the Console and the
/// run notices.
///
/// - A string literal is words a user may read when it reads as words
///   ([`reads_as_words`]) or holds a space once its `{…}` placeholders are
///   taken out: `"Instance"` and `"{} · revision {}"` are words, while a key
///   such as `"plan_revision"` and a placeholder such as `"{identity}"` are
///   not.
/// - A word is compared whole, `_` included, so an identifier such as
///   `source_revision` named inside a sentence is not the word.
/// - A literal is not shown when it is an argument, at any depth, of one of
///   [`NOT_SHOWN_CALLS`] (a panic, an assertion, an `expect`, a log macro, a
///   debug dump, a widget id), or sits in an attribute other than
///   `#[error(...)]`, whose text is the error's `Display`.
/// - Test code is not read: a `#[cfg(test)]` item, and every file reached
///   only through a test-only `mod` declaration.
#[test]
fn the_simulate_workspace_writes_no_record_keeping_word() {
    const ROOTS: &[&str] = &[
        "rspice-app-simulate/src",
        "rspice-app-runs/src",
        "rspice-simulation-contract/src",
        "rspice-app-state/src/workbench/app_state/model/plan_outcome.rs",
        "rspice-app-state/src/workbench/app_state/diagnostic_store.rs",
        "rspice-app-state/src/workbench/app_state/diagnostic_store",
        "rspice-app-workbench/src/workbench/docks/console.rs",
        "rspice-app-workbench/src/workbench/docks/console",
        "rspice-simulation/src/execution.rs",
        "rspice-simulation/src/execution",
    ];
    let (read, offenders) = words_a_user_reads(ROOTS, |words| {
        let mut found = record_keeping_words(words);
        found.extend(heading_refusal(words));
        found
    });
    assert!(
        read > 5_000,
        "the scan read {read} string literals; Simulate's crates hold far more"
    );
    assert!(
        offenders.is_empty(),
        "these words a user reads say how RSpice keeps its records; say what the user works \
         with, or what to change:\n  {}",
        offenders.join("\n  ")
    );
}

/// How many string literals the shipped code under `roots` holds, and each
/// one a user may read that holds a word `refused` returns, as a line that
/// names the file, the line, the words and the text. What is read and what is
/// passed over is told at [`the_simulate_workspace_writes_no_record_keeping_word`].
fn words_a_user_reads(
    roots: &[&str],
    refused: impl Fn(&str) -> Vec<String>,
) -> (usize, Vec<String>) {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let mut files = Vec::new();
    for root in roots {
        let path = crates.join(root);
        if path.is_dir() {
            files.extend(rust_sources(&path));
        } else {
            assert!(
                path.is_file(),
                "{root} is gone; the scan would pass on nothing"
            );
            files.push(path);
        }
    }
    let test_only = test_only_module_paths(&files);
    let mut read = 0_usize;
    let mut offenders = Vec::new();
    for file in &files {
        if test_only
            .iter()
            .any(|module| file == &module.with_extension("rs") || file.starts_with(module))
        {
            continue;
        }
        let source = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        let code = without_test_items(&source);
        let (literals, blanked) = literal_spans(&code);
        for literal in literals {
            read += 1;
            let words = without_placeholders(&literal.text);
            let prose = reads_as_words(&words) || words.trim().contains(char::is_whitespace);
            if !prose || shown_nowhere(&blanked, literal.start) {
                continue;
            }
            let found = refused(&words);
            if !found.is_empty() {
                let shown = file
                    .strip_prefix(crates)
                    .unwrap_or(file)
                    .display()
                    .to_string()
                    .replace('\\', "/");
                offenders.push(format!(
                    "{shown}:{}: {} in {:?}",
                    literal.line,
                    found.join(", "),
                    literal.text
                ));
            }
        }
    }
    (read, offenders)
}

/// Models says what the engineer works with: a model file, a part, a section
/// and the project, never how RSpice keeps them.
///
/// None of the words of [`model_keeping_words`] stands in a sentence of the
/// Models workspace, of the crates that read, keep and run its model files,
/// or of the places that open it from another workspace. Their errors reach
/// the Console and Problems as they are written here. The scan reads and
/// passes over what the Simulate workspace's does.
#[test]
fn the_models_workspace_writes_no_model_keeping_word() {
    const ROOTS: &[&str] = &[
        "rspice-app-models/src",
        "rspice-model-library/src",
        "rspice-simulation/src/model_sources.rs",
        "rspice-simulation/src/model_sources",
        "rspice-core-netlist/src/library.rs",
        "rspice-core-netlist/src/library",
        "rspice-app-state/src/state/model_library.rs",
        "rspice-app-state/src/state/model_library",
        "rspice-app-state/src/workbench/app_state/model/model_file_edits.rs",
        "rspice-app-state/src/workbench/app_state/design_history.rs",
        "rspice-app-state/src/workbench/app_state/parts_index.rs",
        "rspice-app-services/src/io/project_execution.rs",
        "rspice-app-workbench/src/workbench/app/dialogs/choose_model.rs",
        "rspice-app-workbench/src/workbench/app/parts_table.rs",
        "rspice-app-simulate/src/workbench/surfaces/simulate/page_models.rs",
        "rspice-app-simulate/src/workbench/surfaces/simulate/page_models",
        "rspice-app-project/src/workbench/surfaces/project/dependencies.rs",
        "rspice-app-project/src/workbench/docks/inspector/project/dependency.rs",
    ];
    let (read, offenders) = words_a_user_reads(ROOTS, model_keeping_words);
    assert!(
        read > 2_000,
        "the scan read {read} string literals; the crates Models is made of hold far more"
    );
    assert!(
        offenders.is_empty(),
        "these words a user reads say how RSpice keeps its model files; say which file or part, \
         what happened, and what to do:\n  {}",
        offenders.join("\n  ")
    );
}

/// The words of [`the_models_workspace_writes_no_model_keeping_word`] in
/// `words`, each as written there, lowercased.
///
/// Two phrases are passed over: "IEEE 1735 protected envelope", the standard's
/// own name for a block it encrypts, and "threshold drift", what temperature
/// does to a transistor rather than to a model file. A device parameter is one
/// word of its own (DRIFTPARAMA), so it is none of these. PDK is a word the
/// palette is searched by, and no page shows it.
fn model_keeping_words(words: &str) -> Vec<String> {
    const FORMS: [&str; 32] = [
        "pinned",
        "unpinned",
        "repinned",
        "drift",
        "drifts",
        "drifted",
        "drifting",
        "contested",
        "closure",
        "closures",
        "provider",
        "providers",
        "retain",
        "retains",
        "retained",
        "retaining",
        "retention",
        "corpus",
        "facet",
        "facets",
        "candidate",
        "candidates",
        "envelope",
        "envelopes",
        "consumer",
        "consumers",
        "governed",
        "governs",
        "fail-closed",
        "fails-closed",
        "pdk",
        "pdks",
    ];
    const PHRASES: [(&str, &str); 3] = [
        ("pack", "contract"),
        ("fail", "closed"),
        ("fails", "closed"),
    ];
    let lower = words
        .to_lowercase()
        .replace("ieee 1735 protected envelope", "")
        .replace("threshold drift", "");
    let tokens = lower
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')))
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let mut found = tokens
        .iter()
        .filter(|token| FORMS.contains(token) || token.starts_with("qualif"))
        .map(|token| (*token).to_owned())
        .collect::<Vec<_>>();
    found.extend(
        tokens
            .windows(2)
            .filter(|pair| PHRASES.contains(&(pair[0], pair[1])))
            .map(|pair| format!("{} {}", pair[0], pair[1])),
    );
    found.sort();
    found.dedup();
    found
}

/// The calls whose string arguments no user reads: a panic or an assertion
/// (a fault in RSpice, not a sentence for its user), an `expect`, a log
/// macro (the developer log, which the Console does not show), a debug dump
/// and a widget id. A path is matched by its last segment, and `Id::new` by
/// its last two.
const NOT_SHOWN_CALLS: [&str; 20] = [
    "expect",
    "expect_err",
    "panic!",
    "unreachable!",
    "todo!",
    "unimplemented!",
    "assert!",
    "assert_eq!",
    "assert_ne!",
    "debug_assert!",
    "debug_assert_eq!",
    "debug_assert_ne!",
    "trace!",
    "debug!",
    "info!",
    "warn!",
    "error!",
    "debug_struct",
    "include_str!",
    "Id::new",
];

/// The record-keeping words of [`the_simulate_workspace_writes_no_record_keeping_word`]
/// in `words`, each as written there, lowercased.
fn record_keeping_words(words: &str) -> Vec<String> {
    const FORMS: [&str; 45] = [
        "receipt",
        "receipts",
        "revision",
        "revisions",
        "identity",
        "identities",
        "instance",
        "instances",
        "lifecycle",
        "lifecycles",
        "preflight",
        "preflights",
        "dispatch",
        "dispatches",
        "dispatched",
        "dispatching",
        "authority",
        "authorities",
        "authorize",
        "authorizes",
        "authorized",
        "authorization",
        "authorise",
        "authorised",
        "authorisation",
        "manifest",
        "manifests",
        "digest",
        "digests",
        "budget",
        "budgets",
        "tombstone",
        "tombstones",
        "tombstoned",
        "lineage",
        "provenance",
        "transaction",
        "transactions",
        "transactional",
        "committed",
        "schema",
        "schemas",
        "fail-closed",
        "fails-closed",
        "failed-closed",
    ];
    let lower = words.to_lowercase();
    let tokens = lower
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let mut found = tokens
        .iter()
        .filter(|token| FORMS.contains(token))
        .map(|token| (*token).to_owned())
        .collect::<Vec<_>>();
    // "Fail closed", "fails closed" and "fail-closed" are one phrase.
    found.extend(
        tokens
            .windows(2)
            .filter(|pair| matches!(pair[0], "fail" | "fails" | "failed") && pair[1] == "closed")
            .map(|pair| format!("{}-{}", pair[0], pair[1])),
    );
    // "Simulation plan" and "simulation root" are the code's names for the
    // test and the design it simulates; "simulation-plan" is the same phrase.
    found.extend(
        tokens
            .windows(2)
            .filter(|pair| {
                pair[0] == "simulation" && matches!(pair[1], "plan" | "plans" | "root" | "roots")
            })
            .map(|pair| format!("{} {}", pair[0], pair[1])),
    );
    // "Run set" is the code's name for what the Corners & sweeps page holds;
    // "run-set" and "Run Set's" are the same phrase. Read word by word, so an
    // id that runs it into other words ("run-set-bar") is no prose.
    let spoken = lower
        .split_whitespace()
        .map(|word| {
            let word = word.trim_matches(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'));
            word.split('\'').next().unwrap_or(word)
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    found.extend(
        spoken
            .windows(2)
            .filter(|pair| pair[0] == "run" && matches!(pair[1], "set" | "sets"))
            .map(|_| "run set".to_owned()),
    );
    found.extend(
        spoken
            .iter()
            .filter(|word| matches!(**word, "run-set" | "run-sets"))
            .map(|word| (*word).to_owned()),
    );
    found.sort();
    found.dedup();
    found
}

/// A refusal that opens on a "Correct …:" heading, as "Correct simulation
/// plan: {issue}" or "Correct {name}: {error}" did, rather than naming the
/// analysis and saying the change. Only a colon before the first full stop
/// counts, so "Correct the stop time." is a sentence, not a heading.
fn heading_refusal(words: &str) -> Option<String> {
    let lower = words.trim_start().to_lowercase();
    let first_sentence = lower.split('.').next().unwrap_or_default();
    (lower.starts_with("correct ") && first_sentence.contains(':'))
        .then(|| "a \"Correct …:\" heading".to_owned())
}

/// `text` with every `{…}` placeholder of a format string taken out, each
/// left as a space: a placeholder names a value, not a word a reader sees.
fn without_placeholders(text: &str) -> String {
    let mut words = String::with_capacity(text.len());
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '{' => depth += 1,
            '}' if depth > 0 => {
                depth -= 1;
                words.push(' ');
            }
            _ if depth == 0 => words.push(ch),
            _ => {}
        }
    }
    words
}

/// Whether the literal starting at `start` in `blanked` (code with comments
/// and literal bodies blanked) is never shown: an argument, at any depth, of
/// one of [`NOT_SHOWN_CALLS`], or text inside an attribute other than
/// `#[error(...)]`. The walk goes outwards from the literal through every
/// enclosing call, and stops at the block or statement it sits in.
fn shown_nowhere(blanked: &[char], start: usize) -> bool {
    let mut depth = 0usize;
    let mut index = start;
    while index > 0 {
        index -= 1;
        match blanked[index] {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' if depth > 0 => depth -= 1,
            '(' => {
                let mut end = index;
                while end > 0 && blanked[end - 1].is_whitespace() {
                    end -= 1;
                }
                let mut begin = end;
                while begin > 0
                    && (blanked[begin - 1].is_alphanumeric()
                        || matches!(blanked[begin - 1], '_' | '!' | ':'))
                {
                    begin -= 1;
                }
                let callee = blanked[begin..end].iter().collect::<String>();
                let last = callee.rsplit("::").next().unwrap_or_default();
                if NOT_SHOWN_CALLS.contains(&last) || callee.ends_with("Id::new") {
                    return true;
                }
            }
            '[' if index > 0 && blanked[index - 1] == '#' => {
                let attribute = blanked[index + 1..].iter().take(6).collect::<String>();
                return attribute != "error(";
            }
            '{' => return false,
            ';' if depth == 0 => return false,
            _ => {}
        }
    }
    false
}

/// The modules `files` declare test-only (`#[cfg(test)] mod tests;`, or a
/// `cfg` that requires `test`), each as the path of its directory without
/// an extension: the file is that path with `.rs`, and its own submodules
/// sit under it.
fn test_only_module_paths(files: &[PathBuf]) -> Vec<PathBuf> {
    let mut modules = Vec::new();
    for file in files {
        let source = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        let lines = source.lines().map(str::trim).collect::<Vec<_>>();
        let base = match file.file_name().and_then(|name| name.to_str()) {
            Some("lib.rs" | "main.rs") => file.parent().map(Path::to_path_buf),
            _ => Some(file.with_extension("")),
        };
        let Some(base) = base else {
            continue;
        };
        for (index, line) in lines.iter().enumerate() {
            let test_only = line.starts_with("#[cfg(test)]")
                || line.starts_with("#[cfg(all(test,")
                || line.starts_with("#[cfg(any(test,");
            if !test_only {
                continue;
            }
            // The item follows the attribute on its line, or on the next
            // line that is not another attribute.
            let after = line.find(")]").map_or("", |at| line[at + 2..].trim());
            let item = if after.is_empty() {
                lines[index + 1..]
                    .iter()
                    .find(|line| !line.starts_with("#["))
                    .copied()
                    .unwrap_or_default()
            } else {
                after
            };
            let item = item
                .strip_prefix("pub(crate) ")
                .or_else(|| item.strip_prefix("pub(super) "))
                .or_else(|| item.strip_prefix("pub "))
                .unwrap_or(item);
            if let Some(name) = item
                .strip_prefix("mod ")
                .and_then(|rest| rest.strip_suffix(';'))
            {
                modules.push(base.join(name.trim()));
            }
        }
    }
    modules
}

/// Whether a string literal's text reads as words a reader sees: it starts
/// with a capital and a small letter, or holds two words of letters.
fn reads_as_words(text: &str) -> bool {
    let mut chars = text.chars();
    let capitalised = chars.next().is_some_and(char::is_uppercase)
        && chars.next().is_some_and(char::is_lowercase);
    let words = text
        .split(' ')
        .filter(|word| word.chars().count() > 1 && word.chars().all(char::is_alphabetic))
        .count();
    capitalised || words >= 2
}

/// The string literals of `code`, each with the one-based line it starts
/// on; comments, character literals and lifetimes are passed over, and a
/// raw string is read to its closing quote and hashes.
fn string_literals(code: &str) -> Vec<(usize, String)> {
    literal_spans(code)
        .0
        .into_iter()
        .map(|literal| (literal.line, literal.text))
        .collect()
}

/// One string literal of a source file.
struct Literal {
    /// The index, in characters, of its opening quote (or of the `r` of a
    /// raw string).
    start: usize,
    /// The one-based line it starts on.
    line: usize,
    text: String,
}

/// The string literals of `code`, and `code` as characters with every
/// comment, character literal and string literal blanked to spaces, line
/// breaks kept: the code a reader of calls and brackets sees, which a brace
/// or a quote inside a literal cannot unbalance.
fn literal_spans(code: &str) -> (Vec<Literal>, Vec<char>) {
    let chars = code.chars().collect::<Vec<_>>();
    let mut blanked = chars.clone();
    let mut blank = |from: usize, to: usize| {
        for ch in blanked.iter_mut().take(to).skip(from) {
            if *ch != '\n' {
                *ch = ' ';
            }
        }
    };
    let at = |index: usize| chars.get(index).copied();
    let mut literals = Vec::new();
    let mut line = 1;
    let mut index = 0;
    while let Some(ch) = at(index) {
        match ch {
            '\n' => {
                line += 1;
                index += 1;
            }
            '/' if at(index + 1) == Some('/') => {
                let from = index;
                while at(index).is_some_and(|ch| ch != '\n') {
                    index += 1;
                }
                blank(from, index);
            }
            '/' if at(index + 1) == Some('*') => {
                let from = index;
                index += 2;
                while at(index).is_some() && !(at(index) == Some('*') && at(index + 1) == Some('/'))
                {
                    if at(index) == Some('\n') {
                        line += 1;
                    }
                    index += 1;
                }
                index += 2;
                blank(from, index);
            }
            '\'' if at(index + 1) == Some('\\') => {
                // An escaped character: past the escape, then to the quote.
                let from = index;
                index += 3;
                while at(index).is_some_and(|ch| ch != '\'') {
                    index += 1;
                }
                index += 1;
                blank(from, index);
            }
            '\'' if at(index + 2) == Some('\'') => {
                blank(index, index + 3);
                index += 3;
            }
            'r' if index == 0
                || !at(index - 1)
                    .is_some_and(|before| before.is_alphanumeric() || before == '_') =>
            {
                let mut open = index + 1;
                while at(open) == Some('#') {
                    open += 1;
                }
                if at(open) != Some('"') {
                    index += 1;
                    continue;
                }
                let hashes = open - index - 1;
                let start = line;
                let mut end = open + 1;
                let mut text = String::new();
                while let Some(ch) = at(end) {
                    if ch == '"' && (1..=hashes).all(|offset| at(end + offset) == Some('#')) {
                        break;
                    }
                    if ch == '\n' {
                        line += 1;
                    }
                    text.push(ch);
                    end += 1;
                }
                literals.push(Literal {
                    start: index,
                    line: start,
                    text,
                });
                blank(open, end + 1 + hashes);
                index = end + 1 + hashes;
            }
            '"' => {
                let from = index;
                let start = line;
                let mut text = String::new();
                index += 1;
                while let Some(ch) = at(index) {
                    match ch {
                        '"' => break,
                        '\\' => {
                            if let Some(escaped) = at(index + 1) {
                                if escaped == '\n' {
                                    line += 1;
                                }
                                text.push(escaped);
                            }
                            index += 2;
                            continue;
                        }
                        '\n' => line += 1,
                        _ => {}
                    }
                    text.push(ch);
                    index += 1;
                }
                literals.push(Literal {
                    start: from,
                    line: start,
                    text,
                });
                index += 1;
                blank(from, index);
            }
            _ => index += 1,
        }
    }
    (literals, blanked)
}

/// Every module says what it is.
///
/// A module with no `//!` header fails the build.
///
/// The bar is not a restatement of the module path. Where a module encodes a
/// rule its code does not make obvious — why an order matters, what a receipt
/// is pinned to, what a silent fallback would hide — the header says so.
#[test]
fn modules_explain_themselves() {
    let sources = app_sources();
    assert_reads_every_app_crate(
        "the module-doc scan",
        sources.iter().map(|source| source.krate.as_str()),
    );
    let undocumented: Vec<String> = sources
        .into_iter()
        .filter(|source| {
            !fs::read_to_string(&source.file)
                .unwrap_or_default()
                .lines()
                .next()
                .is_some_and(|line| line.trim_start().starts_with("//!"))
        })
        .map(|source| source.shown)
        .collect();

    assert!(
        undocumented.is_empty(),
        "these modules do not say what they are:\n  {}\n\
         Open each with a `//!` header. Name what the module holds, and what \
         a reader could not infer from the code.",
        undocumented.join("\n  ")
    );
}

/// The application's crates use one module-file convention: `foo.rs` beside `foo/`.
///
/// It previously mixed both forms, sometimes inside the same directory —
/// `dialogs/` held `hardcopy.rs` + `hardcopy/` next to `library/mod.rs`.
/// Picking one makes a module's own file findable by name instead of by
/// remembering which style its author used.
#[test]
fn modules_use_the_sibling_file_convention_not_mod_rs() {
    let sources = app_sources();
    assert_reads_every_app_crate(
        "the sibling-file scan",
        sources.iter().map(|source| source.krate.as_str()),
    );
    let offenders: Vec<String> = sources
        .into_iter()
        .filter(|source| source.file.file_name().is_some_and(|name| name == "mod.rs"))
        .map(|source| source.shown)
        .collect();
    assert!(
        offenders.is_empty(),
        "these modules use `mod.rs` instead of a sibling `foo.rs`:\n  {}\n\
         Rename `foo/mod.rs` to `foo.rs`, leaving `foo/` for its submodules.\n\
         Note that `include_str!` inside a moved file resolves against the new \
         parent directory, so self-referencing test fixtures need updating too.",
        offenders.join("\n  ")
    );
}

#[test]
fn every_production_dialog_callsite_supplies_a_description() {
    let source_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut sources: Vec<PathBuf> = app_sources()
        .into_iter()
        .map(|source| source.file)
        .collect();
    sources.extend(rust_sources(&source_root.join("rspice-ui-kit/src")));
    sources.extend(rust_sources(&source_root.join("rspice-results-ui/src")));

    let mut audited = 0;
    let mut read = BTreeSet::new();
    let mut missing = Vec::new();
    for path in sources {
        let relative = path
            .strip_prefix(source_root)
            .expect("source beneath crate root")
            .to_string_lossy()
            .replace('\\', "/");
        // The primitive contains deliberately partial construction tests.
        // The command form forwards its own caller's purpose text, so the
        // audit belongs at those callers. Extracted test modules are also
        // non-production sources and may intentionally exercise incomplete
        // builder chains.
        if relative.ends_with("/tests.rs")
            || relative.contains("/tests/")
            || matches!(
                relative.as_str(),
                "rspice-ui-kit/src/widgets/dialog.rs" | "rspice-ui-kit/src/widgets/command_form.rs"
            )
        {
            continue;
        }

        read.insert(relative.split('/').next().unwrap_or_default().to_owned());
        let source = std::fs::read_to_string(&path).expect("read Rust source");
        let production_source = source.split("\n#[cfg(test)]").next().unwrap_or(&source);
        for (offset, _) in production_source.match_indices("Dialog::new(") {
            if offset > 0
                && (production_source.as_bytes()[offset - 1].is_ascii_alphanumeric()
                    || production_source.as_bytes()[offset - 1] == b'_')
            {
                // Exclude other types whose names end in `Dialog`, such
                // as native `FileDialog` and persisted dialog-state data.
                continue;
            }
            audited += 1;
            let tail = &production_source[offset..];
            let chain_end = [
                tail.find(".show("),
                tail.find(".show_with_initial_body_focus("),
                tail.find(';'),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(tail.len());
            if !tail[..chain_end].contains(".description(") {
                let line = production_source[..offset]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count()
                    + 1;
                missing.push(format!("{relative}:{line}"));
            }
        }
    }

    assert!(audited > 0, "source audit did not find a production dialog");
    assert_reads_every_app_crate(
        "the dialog-description audit",
        read.iter().map(String::as_str),
    );
    assert!(
        missing.is_empty(),
        "production dialogs must publish explicit purpose text:\n{}",
        missing.join("\n")
    );
}

/// The UI crates this file's accessibility scan covers beside every
/// application crate, relative to the workspace's `crates/` directory.
const PAINTED_UI_CRATES: &[&str] = &[
    "rspice-ui-kit/src",
    "rspice-results-ui/src",
    "rspice-schematic-editor/src",
];

/// Row helpers that paint words and publish nothing a screen reader can
/// reach, recorded by file and by the function they sit in.
///
/// This is a debt list, not a dispensation. Every entry is a row, a cell, a
/// header or a chip whose text renders correctly and is invisible to
/// assistive technology, and each one is fixed the same way: give the row a
/// response, call `widget_info` on it for the role and the bounds, then state
/// the pair through the AccessKit builder. Delete the entry in the same
/// commit as the fix — an entry whose site is clean fails this test, so the
/// list cannot rot into a record of problems that no longer exist.
///
/// It began at 62 entries because the class was 62 sites wide and fixing
/// them is a program rather than a change. It was measured, not estimated: the two
/// known-worst sites were repaired first — a save dialog's rows, and
/// `models/manager/paint.rs::property`, which painted all three columns of
/// every property of every card in that workspace and published nothing at
/// all — and this is what was left.
const UNPUBLISHED_PAINTED_ROWS: &[&str] = &[
    "rspice-app-results/src/workbench/docks/inspector/results.rs::trace_colour_row",
    "rspice-app-simulate/src/workbench/surfaces/simulate/analysis_form/rows.rs::property_row",
    "rspice-app-workbench/src/workbench/docks/drawers.rs::mobile_navigation_dialog",
    "rspice-app-workbench/src/workbench/docks/drawers.rs::mobile_navigation_group",
    "rspice-app/src/workbench/app/dialogs/help.rs::render_shortcuts_help_dialog",
    "rspice-app-design/src/workbench/design/navigator.rs::tabs",
    "rspice-app-project/src/workbench/surfaces/project/landing.rs::compact_section_header",
    "rspice-results-ui/src/waves/expression_editor.rs::show",
    "rspice-schematic-editor/src/property_values.rs::render_value_editor",
    "rspice-ui-kit/src/widgets/canvas_entry.rs::paint_status",
    "rspice-ui-kit/src/widgets/command_form.rs::list_entry",
    "rspice-ui-kit/src/widgets/form.rs::kv_row",
];

/// `source` with every `#[cfg(test)]` item blanked, line for line.
///
/// The crate's own `source_guard::without_test_items` does this for scans that
/// live inside the library. An integration test cannot reach it, so the rule
/// is restated here: cutting the file at the first `#[cfg(test)]` — which the
/// dialog-purpose audit above does — leaves everything after an early test
/// module unscanned, and that is not a small gap. The models workspace's
/// painter module declares a test module a third of the way down; cutting
/// there hid `property`, the single worst accessibility defect in the
/// product, from the very scan written to find it.
///
/// Removed lines become empty ones so the line a match sits on is still the
/// line in the file.
fn without_test_items(source: &str) -> String {
    const ATTRIBUTE: &str = "#[cfg(test)]";
    let lines = source.lines().collect::<Vec<_>>();
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        // `#[cfg(all(test, …))]` marks a test item as surely as the bare
        // attribute does.
        let attribute = line.trim_start();
        let Some(rest) = attribute.strip_prefix(ATTRIBUTE).or_else(|| {
            attribute
                .strip_prefix("#[cfg(all(test,")
                .and_then(|rest| rest.split_once(")]"))
                .map(|(_, after)| after)
        }) else {
            kept.push(line);
            index += 1;
            continue;
        };
        let indent = line.len() - line.trim_start().len();
        kept.push("");
        index += 1;
        let mut item = rest.trim();
        let mut opened = false;
        loop {
            let trimmed = item.trim_end();
            if !opened && trimmed.matches('{').count() > trimmed.matches('}').count() {
                opened = true;
            }
            let closed = if opened {
                // The closer of a braced item is the only `}` at the
                // attribute's own indentation; its contents are indented
                // further. Reading the end that way rather than by counting
                // braces keeps a brace inside a string from moving it.
                trimmed.trim_start().starts_with('}')
                    && item.len() - item.trim_start().len() == indent
            } else {
                // Balanced braces on the first line finish the item here — a
                // one-line `fn`, or a `use` naming a brace list. So does a
                // statement, an out-of-line `mod`, or an attributed field.
                trimmed.contains('{') || trimmed.ends_with(';') || trimmed.ends_with(',')
            };
            if closed || index >= lines.len() {
                break;
            }
            item = lines[index];
            kept.push("");
            index += 1;
        }
    }
    kept.join("\n")
}

/// The function a line sits in, by the nearest `fn` declared above it.
///
/// A line number would rot on the next edit anywhere above it; a function
/// name survives one, which is what makes [`UNPUBLISHED_PAINTED_ROWS`] a list
/// a reader can check against the source.
fn enclosing_fn(lines: &[&str], index: usize) -> String {
    for line in lines[..=index].iter().rev() {
        let mut rest = line.trim_start();
        if let Some(after) = rest.strip_prefix("pub") {
            let after = after.strip_prefix('(').map_or(after, |inner| {
                inner.split_once(')').map_or(inner, |(_, tail)| tail)
            });
            if after.starts_with(' ') {
                rest = after.trim_start();
            }
        }
        for keyword in ["const ", "async ", "unsafe "] {
            rest = rest.strip_prefix(keyword).unwrap_or(rest).trim_start();
        }
        if let Some(name) = rest.strip_prefix("fn ") {
            let name: String = name
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                return name;
            }
        }
    }
    "<file>".to_owned()
}

/// The response identifier an `accesskit_node_builder` call is keyed on.
fn builder_response(line: &str) -> Option<String> {
    let tail = line.split_once("accesskit_node_builder(")?.1.trim_start();
    let tail = tail.strip_prefix('&').unwrap_or(tail);
    let name: String = tail
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        return None;
    }
    // `let response_id = response.id` is the same response under another name.
    Some(name.strip_suffix("_id").unwrap_or(&name).to_owned())
}

/// Does `line` bind `name`, either alone or as the second half of an
/// `allocate_exact_size` tuple?
fn binds(line: &str, name: &str) -> bool {
    let squeezed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    squeezed.contains(&format!(", {name}) ="))
        || squeezed.contains(&format!("let {name} ="))
        || squeezed.contains(&format!("let mut {name} ="))
}

fn allocates(window: &str) -> bool {
    [
        "allocate_exact_size",
        "allocate_response",
        "allocate_at_least",
    ]
    .iter()
    .any(|call| window.contains(call))
}

/// Does `window` paint text through the raw painter?
fn paints_text(window: &str) -> bool {
    window.match_indices("painter()").any(|(at, _)| {
        let reach = window.len().min(at + 200);
        window[at..reach].contains(".text(")
    })
}

/// Everything a surface paints must also reach assistive technology.
///
/// Two shapes of the same bug, and the second is the first with its visible
/// half missing:
///
/// 1. **A node created but never given a role or bounds.**
///    `Context::accesskit_node_builder` *creates* the node, so a helper that
///    calls only the builder looks like it published something. Only
///    `Response::widget_info` fills in the role and the geometry, and a node
///    with neither is `Role::Unknown` at no position: unreachable by any
///    assistive technology, and dropped outright by
///    `tools/ci/browser_workbench.py::controls()`, which appends a node only
///    `if bounds:`. This is how the whole body of a save dialog —
///    every fact row and the entire change preview — rendered correctly and
///    was read as empty.
///
/// 2. **No node at all.** A helper that allocates its own row, throws the
///    response away into `_`, and paints the row's words through
///    `ui.painter()`. There is no builder call to find here, because nothing
///    was ever created; the only handle on the row is gone by the time the
///    text is drawn.
///
/// Both are recorded by function in [`UNPUBLISHED_PAINTED_ROWS`], and the list
/// is checked for equality: a new one fails, and a fixed one that is still
/// listed fails too.
///
/// What this test cannot see: whether a published node says anything useful.
/// Assert *bounds* when pinning a specific surface, never only the text — the
/// text was always painted, which is exactly why this class went unnoticed.
#[test]
fn a_painted_row_reaches_the_accessibility_tree() {
    let crates_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut sources = Vec::new();
    for crate_src in app_src_dirs()
        .into_iter()
        .chain(PAINTED_UI_CRATES.iter().map(|src| crates_root.join(src)))
    {
        sources.extend(rust_sources(&crate_src));
    }

    let mut scanned = 0_usize;
    let mut read = BTreeSet::new();
    let mut found: BTreeMap<String, String> = BTreeMap::new();
    for path in sources {
        let relative = path
            .strip_prefix(crates_root)
            .expect("source beneath the crates directory")
            .to_string_lossy()
            .replace('\\', "/");
        if relative.ends_with("/tests.rs") || relative.contains("/tests/") {
            continue;
        }
        scanned += 1;
        read.insert(relative.split('/').next().unwrap_or_default().to_owned());
        let source = fs::read_to_string(&path).expect("read Rust source");
        let shipped = without_test_items(&source);
        let lines = shipped.lines().collect::<Vec<_>>();

        for (index, line) in lines.iter().enumerate() {
            // --- a node created with no role and no bounds ---
            if let Some(name) = builder_response(line) {
                let mut published = false;
                let mut raw = false;
                for back in (0..=index).rev() {
                    if index - back > 120 {
                        break;
                    }
                    if lines[back].contains(".widget_info(") {
                        published = true;
                    }
                    if binds(lines[back], &name) {
                        let reach = lines.len().min(back + 6);
                        raw = allocates(&lines[back..reach].join("\n"));
                        break;
                    }
                }
                // Setting the bounds by hand inside the builder is the one
                // other way a node gets geometry, so it counts as published.
                let reach = lines.len().min(index + 30);
                if lines[index..reach].join("\n").contains("set_bounds") {
                    published = true;
                }
                if raw && !published {
                    found
                        .entry(format!("{relative}::{}", enclosing_fn(&lines, index)))
                        .or_insert_with(|| {
                            format!("{relative}:{}: builder with no widget_info", index + 1)
                        });
                }
            }

            // --- a row allocated, discarded, and painted anyway ---
            let squeezed = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if squeezed.contains(", _) = ui.allocate_exact_size") {
                let reach = lines.len().min(index + 60);
                let mut ahead = lines[index + 1..reach].join("\n");
                // Stay inside this row's own statements.
                if let Some(cut) = ahead.find("allocate_") {
                    ahead.truncate(cut);
                }
                if paints_text(&ahead)
                    && !ahead.contains("widget_info")
                    && !ahead.contains("accesskit_node_builder")
                {
                    found
                        .entry(format!("{relative}::{}", enclosing_fn(&lines, index)))
                        .or_insert_with(|| {
                            format!("{relative}:{}: painted row, no node", index + 1)
                        });
                }
            }
        }
    }

    assert!(scanned > 100, "the accessibility scan read {scanned} files");
    assert_reads_every_app_crate("the accessibility scan", read.iter().map(String::as_str));

    let listed: std::collections::BTreeSet<&str> =
        UNPUBLISHED_PAINTED_ROWS.iter().copied().collect();
    assert_eq!(
        listed.len(),
        UNPUBLISHED_PAINTED_ROWS.len(),
        "UNPUBLISHED_PAINTED_ROWS contains a duplicate entry"
    );

    let mut failures = String::new();
    let fresh = found
        .iter()
        .filter(|(key, _)| !listed.contains(key.as_str()))
        .map(|(key, site)| format!("  {key}\n    {site}"))
        .collect::<Vec<_>>();
    if !fresh.is_empty() {
        failures.push_str(&format!(
            "These helpers paint words no screen reader can reach:\n{}\n\
             Give the row a response, call `widget_info` on it for the role and the\n\
             bounds, then state the pair through the AccessKit builder — in that\n\
             order, because `widget_info` would otherwise overwrite the value with\n\
             the label.\n",
            fresh.join("\n")
        ));
    }
    let repaired = UNPUBLISHED_PAINTED_ROWS
        .iter()
        .filter(|key| !found.contains_key(**key))
        .copied()
        .collect::<Vec<_>>();
    if !repaired.is_empty() {
        failures.push_str(&format!(
            "\nUNPUBLISHED_PAINTED_ROWS entries that are clean, renamed or gone:\n  {}\n\
             Delete them, so the list stays a record of what is still broken.\n",
            repaired.join("\n  ")
        ));
    }
    assert!(failures.is_empty(), "{failures}");
}

/// Every peer a feature's context lends is read by a feature.
///
/// `Peers` lends each feature a port onto the others. A port no feature
/// reads is plumbing for nothing: its owner still implements it, every
/// context still builds it, and the next reader takes it for a contract. The
/// accessors are read from `Peers`' own `impl` block, so a new port is held
/// to this without an edit here; tests and fixtures do not count as readers.
#[test]
fn every_peer_a_feature_context_lends_is_read() {
    let framework = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rspice-app-workbench/src/workbench/framework/feature.rs");
    let source = fs::read_to_string(&framework)
        .unwrap_or_else(|error| panic!("read {}: {error}", framework.display()))
        .replace("\r\n", "\n");
    let block = source
        .split_once("impl<'a> Peers<'a> {")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .map(|(block, _)| block)
        .expect("the accessors of `Peers`");
    let accessors: Vec<&str> = block
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("pub fn "))
        .filter_map(|rest| rest.split_once('(').map(|(name, _)| name))
        .filter(|name| !matches!(*name, "new" | "with_cloud_session"))
        .collect();
    assert!(
        accessors.len() >= 5,
        "found too few accessors of `Peers` to hold anything: {accessors:?}"
    );
    let readers: Vec<String> = app_sources()
        .iter()
        .filter(|source| {
            !source.shown.contains("feature_tests")
                && !source.shown.contains("/tests/")
                && !source.shown.ends_with("tests.rs")
                && !source.shown.ends_with("harness.rs")
        })
        .map(|source| {
            let code = fs::read_to_string(&source.file)
                .unwrap_or_else(|error| panic!("read {}: {error}", source.shown));
            without_test_items(&strip_line_comments(&code))
                .split_whitespace()
                .collect()
        })
        .collect();
    let unread: Vec<&str> = accessors
        .into_iter()
        .filter(|name| {
            let lent = [format!("peers.{name}()"), format!("peers().{name}()")];
            !readers
                .iter()
                .any(|code| lent.iter().any(|call| code.contains(call.as_str())))
        })
        .collect();
    assert!(
        unread.is_empty(),
        "no feature reads these peers, so each is plumbing for nothing; delete the port: \
         {unread:?}"
    );
}

/// Every window RSpice opens outside its own goes through one module, the one
/// a test build refuses in, and every application crate whose tests can reach
/// it builds it with that refusal on.
///
/// A window a test opens appears on the desktop of whoever runs the tests, and
/// a dialog holds the test until they close it. So the desktop's file dialogs
/// and message boxes (`rfd`) and the commands that hand a folder, a document
/// or an address to the desktop are named only in the services'
/// `native_window`, whose windows panic in a build with the services'
/// `test-support`; rfd is a dependency of the services alone; and every
/// application crate with tests that depends on the services turns that
/// feature on in its dev-dependencies, which feature unification carries into
/// the whole test binary.
#[test]
fn every_native_window_goes_through_the_module_a_test_build_refuses() {
    const SEAM_CRATE: &str = "rspice-app-services";
    const SEAM: &str = "rspice-app-services/src/io/native_window.rs";
    // The dialog library, and every way of handing a path or an address to
    // the desktop to open.
    const OPENERS: &[&str] = &[
        "rfd::",
        "use rfd",
        "Command::new(\"explorer",
        "Command::new(\"open\")",
        "Command::new(\"xdg-open\")",
        "Command::new(\"cmd\")",
        "open::that",
        "opener::",
        "webbrowser::",
        "ShellExecute",
    ];

    let sources = app_sources();
    assert_reads_every_app_crate(
        "the native window scan",
        sources.iter().map(|source| source.krate.as_str()),
    );
    let mut failures = Vec::new();
    for source in sources.iter().filter(|source| source.shown != SEAM) {
        let text = fs::read_to_string(&source.file)
            .unwrap_or_else(|error| panic!("read {}: {error}", source.shown));
        for (number, line) in strip_line_comments(&text).lines().enumerate() {
            if OPENERS.iter().any(|opener| line.contains(opener)) {
                failures.push(format!(
                    "  {}:{}: {} opens a native window outside {SEAM}",
                    source.shown,
                    number + 1,
                    line.trim()
                ));
            }
        }
    }

    for src in app_src_dirs() {
        let krate = crate_of(&src);
        let root = src.parent().expect("a crate directory");
        let manifest = fs::read_to_string(root.join("Cargo.toml"))
            .unwrap_or_else(|error| panic!("read {krate}/Cargo.toml: {error}"));
        let mut normal = Vec::new();
        let mut dev = Vec::new();
        let mut section = "";
        for line in manifest.lines().map(str::trim) {
            if line.starts_with('[') {
                section = line;
                continue;
            }
            if section.ends_with("dev-dependencies]") {
                dev.push(line);
            } else if section.ends_with("dependencies]")
                && !section.ends_with("build-dependencies]")
            {
                normal.push(line);
            }
        }
        if krate != SEAM_CRATE
            && normal
                .iter()
                .chain(&dev)
                .any(|line| line.starts_with("rfd ") || line.starts_with("rfd="))
        {
            failures.push(format!(
                "  {krate} depends on rfd; a native dialog opens through {SEAM}"
            ));
        }
        if krate == SEAM_CRATE || !normal.iter().any(|line| line.starts_with(SEAM_CRATE)) {
            continue;
        }
        let tested = root.join("tests").is_dir()
            || rust_sources(&src)
                .iter()
                .any(|file| fs::read_to_string(file).is_ok_and(|text| text.contains("#[test]")));
        let guarded = dev
            .iter()
            .any(|line| line.starts_with(SEAM_CRATE) && line.contains("\"test-support\""));
        if tested && !guarded {
            failures.push(format!(
                "  {krate} has tests and depends on {SEAM_CRATE}, but its dev-dependencies do \
                 not turn on its test-support feature, so a test of it could open a native \
                 window"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "a native window can open outside the module a test build refuses in:\n{}\n\
         Open it through rspice_app_services::io::native_window, and give a crate with tests \
         `{SEAM_CRATE} = {{ workspace = true, features = [\"test-support\"] }}` in its \
         dev-dependencies.",
        failures.join("\n")
    );
}

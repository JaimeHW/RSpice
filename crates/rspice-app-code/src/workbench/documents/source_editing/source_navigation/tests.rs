//! What the navigator reads from a Verilog-A file: its outline, as the
//! compile's preprocessor and parser read it, and its includes, resolved
//! where the compile resolves them.
//!
//! The include cases are checked against a real compile of the same
//! closure, so the panel and the compiler cannot drift apart unnoticed.

use super::*;
use crate::state::{CellViewRef, ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner};

/// A cell view's bundle rooted at `root_path`, with `files` beside it.
fn bundle(root_path: &str, root: &str, files: &[(&str, &str)]) -> ProjectSourceBundle {
    let files = files
        .iter()
        .map(|(path, source)| ProjectSourceFile::try_new(*path, *source).unwrap())
        .collect::<Vec<_>>();
    let dependencies = files
        .iter()
        .map(|file| ProjectSourceDependency::try_new(root_path, file.logical_path()).unwrap())
        .collect::<Vec<_>>();
    ProjectSourceBundle::try_new(
        ProjectSourceOwner::cell_view(CellViewRef::new("behavioral", "gain", "veriloga")),
        root_path,
        root,
        files,
        dependencies,
    )
    .unwrap()
}

fn navigation(bundle: &ProjectSourceBundle, path: &str) -> SourceNavigation {
    let reading = Arc::new(VerilogAReading::read_now(bundle).expect("the source reads"));
    document_navigation(Some(&reading), bundle, &mut None, path)
}

fn row<'a>(outline: &'a [SourceOutlineRow], name: &str) -> &'a SourceOutlineRow {
    outline
        .iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("no outline row {name}: {outline:#?}"))
}

const GAIN: &str = "`include \"disciplines.vams\"\n\
module gain(p, n);\n\
  inout p, n;\n\
  electrical p, n;\n\
  electrical mid;\n\
  parameter real g = 1m from (0:inf);\n\
  parameter integer stages = 2;\n\
  real acc;\n\
  branch (p, mid) drop;\n\
  analog function real twice;\n\
    input x;\n\
    real x;\n\
    twice = 2 * x;\n\
  endfunction\n\
  analog I(p, n) <+ g * V(p, n);\n\
endmodule\n";

/// A port is declared twice — `inout p` gives its direction, `electrical p`
/// its discipline — and was listed once per declaration. It is one row that
/// states both, and every other kind states what its declaration says.
#[test]
fn a_port_is_one_row_stating_its_direction_and_discipline() {
    let bundle = bundle("models/gain.va", GAIN, &[]);
    let outline = navigation(&bundle, "models/gain.va").outline;

    let ports = outline
        .iter()
        .filter(|row| row.group == SourceOutlineGroup::Ports)
        .map(|row| (row.name.as_str(), row.detail.as_str(), row.line))
        .collect::<Vec<_>>();
    assert_eq!(
        ports,
        [("p", "inout electrical", 3), ("n", "inout electrical", 3)]
    );
    assert_eq!(row(&outline, "g").detail, "real = 1m from (0:inf)");
    assert_eq!(row(&outline, "g").line, 6);
    assert_eq!(row(&outline, "stages").detail, "integer = 2");
    assert_eq!(row(&outline, "acc").detail, "real");
    assert_eq!(row(&outline, "mid").detail, "electrical");
    assert_eq!(row(&outline, "drop").detail, "(p, mid)");
    assert_eq!(row(&outline, "twice").detail, "real (x)");
    assert_eq!(row(&outline, "gain").group, SourceOutlineGroup::Module);

    let groups = outline.iter().map(|row| row.group).collect::<Vec<_>>();
    let mut ordered = groups.clone();
    ordered.sort();
    assert_eq!(groups, ordered, "rows come grouped, in the groups' order");
}

/// A file of two modules is outlined a module at a time: each module's ports
/// and parameters follow its own row, though both declare the same names.
#[test]
fn each_modules_ports_and_parameters_are_listed_under_it() {
    let source = "module amp(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real gain = 10;\nendmodule\nmodule buf(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real rout = 50;\nendmodule\n";
    let bundle = bundle("two.va", source, &[]);
    let outline = navigation(&bundle, "two.va").outline;

    let rows = outline
        .iter()
        .map(|row| (row.name.as_str(), row.line, row.within_module))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("amp", 1, false),
            ("p", 2, true),
            ("n", 2, true),
            ("gain", 4, true),
            ("buf", 6, false),
            ("p", 7, true),
            ("n", 7, true),
            ("rout", 9, true),
        ]
    );
}

/// A variable port states the type and range written on it, and no range
/// the type only implies.
#[test]
fn a_variable_port_states_its_type() {
    let source = "module stamp(t, q, r);\n  output time t;\n  output integer q;\n  output reg [3:0] r;\nendmodule\n";
    let bundle = bundle("models/stamp.va", source, &[]);
    let outline = navigation(&bundle, "models/stamp.va").outline;

    assert_eq!(row(&outline, "t").detail, "output time");
    assert_eq!(row(&outline, "q").detail, "output integer");
    assert_eq!(row(&outline, "r").detail, "output reg [3:0]");
}

/// The outline is read without elaborating: a generate block's
/// declarations are rows once, by the names written, and a constant
/// function that never returns (here the loop's bound) is never run, so it
/// cannot hold a reading up.
#[test]
fn a_generate_block_is_outlined_as_written_and_no_constant_function_runs() {
    let source = "module tap(p);\n  inout p;\n  electrical p;\n  function integer spin(input integer n);\n    begin spin = n; while (spin > 0) spin = spin + 0; end\n  endfunction\n  localparam integer N = spin(1);\n  genvar i;\n  generate for (i = 0; i < N; i = i + 1) begin : g\n    electrical node;\n  end endgenerate\nendmodule\n";
    let bundle = bundle("models/tap.va", source, &[]);
    let outline = navigation(&bundle, "models/tap.va").outline;

    let node = row(&outline, "node");
    assert_eq!((node.line, node.detail.as_str()), (10, "electrical"));
    assert_eq!(row(&outline, "N").detail, "localparam integer = spin(1)");
    assert_eq!(
        outline.iter().filter(|row| row.name == "node").count(),
        1,
        "{outline:#?}"
    );
}

/// The outline quotes a macro as written, not what it expands to; a
/// directive inside the module, or a definition continued over lines, moves
/// no row off its line; and of two branches of a conditional, the one the
/// compile takes is outlined.
#[test]
fn macros_and_directives_keep_the_parsed_outline() {
    let source = "`define G_DEFAULT \\\n  1m\nmodule gain(p, n);\n  inout p, n;\n`ifdef WIDE\n  electrical p, n;\n`else\n  electrical p, n;\n`endif\n  parameter real g = `G_DEFAULT * `M_PI from (0:inf);\n  analog I(p, n) <+ `MAX(g, 0) * V(p, n);\nendmodule\n";
    let bundle = bundle("gain.va", source, &[]);
    let outline = navigation(&bundle, "gain.va").outline;

    assert_eq!(row(&outline, "p").detail, "inout electrical");
    assert_eq!(
        row(&outline, "g").detail,
        "real = `G_DEFAULT * `M_PI from (0:inf)"
    );
    assert_eq!(row(&outline, "g").line, 10);
    assert_eq!(row(&outline, "gain").line, 3);
}

/// The line being written leaves the outline as it was. A call left open on
/// one line reads on into the next, and the parser stops there.
#[test]
fn a_line_being_written_leaves_the_outline_whole() {
    let whole = "module gain(p, n);\n  inout p, n;\n  electrical p, n;\n  real v;\n  \
                 analog begin\n    v = V(p, n);\n    I(p, n) <+ v;\n  end\nendmodule\n";
    let editing = whole.replace(
        "    v = V(p, n);",
        "    $strobe(\"%g\", ddt(\n    v = V(p, n);",
    );
    let rows = |source: &str| {
        navigation(&bundle("gain.va", source, &[]), "gain.va")
            .outline
            .iter()
            .map(|row| (row.group, row.name.clone(), row.detail.clone()))
            .collect::<Vec<_>>()
    };

    assert_eq!(rows(&editing), rows(whole));
    assert!(rows(whole).iter().any(|(_, name, _)| name == "n"));
}

/// A file broken in two places keeps the outline of everything else it
/// declares, details and all.
#[test]
fn a_file_broken_in_two_places_keeps_the_rest_of_its_outline() {
    let source = "module gain(p, n);\n  inout p, n;\n  electrical m, k,;\n  \
                  parameter real g = 1;\n  analog I(p, n) <+ g * V(p, n)\nendmodule\n";
    let bundle = bundle("gain.va", source, &[]);
    let outline = navigation(&bundle, "gain.va").outline;

    assert_eq!(
        outline
            .iter()
            .map(|row| (row.group, row.name.as_str(), row.detail.as_str(), row.line))
            .collect::<Vec<_>>(),
        [
            (SourceOutlineGroup::Module, "gain", "", 1),
            (SourceOutlineGroup::Ports, "p", "inout", 2),
            (SourceOutlineGroup::Ports, "n", "inout", 2),
            (SourceOutlineGroup::Parameters, "g", "real = 1", 4),
        ]
    );
}

/// A fragment an include reads into a module is outlined as part of it:
/// the module's file lists every row, each pointing into the file that
/// writes it, and the fragment lists its own.
#[test]
fn a_module_split_over_included_fragments_is_outlined_whole() {
    let root =
        "`include \"disciplines.vams\"\nmodule split(p);\n`include \"split_body.inc\"\nendmodule\n";
    let body = "inout p;\nelectrical p;\nparameter real g = 1;\nanalog V(p) <+ g;\n";
    let bundle = bundle("split.va", root, &[("split_body.inc", body)]);
    let outline = navigation(&bundle, "split.va").outline;
    let g = row(&outline, "g");
    assert_eq!((g.path.as_str(), g.line), ("split_body.inc", 3));
    assert_eq!(row(&outline, "split").path, "split.va");
    let fragment = navigation(&bundle, "split_body.inc").outline;
    assert!(fragment.iter().any(|row| row.name == "g"));
    assert!(!fragment.iter().any(|row| row.name == "split"));
}

const INCLUDING: &str = "`include \"disciplines.vams\"\n\
`include \"constants.vams\"\n\
`include \"lib/helpers.vams\"\n\
module gain(p, n);\n\
  inout p, n;\n\
  electrical p, n;\n\
  parameter real g = `GAIN * `UNIT from (0:inf);\n\
  analog I(p, n) <+ g * V(p, n);\n\
endmodule\n";

fn including_bundle() -> ProjectSourceBundle {
    bundle(
        "models/gain.va",
        INCLUDING,
        &[
            // A project file named like a standard header is the one an
            // include of that name gets.
            ("models/constants.vams", "`define GAIN 2\n"),
            (
                "models/lib/helpers.vams",
                "`include \"units.vams\"\n`include \"disciplines.vams\"\n",
            ),
            ("models/lib/units.vams", "`define UNIT 1\n"),
        ],
    )
}

/// Every include of the closure, each where the compiler resolves it: the
/// cell's own files first, nested includes too, and the built-in headers
/// only for a name the bundle does not hold.
#[test]
fn includes_resolve_project_first_then_built_in() {
    let includes = navigation(&including_bundle(), "models/gain.va").includes;

    assert_eq!(
        includes
            .iter()
            .map(|include| (include.requested.as_str(), include.target.clone()))
            .collect::<Vec<_>>(),
        [
            (
                "disciplines.vams",
                SourceIncludeTarget::BuiltIn("@rspice/stdlib/disciplines.vams")
            ),
            (
                "constants.vams",
                SourceIncludeTarget::Project("models/constants.vams".to_owned())
            ),
            (
                "lib/helpers.vams",
                SourceIncludeTarget::Project("models/lib/helpers.vams".to_owned())
            ),
            (
                "units.vams",
                SourceIncludeTarget::Project("models/lib/units.vams".to_owned())
            ),
        ],
        "helpers.vams's own include of disciplines.vams is the same header, listed once"
    );
}

/// The panel's resolution is the compiler's: the documents the compile
/// reads, which its preprocessor names without compiling, in the same order.
#[test]
fn includes_agree_with_the_compile() {
    let bundle = including_bundle();
    let closure = super::super::veriloga::project_bundle_closure_for_provenance(&bundle, "gain")
        .expect("the closure is read");
    let mut compiled = Vec::new();
    for edge in &closure.include_graph {
        if !compiled.contains(&edge.included_path) {
            compiled.push(edge.included_path.clone());
        }
    }

    let listed = navigation(&bundle, "models/gain.va")
        .includes
        .into_iter()
        .map(|include| match include.target {
            SourceIncludeTarget::Project(path) => path,
            SourceIncludeTarget::BuiltIn(identity) => identity.to_owned(),
            SourceIncludeTarget::Missing { .. } => panic!("{include:?} resolved in the compile"),
        })
        .collect::<Vec<_>>();

    assert_eq!(listed, compiled);
}

/// A name nothing holds is listed at its directive's line, and listing it
/// does not stop the walk: the includes after it are still listed. A
/// directive in a comment is not one.
#[test]
fn a_missing_include_is_listed_at_its_line_and_the_walk_goes_on() {
    let source = "// `include \"commented.vams\"\n/* `include \"blocked.vams\" */\n`include \"missing.vams\"\n`include \"disciplines.vams\"\n`include \"absent/other.vams\"\nmodule gain;\nendmodule\n";
    let bundle = bundle("gain.va", source, &[]);
    let includes = navigation(&bundle, "gain.va").includes;

    assert_eq!(
        includes
            .iter()
            .map(|include| (include.requested.as_str(), include.target.clone()))
            .collect::<Vec<_>>(),
        [
            (
                "missing.vams",
                SourceIncludeTarget::Missing {
                    including: "gain.va".to_owned(),
                    line: 3,
                }
            ),
            (
                "disciplines.vams",
                SourceIncludeTarget::BuiltIn("@rspice/stdlib/disciplines.vams")
            ),
            (
                "absent/other.vams",
                SourceIncludeTarget::Missing {
                    including: "gain.va".to_owned(),
                    line: 5,
                }
            ),
        ]
    );
}

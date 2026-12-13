use super::*;
use crate::{CompilerOptions, NoPipelineControl, VirtualSourceFile};

fn read(files: &[(&str, &str)]) -> SourceReading {
    read_with(files, CompilerOptions::default())
}

fn read_with(files: &[(&str, &str)], options: CompilerOptions) -> SourceReading {
    let bundle = VirtualSourceBundle::new(
        files[0].0,
        files
            .iter()
            .map(|(path, source)| VirtualSourceFile::new(*path, *source)),
    )
    .expect("a valid bundle");
    VerilogACompiler::new(options)
        .read_virtual_source(&bundle, VirtualCompileLimits::default(), &NoPipelineControl)
        .expect("nothing cancels it")
}

/// The place of the `nth` time `written` is written in `source`.
fn place_of(source: &str, written: &str, nth: usize) -> Range<usize> {
    let start = source
        .match_indices(written)
        .nth(nth)
        .map(|(start, _)| start)
        .expect("the text is in the source");
    start..start + written.len()
}

/// The declaration of `name` a file of the bundle writes, not a built-in
/// header.
fn declared(reading: &SourceReading, name: &str) -> usize {
    reading
        .declarations
        .iter()
        .position(|declaration| {
            declaration.name == name && !reading.files[declaration.place.file as usize].built_in
        })
        .unwrap_or_else(|| panic!("'{name}' is declared"))
}

fn declaration_of<'a>(reading: &'a SourceReading, name: &str) -> &'a Declaration {
    &reading.declarations[declared(reading, name)]
}

fn references_of(reading: &SourceReading, name: &str) -> Vec<(u32, Range<usize>, bool)> {
    let index = declared(reading, name);
    reading
        .references(index)
        .map(|name| (name.place.file, name.place.range(), name.written()))
        .collect()
}

#[test]
fn a_name_a_macro_use_declares_is_placed_at_the_argument_that_writes_it() {
    let source = "`include \"disciplines.vams\"\n\
                  `define DECLARE(name, value) parameter real name = value;\n\
                  module m(p);\n\
                  \x20 inout p; electrical p;\n\
                  \x20 `DECLARE(gain, 2)\n\
                  \x20 analog V(p) <+ gain * 1;\n\
                  endmodule\n";
    let reading = read(&[("m.va", source)]);
    assert!(reading.stops.is_empty(), "{:?}", reading.stops);
    let gain = declaration_of(&reading, "gain");
    assert_eq!(gain.kind, SymbolKind::Parameter);
    assert_eq!(gain.place.range(), place_of(source, "gain", 0));
    assert_eq!(gain.line, 5);
    assert_eq!(gain.through, None);
    assert_eq!(
        references_of(&reading, "gain"),
        [
            (0, place_of(source, "gain", 0), true),
            (0, place_of(source, "gain", 1), true)
        ]
    );
    let row = reading
        .outline_of(0)
        .into_iter()
        .find(|row| row.name == "gain")
        .expect("an outline row");
    assert_eq!((row.group, row.line), (OutlineGroup::Parameters, 5));
}

#[test]
fn a_declaration_a_macro_use_writes_reads_as_its_expansion() {
    let source = "`include \"disciplines.vams\"\n\
                  `define DECLARE(name, value) parameter real name = value from (0:inf);\n\
                  `define HALF 0.5\n\
                  module m(p);\n\
                  \x20 inout p; electrical p;\n\
                  \x20 `DECLARE(gain,   2.0e-9)\n\
                  \x20 parameter real bias = `HALF from [0:1];\n\
                  \x20 analog V(p) <+ gain * bias;\n\
                  endmodule\n";
    let reading = read(&[("m.va", source)]);
    assert!(reading.stops.is_empty(), "{:?}", reading.stops);
    // Part of what a use expands to is shown as it expands, not as the use.
    assert_eq!(
        declaration_of(&reading, "gain").detail,
        "parameter real = 2.0e-9 from (0:inf)"
    );
    // A whole use is shown as written.
    assert_eq!(
        declaration_of(&reading, "bias").detail,
        "parameter real = `HALF from [0:1]"
    );
    let detail = |name: &str| {
        reading
            .outline_of(0)
            .into_iter()
            .find(|row| row.name == name)
            .map(|row| row.detail.clone())
    };
    assert_eq!(
        detail("gain").as_deref(),
        Some("real = 2.0e-9 from (0:inf)")
    );
    assert_eq!(detail("bias").as_deref(), Some("real = `HALF from [0:1]"));
}

#[test]
fn a_name_a_macro_body_writes_refers_through_the_use_to_the_body() {
    let source = "`define VTH_EFF (vth0 + 1)\n\
                  module m(p);\n\
                  \x20 inout p; electrical p;\n\
                  \x20 parameter real vth0 = 0.4;\n\
                  \x20 analog V(p) <+ `VTH_EFF;\n\
                  endmodule\n";
    let reading = read(&[("m.va", source)]);
    let uses = references_of(&reading, "vth0");
    let use_place = place_of(source, "`VTH_EFF", 0);
    assert_eq!(
        uses,
        [
            (0, place_of(source, "vth0", 1), true),
            (0, use_place.clone(), false)
        ]
    );
    let through = reading
        .names
        .iter()
        .find(|name| !name.written())
        .expect("the name the body writes");
    assert_eq!(
        through.body,
        [Place {
            file: 0,
            start: place_of(source, "vth0", 0).start as u32,
            end: place_of(source, "vth0", 0).end as u32,
        }]
    );
    let (_, macro_use) = reading
        .macro_use_at(0, use_place.start + 2)
        .expect("the use is found");
    let definition = &reading.macros[macro_use.definition.expect("defined") as usize];
    assert_eq!(definition.name, "VTH_EFF");
    assert_eq!(definition.place.range(), place_of(source, "VTH_EFF", 0));
    assert_eq!(definition.line, 1);
}

#[test]
fn only_the_branch_a_conditional_takes_is_read_and_the_other_is_inactive() {
    let source = "`include \"disciplines.vams\"\n\
                  `ifdef FOUR\n\
                  module m(a, b, c, d);\n\
                  `else\n\
                  module m(a, b);\n\
                  `endif\n\
                  \x20 inout a, b; electrical a, b;\n\
                  \x20 analog V(a, b) <+ 0;\n\
                  endmodule\n";
    let reading = read(&[("m.va", source)]);
    assert!(reading.stops.is_empty(), "{:?}", reading.stops);
    assert_eq!(reading.files[0].inactive, [[2, 3]]);
    assert_eq!(declaration_of(&reading, "m").line, 5);
    let ports = reading
        .outline_of(0)
        .into_iter()
        .filter(|row| row.group == OutlineGroup::Ports)
        .map(|row| row.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ports, ["a", "b"]);

    let mut options = CompilerOptions::default();
    options.defines.push(("FOUR".to_owned(), None));
    let four = read_with(&[("m.va", source)], options);
    assert_eq!(four.files[0].inactive, [[4, 5]]);
    let uses = four
        .macro_uses
        .iter()
        .filter(|used| used.place.file == 0)
        .map(|used| (used.name.as_str(), used.defined, used.by_directive))
        .collect::<Vec<_>>();
    assert_eq!(uses, [("FOUR", true, true)]);
}

#[test]
fn a_fragment_an_include_reads_is_read_where_it_is_included() {
    let root = "`include \"disciplines.vams\"\nmodule m(p);\n`include \"body.inc\"\nendmodule\n";
    let body = "inout p;\nelectrical p;\n// the gain\nreal gain;\nanalog begin\n  gain = 2;\n  V(p) <+ gain;\nend\n";
    let reading = read(&[("m.va", root), ("body.inc", body)]);
    assert!(reading.stops.is_empty(), "{:?}", reading.stops);
    let body_file = reading
        .file_index("body.inc")
        .expect("the fragment is read");
    let gain = declaration_of(&reading, "gain");
    assert_eq!((gain.place.file, gain.line), (body_file, 4));
    assert_eq!(gain.place.range(), place_of(body, "gain", 1));
    assert_eq!(references_of(&reading, "gain").len(), 3);
    // The root's outline is the module's, rows from the fragment included.
    let rows = reading
        .outline_of(0)
        .into_iter()
        .map(|row| (row.name.as_str(), row.place.file, row.line))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [("m", 0, 2), ("p", body_file, 1), ("gain", body_file, 4)]
    );
    // The fragment's outline is what it writes.
    let rows = reading
        .outline_of(body_file)
        .into_iter()
        .map(|row| row.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(rows, ["p", "gain"]);
    let include = &reading.files[0].includes[1];
    assert_eq!(
        (include.line, include.requested.as_str(), include.file),
        (3, "body.inc", Some(body_file))
    );
    let header = reading.files[0].includes[0]
        .file
        .expect("the built-in header");
    assert!(reading.files[header as usize].built_in);
}

#[test]
fn what_a_compile_refuses_is_read_past() {
    let source = "`include \"disciplines.vams\"\n`include \"nowhere.vams\"\n`celldefine\nmodule m(p);\n  inout p; electrical p;\n  real x;\n  `UNDEFINED(x, 2)\n  analog V(p) <+ x;\nendmodule\n`endcelldefine\n";
    let reading = read(&[("m.va", source)]);
    assert!(reading.stops.is_empty(), "{:?}", reading.stops);
    assert_eq!(reading.files[0].includes[1].file, None);
    let undefined = reading
        .macro_uses
        .iter()
        .find(|used| used.name == "UNDEFINED")
        .expect("the use is recorded");
    assert!(!undefined.defined);
    assert_eq!(references_of(&reading, "x").len(), 2);
}

#[test]
fn a_line_that_does_not_read_is_read_past_and_named_as_the_stop() {
    let source = "module m(p);\n  inout p;\n  electrical p;\n  real gain;\n  analog begin\n    gai\n    V(p) <+ gain;\n  end\nendmodule\n";
    let reading = read(&[("m.va", source)]);
    let stop = reading.stop_in_unit_of(0).expect("the reading stopped");
    assert_eq!(stop.line, 7);
    assert!(!stop.ended, "{stop:?}");
    assert_eq!(references_of(&reading, "gain").len(), 2);
    let at = reading.expanded_at(0, 5).expect("the line is read");
    let visible = reading
        .visible_at(at)
        .into_iter()
        .map(|declaration| declaration.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(visible, ["p", "gain", "m"]);
}

#[test]
fn comments_move_nothing() {
    let source = "/* a\n   header */ module /* the */ m(p); // m\n  inout p; electrical p;\n  real /* x */ x;\n  analog V(p) <+ x;\nendmodule\n";
    let reading = read(&[("m.va", source)]);
    assert_eq!(
        declaration_of(&reading, "x").place.range(),
        place_of(source, "x;", 0).start..place_of(source, "x;", 0).start + 1
    );
    assert_eq!(
        declaration_of(&reading, "m").place.range(),
        place_of(source, "m(p)", 0).start..place_of(source, "m(p)", 0).start + 1
    );
}

#[test]
fn a_keyword_the_parser_reads_as_a_name_is_a_name() {
    let source = "`include \"disciplines.vams\"\nmodule m(p);\n  inout p; electrical p;\n  real current, timer;\n  analog begin\n    current = 1;\n    timer = current;\n    I(p) <+ timer;\n  end\nendmodule\n";
    let reading = read(&[("m.va", source)]);
    assert!(reading.stops.is_empty(), "{:?}", reading.stops);
    assert_eq!(references_of(&reading, "current").len(), 3);
    assert_eq!(references_of(&reading, "timer").len(), 3);
    // `real` and `analog` are no names.
    assert!(reading.names.iter().all(|name| name.name != "real"));
}

/// The files of a shipped model's code folder, its root first.
fn shipped(folder: &str, root: &str) -> Vec<(String, String)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../models/veriloga/cmc")
        .join(folder);
    let mut files = vec![(
        root.to_owned(),
        std::fs::read_to_string(folder.join(root)).expect("the shipped root reads"),
    )];
    for entry in std::fs::read_dir(&folder).expect("the shipped folder reads") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let source = name != root
            && (name.ends_with(".inc") || name.ends_with(".include") || name.ends_with(".va"));
        if source {
            files.push((
                name,
                std::fs::read_to_string(&path).expect("a shipped file reads"),
            ));
        }
    }
    files
}

fn read_shipped(folder: &str, root: &str) -> SourceReading {
    let files = shipped(folder, root);
    let borrowed = files
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_str()))
        .collect::<Vec<_>>();
    read(&borrowed)
}

fn parameter_rows(reading: &SourceReading, file: &str) -> usize {
    let file = reading.file_index(file).expect("the file is read");
    reading
        .outline_of(file)
        .into_iter()
        .filter(|row| row.group == OutlineGroup::Parameters)
        .count()
}

#[test]
fn shipped_bsim_bulk_reads_whole_with_its_statement_macros() {
    let reading = read_shipped("BSIM-BULK107.2.1_02112025/code", "bsimbulk.va");
    let root = reading.file_index("bsimbulk.va").expect("the root");
    assert!(
        reading.stops.iter().all(|stop| !stop.unit.contains(&root)),
        "{:?}",
        reading.stops
    );
    assert!(parameter_rows(&reading, "bsimbulk.va") > 500);
    // `IPRoz( L ,...)` declares L, at its argument.
    let l = reading
        .declarations
        .iter()
        .find(|declaration| declaration.name == "L" && declaration.kind == SymbolKind::Parameter)
        .expect("L is declared");
    assert_eq!((l.place.file, l.through), (root, None));
    assert!(
        reading
            .references(
                reading
                    .declarations
                    .iter()
                    .position(|d| std::ptr::eq(d, l))
                    .unwrap()
            )
            .count()
            > 2
    );
    assert!(!reading.files[root as usize].inactive.is_empty());
}

#[test]
fn shipped_bsim_soi_reads_one_of_its_alternative_headers() {
    let reading = read_shipped("BSIM-SOI_4.7.0_05192025/code", "bsimsoi.va");
    let root = reading.file_index("bsimsoi.va").expect("the root");
    assert!(
        reading.stops.iter().all(|stop| !stop.unit.contains(&root)),
        "{:?}",
        reading.stops
    );
    assert_eq!(
        reading
            .modules
            .iter()
            .filter(|module| module.name == "bsimsoi")
            .count(),
        1
    );
    assert!(parameter_rows(&reading, "bsimsoi.va") > 500);
}

#[test]
fn shipped_hisim_hv_reads_through_its_fragments() {
    let reading = read_shipped(
        "HiSIM_HV_2.5.1_Release_20230209/HiSIM_HV_2.5.1_VA-Code/hisimhv_va",
        "hisimhv.va",
    );
    let root = reading.file_index("hisimhv.va").expect("the root");
    assert!(
        reading.stops.iter().all(|stop| !stop.unit.contains(&root)),
        "{:?}",
        reading.stops
    );
    assert!(parameter_rows(&reading, "hisimhv.va") > 300);
    let module = reading
        .file_index("HSMHV_module.inc")
        .expect("the fragment");
    assert!(parameter_rows(&reading, "HSMHV_module.inc") > 300);
    assert!(
        reading
            .declarations
            .iter()
            .filter(|declaration| declaration.place.file == module)
            .count()
            > 300
    );
}

#[test]
fn a_reading_crosses_a_worker_boundary_whole() {
    let source = "`define G 2\nmodule m(p);\n  inout p;\n  real x = `G;\nendmodule\n";
    let reading = read(&[("m.va", source)]);
    let json = serde_json::to_string(&reading).expect("it encodes");
    let back: SourceReading = serde_json::from_str(&json).expect("it decodes");
    assert_eq!(back, reading);
}

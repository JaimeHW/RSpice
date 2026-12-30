//! A page goes in and comes out unchanged, and a broken one is refused.

use std::collections::HashSet;

use rspice_publication::{
    Packed, Packer, PageError,
    format::*,
    numbers,
    pack::{read, unpack},
};

/// What `work` comes to, as nothing here waits.
fn now<T>(work: impl Future<Output = T>) -> T {
    let mut waits = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(work).poll(&mut waits) {
        std::task::Poll::Ready(done) => done,
        std::task::Poll::Pending => panic!("the work waits for something"),
    }
}

fn colour() -> Colour {
    Colour([118, 173, 255])
}

/// One sheet, one graph of `samples` points with a gap and an infinite value,
/// a table and a netlist.
fn page(samples: usize) -> (Packed, Vec<f64>, Vec<f64>) {
    let mut packer = Packer::new();
    let drawing = packer
        .add_json(&Drawing {
            bounds: [0, 0, 4_000, 2_000],
            items: vec![
                Item::Part {
                    name: "R1".into(),
                    value: "8.2 kΩ".into(),
                    area: [0, 0, 1_000, 400],
                    opens: None,
                    shapes: vec![Shape::Path {
                        ink: Ink::Symbol,
                        steps: vec![Step::Move([0, 0]), Step::Line([1_000, 0]), Step::Close],
                        width: 60,
                        filled: false,
                        dash: vec![],
                    }],
                },
                Item::Other {
                    shapes: vec![Shape::Text {
                        ink: Ink::Directive,
                        at: [0, 1_900],
                        text: ".op".into(),
                        size: 400,
                        align: Align::Start,
                        turn: 0,
                        mono: true,
                        bold: false,
                        bar: false,
                    }],
                },
            ],
        })
        .unwrap();
    let x: Vec<f64> = (0..samples).map(|i| i as f64 * 1e-9).collect();
    let mut y: Vec<f64> = x.iter().map(|t| (t * 1e6).sin()).collect();
    y[1] = f64::NAN;
    y[2] = f64::INFINITY;
    let data = now(numbers::write(&mut packer, &x, &[&y, &x])).unwrap();
    let netlist = packer
        .add(FileKind::Text, "R1 a 0 8.2k\n".repeat(100).as_bytes())
        .unwrap();
    let plain = |name: &str, content| Figure {
        name: name.into(),
        picture: vec![],
        lists: vec![],
        on_circuit: OnCircuit::default(),
        content,
    };
    let page = Page {
        format: FORMAT,
        title: "Divider".into(),
        author: "Ada Moreau".into(),
        summary: String::new(),
        licence: Licence::CcBy4,
        app_version: "0.1.0".into(),
        based_on: None,
        sheets: vec![Sheet {
            name: "Divider".into(),
            depth: 0,
            copies: vec![Copy {
                name: "Divider".into(),
                path: String::new(),
                nets: [("0".to_string(), "0".to_string())].into(),
            }],
            drawing,
        }],
        results: vec![ResultSet {
            name: "Step".into(),
            about: "Transient".into(),
            note: vec!["It settles.".into()],
            note_figure: 0,
            stale: false,
            figures: vec![
                plain(
                    "Voltage",
                    Content::Strips(Strips {
                        x: Axis {
                            unit: "s".into(),
                            ..Axis::default()
                        },
                        strips: vec![Strip {
                            y: Axis {
                                unit: "V".into(),
                                ..Axis::default()
                            },
                            height: 1.0,
                            from_zero: false,
                            traces: vec![Trace {
                                name: "V(a)".into(),
                                net: "a".into(),
                                colour: colour(),
                                dash: vec![],
                                style: TraceStyle::Line,
                                runs: vec![Run {
                                    name: String::new(),
                                    data: 0,
                                    y: 0,
                                }],
                            }],
                            lanes: vec![],
                            bars: None,
                            levels: vec![],
                            marks: vec![],
                        }],
                        data: vec![data],
                        cursors: None,
                        network: None,
                    }),
                ),
                plain(
                    "Operating point",
                    Content::Table(Table {
                        columns: vec![
                            TableColumn {
                                name: "Part".into(),
                                ..TableColumn::default()
                            },
                            TableColumn {
                                name: "Voltage".into(),
                                unit: "V".into(),
                                numbers: true,
                                ..TableColumn::default()
                            },
                        ],
                        rows: Rows::Here(vec![
                            Row {
                                part: "R1".into(),
                                cells: vec![Cell::Text("R1".into()), Cell::Number(9.551)],
                            },
                            Row {
                                part: String::new(),
                                cells: vec![Cell::Sorted("8.2 kΩ".into(), 8200.0), Cell::None(())],
                            },
                        ]),
                        sort: None,
                    }),
                ),
                plain("Transfer function", Content::Circuit {}),
            ],
            values: vec![],
        }],
        notes: vec![],
        texts: vec![TextFile {
            name: "Netlist".into(),
            language: Language::Spice,
            about: String::new(),
            file: Some(netlist),
        }],
        project: None,
        opens: Opens {
            sheet: Some(0),
            figure: Some(FigureRef {
                result: 0,
                figure: 0,
            }),
        },
        card: None,
        store: vec![],
        parts: vec![],
    };
    (packer.finish(page).unwrap(), x, y)
}

fn data(page: &Page) -> &Data {
    match &page.results[0].figures[0].content {
        Content::Strips(strips) => &strips.data[0],
        other => panic!("{other:?}"),
    }
}

fn numbers_at(packed: &Packed, blocks: &[Block], length: usize) -> Vec<[u8; 8]> {
    let mut out = Vec::new();
    for block in blocks {
        let bytes = packed.file(block.file).unwrap();
        let count = (length - out.len()).min(BLOCK as usize);
        let start = block.at as usize;
        out.extend(
            bytes[start..start + count * 8]
                .chunks(8)
                .map(|b| <[u8; 8]>::try_from(b).unwrap()),
        );
    }
    assert_eq!(out.len(), length);
    out
}

#[test]
fn a_page_comes_back_as_it_was_written() {
    let (packed, ..) = page(500);
    assert_eq!(read(&packed.description).unwrap(), packed.page);
    let text = packed.page.texts[0].file.unwrap();
    let (stored, _) = packed.stored(text).unwrap();
    assert!(stored.gzip && stored.length < stored.size);
    assert!(packed.file(text).unwrap().starts_with(b"R1 a 0 8.2k\n"));
}

#[test]
fn every_sample_is_kept_and_no_peak_is_lost() {
    let count = 300_001;
    let (packed, x, y) = page(count);
    let data = data(&packed.page);
    let exact = |blocks| {
        numbers_at(&packed, blocks, count)
            .into_iter()
            .map(f64::from_le_bytes)
            .collect::<Vec<_>>()
    };
    assert_eq!(exact(&data.x), x);
    assert!(
        exact(&data.columns[0])
            .iter()
            .zip(&y)
            .all(|(a, b)| a.to_bits() == b.to_bits())
    );
    assert_eq!(
        data.levels.iter().map(|l| l.every).collect::<Vec<_>>(),
        [16, 256]
    );
    for level in &data.levels {
        let groups = count.div_ceil(level.every as usize);
        let pairs = numbers_at(&packed, &level.columns[0], groups);
        let first = numbers_at(&packed, &level.x, groups);
        for (i, chunk) in y.chunks(level.every as usize).enumerate() {
            let low = f32::from_le_bytes(pairs[i][..4].try_into().unwrap());
            let high = f32::from_le_bytes(pairs[i][4..].try_into().unwrap());
            for value in chunk.iter().filter(|v| v.is_finite()) {
                assert!(f64::from(low) <= *value && *value <= f64::from(high));
            }
            assert_eq!(f64::from_le_bytes(first[i]), x[i * level.every as usize]);
        }
    }
}

#[test]
fn a_curve_that_turns_back_has_no_coarser_copies() {
    let mut packer = Packer::new();
    let x: Vec<f64> = (0..70_000).map(|i| (i as f64 * 1e-3).sin()).collect();
    let data = now(numbers::write(&mut packer, &x, &[&x])).unwrap();
    assert_eq!(data.order, Order::Free);
    assert!(data.levels.is_empty());
    assert_eq!(data.x.len(), 2);
}

/// A page asks for two hundred runs at once, and each run is still its own.
#[test]
fn short_curves_share_a_file() {
    let mut packer = Packer::new();
    let runs: Vec<Vec<f64>> = (0..200).map(|run| vec![f64::from(run); 3]).collect();
    let mut curves = numbers::Curves::new(&mut packer);
    let data: Vec<_> = (runs.iter())
        .map(|run| now(curves.add(3, 1, async |_, range| Ok(run[range].into()))).unwrap())
        .collect();
    curves.finish().unwrap();
    let files: HashSet<_> = data.iter().map(|data| data.columns[0][0].file).collect();
    assert_eq!(files.len(), 1);
    let places: HashSet<_> = data.iter().map(|data| data.columns[0][0].at).collect();
    assert_eq!(places.len(), 200);
}

#[test]
fn the_same_file_is_stored_once() {
    let mut packer = Packer::new();
    let first = packer.add(FileKind::Text, b"* one\n").unwrap();
    assert_eq!(packer.add(FileKind::Text, b"* one\n").unwrap(), first);
    assert_ne!(packer.add(FileKind::Text, b"* two\n").unwrap(), first);
}

#[test]
fn a_broken_description_is_refused() {
    let (packed, ..) = page(500);
    type Break = fn(&mut Page);
    let cases: [(&str, Break); 9] = [
        ("another version", |p| p.format = 2),
        ("no title", |p| p.title = " ".into()),
        ("a title of 300 letters", |p| p.title = "x".repeat(300)),
        ("a control character", |p| p.summary = "a\u{7}".into()),
        ("a drawing that is a netlist", |p| {
            p.sheets[0].drawing = p.texts[0].file.unwrap()
        }),
        ("a file outside its part", |p| {
            p.store.last_mut().unwrap().length += 1
        }),
        ("a part with bytes that nothing names", |p| {
            p.parts[0].size += 1
        }),
        ("a sheet without the one above it", |p| {
            p.sheets[0].depth = 1
        }),
        ("a figure that is not there", |p| {
            p.opens.figure = Some(FigureRef {
                result: 0,
                figure: 9,
            })
        }),
    ];
    for (name, change) in cases {
        let mut page = packed.page.clone();
        change(&mut page);
        assert!(rspice_publication::check::check(&page).is_err(), "{name}");
    }
    let Content::Strips(strips) = &packed.page.results[0].figures[0].content else {
        panic!()
    };
    let mut strips = strips.clone();
    strips.data[0].length = 90_000;
    let mut page = packed.page.clone();
    page.results[0].figures[0].content = Content::Strips(strips);
    assert!(matches!(
        rspice_publication::check::check(&page),
        Err(PageError::Invalid { .. })
    ));
}

#[test]
fn unpacking_stops_at_its_limit() {
    let (packed, ..) = page(500);
    assert_eq!(
        unpack(&packed.description, 100),
        Err(PageError::DescriptionTooLarge)
    );
}

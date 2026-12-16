use super::numbers::Selection;
use super::reader::{Cell, Edge, Guard, Target, read};

fn cells(input: &str) -> Result<Vec<Cell<'_>>, String> {
    let mut cells = Vec::new();
    read(input, Selection::new(-12, 1, "", "", "")?, |cell| {
        cells.push(cell);
        Ok(())
    })?;
    Ok(cells)
}

#[test]
fn versions_and_headers_select_the_hierarchy_and_tick_size() {
    for version in ["2.1", "3.0", "4.0"] {
        let source = format!(
            r#"(DELAYFILE
        (SDFVERSION "{version}") (DESIGN "t") (DIVIDER /) (TIMESCALE 100 ps)
        (CELL (CELLTYPE "gate") (INSTANCE block/u1)
            (DELAY (ABSOLUTE (IOPATH (posedge A) Z (10:20:30) (40)))
                (increment (IOPATH (negedge A) Z (-0.5)))
                (PATHPULSE A Z (1) (2)))
            (TIMINGCHECK (SETUPHOLD D (posedge CK) (3) (0.5)))) // ps
        (CELL (CELLTYPE "gate") (INSTANCE *) /* other instances */
            (DELAY (ABSOLUTE (COND enable == 1'b1 (IOPATH A Z (4))) (CONDELSE (IOPATH A Z (5)))))))"#
        );
        let result = cells(&source).unwrap();
        let cell = &result[0];
        assert_eq!(cell.kind, "gate");
        assert_eq!(cell.line, 3);
        assert_eq!(cell.divider, '/');
        assert_eq!(cell.instance, "block/u1");
        assert!(
            matches!(cell.records[0].target, Target::Path { input, output:"Z", guard:Guard::All } if input.name == "A" && input.edge == Some(Edge::Rise))
        );
        assert_eq!(cell.records[0].line, 4);
        assert_eq!(cell.records[0].ticks, [Some(2000), Some(4000)]);
        assert!(cell.records[1].incremental);
        assert_eq!(cell.records[1].ticks, [Some(-50)]);
        assert!(matches!(
            cell.records[2].target,
            Target::Pulse {
                path: Some(("A", "Z"))
            }
        ));
        assert!(
            matches!(cell.records[3].target, Target::Check{ kind:"SETUPHOLD", first, second:Some(b)} if first.name == "D" && b.name == "CK")
        );
        assert_eq!(cell.records[3].ticks, [Some(300), Some(50)]);
        assert_eq!(result[1].instance, "*");
        assert!(matches!(
            result[1].records[0].target,
            Target::Path {
                guard: Guard::If("enable"),
                ..
            }
        ));
        assert!(matches!(
            result[1].records[1].target,
            Target::Path {
                guard: Guard::Else,
                ..
            }
        ));
    }
}

#[test]
fn port_and_interconnect_records_default_to_nanoseconds_and_dot_divider() {
    let result = cells(
        r#"(DELAYFILE (SDFVERSION "3.0")
    (CELL (CELLTYPE "chip") (INSTANCE)
     (DELAY (ABSOLUTE (INTERCONNECT u1.z u2.a (.5)) (PORT x (1) (2))))))"#,
    )
    .unwrap();
    let cell = &result[0];
    assert_eq!(cell.divider, '.');
    assert_eq!(cell.instance, "");
    assert!(matches!(
        cell.records[0].target,
        Target::Wire {
            source: Some("u1.z"),
            receiver: "u2.a"
        }
    ));
    assert_eq!(cell.records[0].ticks, [Some(500)]);
    assert!(matches!(
        cell.records[1].target,
        Target::Wire {
            source: None,
            receiver: "x"
        }
    ));
}

#[test]
fn incomplete_unknown_and_malformed_data_report_the_offending_line() {
    for (body, expected) in [
        ("(TIMESCALE 2.5 ns)", "TIMESCALE"),
        ("(TIMESCALE 1xs)", "TIMESCALE"),
        ("(DIVIDER :)", "DIVIDER"),
        (
            "(CELL (CELLTYPE \"g\") (INSTANCE u) (DELAY (ABSOLUTE (COND A (CONDELSE (IOPATH X Y (1)))))))",
            "requires an IOPATH",
        ),
        (
            "(CELL (CELLTYPE \"g\") (INSTANCE u) (DELAY (ABSOLUTE (COND A && B (IOPATH X Y (1))))))",
            "unsupported SDF COND",
        ),
        ("(SDFVERSION \"4.0\")", "repeated"),
        (
            "(CELL (CELLTYPE \"c\") (INSTANCE u) (DELAY (ABSOLUTE (DEVICE (2)))))",
            "DEVICE",
        ),
        (
            "(CELL (CELLTYPE \"c\") (INSTANCE u) (DELAY (INCREMENT (IOPATH x y (5:9)))))",
            "triple",
        ),
        (
            "(CELL (CELLTYPE \"c\") (INSTANCE u) (TIMINGCHECK (SKEW x)))",
            "SKEW",
        ),
        (
            "(CELL (CELLTYPE \"c\") (INSTANCE u) (TIMINGENV))",
            "TIMINGENV",
        ),
        ("/*", "comment"),
    ] {
        let message = cells(&format!("(DELAYFILE (SDFVERSION \"3.0\")\n{body})")).unwrap_err();
        assert!(
            message.contains("line 2") && message.contains(expected),
            "{message}"
        );
    }
    let deep = format!("(DELAYFILE (SDFVERSION \"3.0\"){}", "(".repeat(2000));
    assert!(cells(&deep).unwrap_err().contains("nested too deeply"));
}

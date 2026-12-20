//! Implicit OP aggregation keeps each coordinate's verification contract.
mod common;
use std::process::Command;

#[test]
fn implicit_and_explicit_points_have_identical_coordinate_local_verdicts() {
    let dir = common::test_dir("implicit_checks");
    let mut reference = None;
    for op in [".op", ""] {
        for format in ["junit", "tap"] {
            let deck = format!(
                "implicit\n.param p=1\nV1 out 0 {{p}}\nR1 out 0 1k\n.if (p>1)\nR2 out y 1k\nR3 y 0 1k\n.endif\n.step param p list 1 2\n{op}\n.meas op voltage max V(out)\n.assert rail expr='V(out)' max=0.5 level=error\n.end\n"
            );
            std::fs::write(dir.join("sweep.cir"), deck).unwrap();
            let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
                .current_dir(&dir)
                .args([
                    "--quiet",
                    "run",
                    "sweep.cir",
                    "--summary",
                    "-",
                    "--meas-file",
                    "values.json",
                    "--report-format",
                    format,
                    "--report-file",
                    "ci.txt",
                ])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(3), "{output:?}");
            let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let values = common::read_json(&dir.join("values.json"));
            let ci = std::fs::read_to_string(dir.join("ci.txt")).unwrap();
            let runs = doc["runs"].as_array().unwrap();
            assert_eq!(runs.len(), 2, "{doc}");
            assert_ne!(runs[0]["coordinate"], runs[1]["coordinate"]);
            assert_eq!(doc["assertions"].as_array().unwrap().len(), 2);
            assert_eq!(values["measurements"].as_array().unwrap().len(), 2);
            assert_eq!(values["accepted"], false);
            for (i, run) in runs.iter().enumerate() {
                let label = run["name"].as_str().unwrap();
                assert!(label.contains(run["coordinate"].as_str().unwrap()));
                assert_eq!(run["passed"], false);
                assert_eq!(run["analyses"].as_array().unwrap().len(), 1);
                let analysis = &run["analyses"][0];
                assert_eq!(analysis["id"], "op-001");
                assert_eq!(analysis["status"], "failed");
                assert_eq!(analysis["assertions"], 1);
                assert_eq!(analysis["measurements"], 1);
                let saved = &values["measurements"][i];
                assert_eq!(saved["run"], label);
                assert_eq!(saved["name"], "VOLTAGE");
                assert_eq!(saved["value"], (i + 1) as f64);
                let receipt = &run["measurements"][0];
                for key in ["name", "value", "source"] {
                    assert_eq!(saved[key], receipt[key]);
                }
                assert_eq!(saved["source"]["analysis_id"], analysis["id"]);
                assert_eq!(
                    doc["assertions"][i]["violations"][0]["extreme"],
                    saved["value"]
                );
                for (name, class, failed) in [
                    ("VOLTAGE", "measurement-1", false),
                    (".ASSERT rail", "assertion-1", true),
                ] {
                    let id = format!("{label} / op-001 / {class}");
                    if format == "junit" {
                        let xml = roxmltree::Document::parse(&ci).unwrap();
                        let case = xml
                            .descendants()
                            .find(|n| {
                                n.has_tag_name("testcase")
                                    && n.attribute("classname") == Some(id.as_str())
                            })
                            .unwrap();
                        assert_eq!(case.attribute("name"), Some(name));
                        assert_eq!(case.children().any(|n| n.has_tag_name("failure")), failed);
                    } else {
                        let row = ci.lines().find(|row| row.contains(&id)).unwrap();
                        assert!(row.contains(name));
                        assert_eq!(row.starts_with("not ok "), failed);
                    }
                }
            }
            if let Some(expected) = &reference {
                assert_eq!(&values["measurements"], expected);
            } else {
                reference = Some(values["measurements"].clone());
            }
        }
    }
}

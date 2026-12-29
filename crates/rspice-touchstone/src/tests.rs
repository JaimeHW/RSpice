//! Reading whole files: every version, kind and arrangement the format has.

use super::*;

fn c(re: f64, im: f64) -> Complex64 {
    Complex64::new(re, im)
}

fn close(a: &[Complex64], b: &[Complex64], tolerance: f64) {
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(b) {
        assert!((x - y).norm() <= tolerance, "{a:?}\n!=\n{b:?}");
    }
}

/// A 30 Ω series resistor between two 50 Ω ports.
const SERIES_S: [f64; 2] = [30.0 / 130.0, 100.0 / 130.0];

#[test]
fn a_version_one_two_port_keeps_its_column_order() {
    let network = read("r.s2p", b"# Hz S RI R 50\n1e6 0.1 0 0.2 0 0.3 0 0.4 0\n").unwrap();
    assert_eq!(network.version, Version::V1_0);
    assert_eq!(network.ports, 2);
    assert_eq!(network.frequencies_hz, [1e6]);
    // N11 N21 N12 N22.
    assert_eq!(network.entry(0, 1, 0), c(0.2, 0.0));
    assert_eq!(network.entry(0, 0, 1), c(0.3, 0.0));
    assert_eq!(network.reference_ohms, [50.0, 50.0]);
}

#[test]
fn polar_unit_waves_follow_the_matrix_layout() {
    let data = b"[Version] 2.0\n# Hz S MA R 50\n[Number of Ports] 2\n\
        [Number of Frequencies] 2\n[Two-Port Data Order] 21_12\n[Matrix Format] Lower\n\
        [Network Data]\n1 0 0 1 35 0 0\n2 0.9999999999999999 0 0 0 1 80\n[End]\n";
    let network = read("port.s2p", data).unwrap();
    assert_eq!(network.unit_s_entries().collect::<Vec<_>>(), [1, 2, 7]);
    let db = read("port.s1p", b"# Hz S DB R 50\n1 0 45\n2 -0.1 0\n").unwrap();
    assert_eq!(db.unit_s_entries().collect::<Vec<_>>(), [0]);
    let ri = read("port.s1p", b"# Hz S RI R 50\n1 1 0\n").unwrap();
    assert_eq!(ri.unit_s_entries().next(), None);
    let mixed = read(
        "port.s2p",
        b"[Version] 2.0\n# Hz S MA R 50\n[Number of Ports] 2\n\
        [Number of Frequencies] 1\n[Two-Port Data Order] 21_12\n[Mixed-Mode Order] D1,2 C1,2\n\
        [Network Data]\n1 1 45 0 0 0 0 1 70\n[End]\n",
    )
    .unwrap();
    assert_eq!(mixed.unit_s_entries().next(), None);
}

#[test]
fn the_same_series_resistor_reads_alike_in_every_kind_and_version() {
    let (s11, s21) = (SERIES_S[0], SERIES_S[1]);
    let s = format!("# Hz S RI R 50\n1 {s11} 0 {s21} 0 {s21} 0 {s11} 0\n");
    let g = 1.0 / 30.0;
    // Version 1 normalises Y by the reference: y = Y·R.
    let y1 = format!(
        "# Hz Y RI R 50\n1 {} 0 {} 0 {} 0 {} 0\n",
        g * 50.0,
        -g * 50.0,
        -g * 50.0,
        g * 50.0
    );
    let y2 = format!(
        "[Version] 2.0\n# Hz Y RI R 50\n[Number of Ports] 2\n[Two-Port Data Order] 12_21\n[Number of Frequencies] 1\n[Network Data]\n1 {g} 0 {} 0 {} 0 {g} 0\n[End]\n",
        -g, -g
    );
    // H: h11 = 30 Ω, h12 = 1, h21 = −1, h22 = 0, normalised to 1 Ω.
    let h = "# Hz H RI R 1\n1 30 0 -1 0 1 0 0 0\n".to_owned();
    // G in version 2.1: g11 = 0, g12 = −1, g21 = 1, g22 = 30 Ω.
    let g21 = "[Version] 2.1\n# Hz G RI R 50\n[Number of Ports] 2\n[Two-Port Data Order] 21_12\n[Number of Frequencies] 1\n[Network Data]\n1 0 0 1 0 -1 0 30 0\n[End]\n".to_owned();
    let expected = [c(s11, 0.0), c(s21, 0.0), c(s21, 0.0), c(s11, 0.0)];
    for (name, text) in [
        ("s.s2p", s),
        ("y.y2p", y1),
        ("y.ts", y2),
        ("h.s2p", h),
        ("g.ts", g21),
    ] {
        let network = read(name, text.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e}"));
        // H was normalised to 1 Ω, so its S is taken at the 1 Ω reference;
        // renormalise by reading S at 50 Ω from the absolute Z-free form.
        let s = if network.kind == ParameterKind::H {
            convert::to_s(network.kind, network.matrix(0), &[50.0, 50.0]).unwrap()
        } else {
            network.s_matrices().unwrap()
        };
        close(&s, &expected, 1e-12);
    }
}

#[test]
fn version_one_one_gives_each_port_its_own_reference() {
    let network = read("r.s2p", b"# Hz S RI R 50 75\n1 0.1 0 0.2 0 0.2 0 0.1 0\n").unwrap();
    assert_eq!(network.version, Version::V1_1);
    assert_eq!(network.reference_ohms, [50.0, 75.0]);
    assert_eq!(network.option_reference_ohms, 50.0);
    for (text, expected) in [
        (
            "# Hz S RI R 50 75 75\n1 0.1 0 0.2 0 0.2 0 0.1 0\n",
            "3 reference resistances for 2 ports",
        ),
        (
            "# Hz S R 50 75 RI\n1 0.1 0 0.2 0 0.2 0 0.1 0\n",
            "must end the option line",
        ),
    ] {
        let error = read("r.s2p", text.as_bytes()).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let error = read(
        "r.ts",
        b"[Version] 2.0\n# Hz S RI R 50 75\n[Number of Ports] 1\n[Number of Frequencies] 1\n[Network Data]\n1 0 0\n[End]\n",
    )
    .unwrap_err();
    assert!(error.to_string().contains("[Reference]"), "{error}");
}

#[test]
fn version_two_reference_lists_and_matrix_formats() {
    let text = "[Version] 2.0\n# GHz S MA R 50\n[Number of Ports] 3\n[Reference] 50\n75 100\n[Number of Frequencies] 1\n[Matrix Format] Upper\n[Network Data]\n1 0.1 0 0.2 90 0.3 0\n0.4 0 0.5 0\n0.6 0\n[End]\n";
    let network = read("x.ts", text.as_bytes()).unwrap();
    assert_eq!(network.version, Version::V2_0);
    assert_eq!(network.reference_ohms, [50.0, 75.0, 100.0]);
    assert_eq!(network.frequencies_hz, [1e9]);
    assert!((network.entry(0, 0, 1) - c(0.0, 0.2)).norm() < 1e-15);
    assert_eq!(network.entry(0, 1, 0), network.entry(0, 0, 1));
    assert_eq!(network.entry(0, 2, 1), c(0.5, 0.0));
}

#[test]
fn a_mixed_mode_file_reads_as_single_ended_ports() {
    // Ports 1 and 2 loaded by 30 Ω and 80 Ω to ground, port 3 a 50 Ω match,
    // written in the order D1,2 S3 C1,2.
    let (g1, g2) = ((30.0 - 50.0) / 80.0, (80.0 - 50.0) / 130.0_f64);
    let (dd, dc) = ((g1 + g2) / 2.0, (g1 - g2) / 2.0);
    let text = format!(
        "[Version] 2.0\n# Hz S RI R 50\n[Number of Ports] 3\n[Number of Frequencies] 1\n[Mixed-Mode Order] D1,2 S3\nC1,2\n[Network Data]\n1 {dd} 0 0 0 {dc} 0\n0 0 0 0 0 0\n{dc} 0 0 0 {dd} 0\n[End]\n"
    );
    let network = read("mm.ts", text.as_bytes()).unwrap();
    assert_eq!(network.mixed_mode_order.as_ref().map(Vec::len), Some(3));
    let mut expected = vec![c(0.0, 0.0); 9];
    expected[0] = c(g1, 0.0);
    expected[4] = c(g2, 0.0);
    close(network.matrix(0), &expected, 1e-15);
    // Results import keeps refusing it.
    let options = ReadOptions {
        mixed_mode: false,
        ..ReadOptions::default()
    };
    let error = read_with("mm.ts", text.as_bytes(), &options).unwrap_err();
    assert!(error.to_string().contains("mixed-mode"), "{error}");
}

#[test]
fn hybrid_parameters_belong_to_two_ports_only() {
    let error = read("h.s1p", b"# Hz H RI R 50\n1 1 0\n").unwrap_err();
    assert!(
        error.to_string().contains("two-port networks only"),
        "{error}"
    );
    let options = ReadOptions {
        non_s_data: false,
        ..ReadOptions::default()
    };
    let error = read_with("y.s1p", b"# Hz Y RI R 50\n1 1 0\n", &options).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Touchstone line 1: only S-parameter data is supported (found 'Y')"
    );
}

#[test]
fn noise_parameters_follow_each_version_rule() {
    // Version 1: Rn normalised to the option reference; the block starts
    // where the frequency sweep restarts.
    let v1 = "# GHz S MA R 50\n2 .95 -26 3.57 157 .04 76 .66 -14\n22 .60 -144 1.30 40 .14 40 .56 -85\n4 .7 .64 69 .38\n18 2.7 .46 -33 .40\n";
    let network = read("amp.s2p", v1.as_bytes()).unwrap();
    let noise = network.noise_parameters().unwrap();
    assert_eq!(noise.len(), 2);
    assert!((noise[0].rn_ohms - 19.0).abs() < 1e-12);
    assert!((noise[0].fmin - 10f64.powf(0.07)).abs() < 1e-12);
    assert_eq!(noise[0].frequency_hz, 4e9);
    // Version 2: Rn in ohms.
    let v2 = "[Version] 2.0\n#\n[Number of Ports] 2\n[Two-Port Data Order] 21_12\n[Number of Frequencies] 2\n[Number of Noise Frequencies] 2\n[Reference] 50 25.0\n[Network Data]\n2 .95 -26 3.57 157 .04 76 .66 -14\n22 .60 -144 1.30 40 .14 40 .56 -85\n[Noise Data]\n4 .7 .64 69 19\n18 2.7 .46 -33 20\n[End]\n";
    let network = read("amp.ts", v2.as_bytes()).unwrap();
    let noise = network.noise_parameters().unwrap();
    assert!((noise[1].rn_ohms - 20.0).abs() < 1e-12);
    assert_eq!(noise[1].reference_ohms, 50.0);
    // A block that does not increase is refused with its line.
    let bad = v2.replace("18 2.7", "3 2.7");
    let error = read("amp.ts", bad.as_bytes())
        .unwrap()
        .noise_parameters()
        .unwrap_err();
    assert!(error.to_string().contains("line 13"), "{error}");
}

#[test]
fn no_port_cap_unless_the_caller_sets_one() {
    let mut text = String::from(
        "[Version] 2.0\n# Hz S RI R 50\n[Number of Ports] 70\n[Number of Frequencies] 1\n[Network Data]\n1",
    );
    for _ in 0..70 * 70 {
        text.push_str(" 0 0");
    }
    text.push_str("\n[End]\n");
    assert_eq!(read("big.ts", text.as_bytes()).unwrap().ports, 70);
    let options = ReadOptions {
        max_ports: Some(64),
        ..ReadOptions::default()
    };
    let error = read_with("big.ts", text.as_bytes(), &options).unwrap_err();
    assert!(error.to_string().contains("1 to 64"), "{error}");
}

#[test]
fn port_counts_come_from_every_extension_the_tools_write() {
    for (name, ports) in [
        ("a.s2p", Some(2)),
        ("a.Y5P", Some(5)),
        ("a.z12p", Some(12)),
        ("a.ts", None),
        ("a.txt", None),
    ] {
        assert_eq!(ports_from_file_name(name).unwrap(), ports, "{name}");
    }
}

#[test]
fn a_version_one_file_without_a_hint_infers_its_ports() {
    // Two frequencies of a 3-port.
    let mut text = String::from("# Hz S RI R 50\n");
    for f in [1, 2] {
        text.push_str(&format!(
            "{f} 0.1 0 0 0 0 0\n0 0 0.1 0 0 0\n0 0 0 0 0.1 0\n"
        ));
    }
    assert_eq!(read("a.ts", text.as_bytes()).unwrap().ports, 3);
}

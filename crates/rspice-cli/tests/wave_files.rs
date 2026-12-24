//! `.WAVE` writes a PCM file of the transient's signals into the deck's folder, once the run
//! has finished.

mod common;

use common::{run_rspice, test_dir};
use rspice_core::ResourceLimits;
use rspice_core::io::wav::{WavData, read_wav};
use std::path::Path;

const DIVIDER: &str = "divider\nV1 a 0 SIN(0 0.8 50)\nR1 a b 2\nR2 b 0 2\n";

fn run(deck: &Path) -> std::process::Output {
    run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--deck-output-dir",
        deck.parent().unwrap().to_str().unwrap(),
        "--replace-deck-files",
    ])
}

fn ok(deck: &Path) {
    let output = run(deck);
    assert!(
        output.status.success(),
        "rspice run {} failed: {}",
        deck.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wav(path: &Path) -> WavData {
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    read_wav(&mut std::io::Cursor::new(bytes), ResourceLimits::default()).expect("a WAV file")
}

#[test]
fn a_wave_card_writes_its_file_beside_the_deck() {
    let dir = test_dir("wave-divider");
    let deck = dir.join("divider.cir");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(
        &deck,
        format!(
            "{DIVIDER}.tran 0 20m\n.wave .\\out.wav 16 1000 V(a) I(R1) V(a,b)\n\
             .wave sub/eight.wav 8 500 V(b)\n.end\n"
        ),
    )
    .unwrap();
    ok(&deck);
    let out = wav(&dir.join("out.wav"));
    assert_eq!(
        (
            out.format().channels(),
            out.format().sample_rate(),
            out.format().bits()
        ),
        (3, 1000, 16)
    );
    assert_eq!(out.frames(), 20);
    let quarter = std::f64::consts::FRAC_PI_2 / (2.0 * std::f64::consts::PI * 50.0);
    let frame = (quarter * 1000.0).round() as usize;
    for (channel, peak) in [(0, 0.8), (1, 0.2), (2, 0.4)] {
        assert!(
            (out.sample(frame, channel) - peak).abs() < 1e-3,
            "channel {channel} at 5 ms: {}",
            out.sample(frame, channel)
        );
    }
    let eight = wav(&dir.join("sub").join("eight.wav"));
    assert_eq!((eight.format().bits(), eight.frames()), (8, 10));
}

#[test]
fn a_stepped_card_writes_a_file_a_step_or_keeps_the_last_steps() {
    let dir = test_dir("wave-step");
    let deck = dir.join("step.cir");
    std::fs::write(
        &deck,
        "step\n.param r=1\nV1 a 0 {r/4}\nR1 a 0 1k\n.step param r list 1 2\n.tran 0 10m\n\
         .wave {\"s\"+r+\".wav\"} 16 1000 V(a)\n.wave fixed.wav 16 1000 V(a)\n.end\n",
    )
    .unwrap();
    ok(&deck);
    let first = wav(&dir.join("s1.wav"));
    let second = wav(&dir.join("s2.wav"));
    assert!(
        (first.sample(0, 0) - 0.25).abs() < 1e-4,
        "{}",
        first.sample(0, 0)
    );
    assert!(
        (second.sample(0, 0) - 0.5).abs() < 1e-4,
        "{}",
        second.sample(0, 0)
    );
    assert_eq!(
        std::fs::read(dir.join("fixed.wav")).unwrap(),
        std::fs::read(dir.join("s2.wav")).unwrap(),
        "one name for every step keeps the last step's file"
    );
}

#[test]
fn a_file_outside_the_decks_folder_is_refused_before_the_run() {
    let dir = test_dir("wave-outside");
    let inner = dir.join("deck");
    std::fs::create_dir_all(&inner).unwrap();
    for (card, reason) in [
        (".wave ../up.wav 8 100 V(a)", "it leaves the deck's folder"),
        (".wave C:\\output.wav 8 100 V(a)", "it is an absolute path"),
        (".wave /tmp/output.wav 8 100 V(a)", "it is an absolute path"),
    ] {
        let deck = inner.join("outside.cir");
        std::fs::write(&deck, format!("{DIVIDER}.tran 0 10m\n{card}\n.end\n")).unwrap();
        let output = run(&deck);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{card}");
        assert!(stderr.contains(reason), "{card}: {stderr}");
        assert!(!dir.join("up.wav").exists(), "{card}");
    }
}

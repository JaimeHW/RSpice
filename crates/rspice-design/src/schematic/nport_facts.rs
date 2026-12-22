//! What a Touchstone file holds, in the line an S-parameter block's sheet
//! shows under it.

use rspice_core_base::notice::frequency_text;
use rspice_core_devices::device::nport::{
    DcExtrapolation, HfExtrapolation, Interpolation, NetworkData,
};
use rspice_vocabulary::quantity::{EngineeringPrecision, format_engineering_display_with};

/// The passivity check's tolerance until a block sets its own: a point may
/// be over no gain by this much.
const PASSIVITY_TOLERANCE: f64 = -1e-6;

/// What a Touchstone file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NPortFacts {
    pub ports: usize,
    /// `2 ports, S data at 50 Ω, 401 points from 10 MHz to 6 GHz. Passive; no
    /// noise data. Can measure delays up to 66.8 ns.`
    pub line: String,
}

/// Read the Touchstone file `name` from its bytes, or say why a block cannot
/// use it.
pub fn nport_facts(name: &str, bytes: &[u8]) -> Result<NPortFacts, String> {
    let shown = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let unread = |error: String| {
        let end = if error.ends_with('.') { "" } else { "." };
        format!("'{shown}' cannot be read: {error}{end}")
    };
    let network =
        rspice_touchstone::read(name, bytes).map_err(|error| unread(error.to_string()))?;
    let size = network.ports * network.ports;
    let matrices = network
        .s_matrices()
        .map_err(|error| unread(error.to_string()))?
        .chunks(size)
        .map(<[_]>::to_vec)
        .collect();
    let data = NetworkData::new(
        network.ports,
        network.frequencies_hz.clone(),
        matrices,
        network.reference_ohms.clone(),
        Interpolation::Linear,
        DcExtrapolation::Constant,
        HfExtrapolation::Constant,
    )
    .map_err(unread)?;
    let noise = network
        .noise_parameters()
        .map_err(|error| unread(error.to_string()))?;

    let ports = network.ports;
    let points = network.frequencies_hz.len();
    let band = range(&network.frequencies_hz, "at").unwrap_or_default();
    let gain = if data.passivity(PASSIVITY_TOLERANCE).is_some() {
        "Has gain"
    } else {
        "Passive"
    };
    let noise = range(
        &noise
            .iter()
            .map(|record| record.frequency_hz)
            .collect::<Vec<_>>(),
        "at",
    )
    .map_or_else(
        || "no noise data".to_owned(),
        |band| format!("noise data {band}"),
    );
    let delay = longest_delay(&network.frequencies_hz).map_or_else(String::new, |delay| {
        format!(" Can measure delays up to {}.", delay_text(delay))
    });
    Ok(NPortFacts {
        ports,
        line: format!(
            "{ports} port{}, {} data at {}, {points} point{} {band}. {gain}; {noise}.{delay}",
            plural(ports),
            network.kind.letter(),
            resistance(&network.reference_ohms),
            plural(points),
        ),
    })
}

const fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// `from 10 MHz to 6 GHz`, or `at 1 GHz` for one frequency; `None` for none.
fn range(frequencies: &[f64], single: &str) -> Option<String> {
    let (first, last) = (*frequencies.first()?, *frequencies.last()?);
    Some(if first == last {
        format!("{single} {}", frequency_text(first))
    } else {
        format!("from {} to {}", frequency_text(first), frequency_text(last))
    })
}

/// The longest delay, in seconds, that points at `frequencies` tell from a
/// shorter one; `None` for a single point, which tells none.
///
/// A path longer by one over the spacing of two neighbouring points turns
/// once more between them and has the same values at both. The widest spacing
/// is the first to hide a turn.
fn longest_delay(frequencies: &[f64]) -> Option<f64> {
    frequencies
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .reduce(f64::max)
        .filter(|spacing| *spacing > 0.0)
        .map(f64::recip)
}

/// A delay to three digits, as a sentence writes it: `66.8 ns`.
fn delay_text(seconds: f64) -> String {
    let rounded = format!("{seconds:.2e}").parse().unwrap_or(seconds);
    let text = format_engineering_display_with(rounded, EngineeringPrecision::UpTo(2));
    let digits = text.trim_end_matches(char::is_alphabetic);
    format!("{digits} {}s", &text[digits.len()..])
}

/// `50 Ω`, or `50 to 75 Ω` where the ports' references differ.
fn resistance(ohms: &[f64]) -> String {
    let low = ohms.iter().copied().fold(f64::INFINITY, f64::min);
    let high = ohms.iter().copied().fold(0.0, f64::max);
    if low == high {
        format!("{low} \u{3a9}")
    } else {
        format!("{low} to {high} \u{3a9}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_says_what_the_file_holds() {
        let pad = "# MHz S RI R 50\n10 0 0 0.5 0 0.5 0 0 0\n6000 0 0 0.5 0 0.5 0 0 0\n";
        let facts = nport_facts("filters/pad.s2p", pad.as_bytes()).expect("a file");
        assert_eq!(facts.ports, 2);
        assert_eq!(
            facts.line,
            "2 ports, S data at 50 \u{3a9}, 2 points from 10 MHz to 6 GHz. Passive; no noise data. \
             Can measure delays up to 167 ps."
        );

        let amplifier = "# GHz S MA R 50\n1 0.1 0 3 0 0 0 0.1 0\n2 0.1 0 2 0 0 0 0.1 0\n\
                         ! noise\n1 0.5 0.2 0 0.1\n2 0.7 0.2 0 0.1\n";
        let facts = nport_facts("pa.s2p", amplifier.as_bytes()).expect("a file");
        assert!(
            facts
                .line
                .contains("Has gain; noise data from 1 GHz to 2 GHz."),
            "{}",
            facts.line
        );

        let error = nport_facts("folder/pad.s2p", b"# MHz S RI R 50\n10 0 0 0.5\n")
            .expect_err("a file cut short");
        assert!(
            error.starts_with("'pad.s2p' cannot be read: ") && error.ends_with('.'),
            "{error}"
        );
    }

    /// The widest spacing between two points sets the longest delay a file
    /// tells, wherever in the file it is; one point has no spacing.
    #[test]
    fn the_widest_spacing_sets_the_longest_delay() {
        let ends = |megahertz: &[f64]| {
            let mut file = "# MHz S RI R 50\n".to_owned();
            for frequency in megahertz {
                file.push_str(&format!("{frequency} 0.5 0\n"));
            }
            let line = nport_facts("open.s1p", file.as_bytes())
                .expect("a file")
                .line;
            line.split_once("no noise data.")
                .expect("its end")
                .1
                .to_owned()
        };
        for (megahertz, end) in [
            (&[1000.0][..], ""),
            (
                &[0.0, 250.0, 500.0, 750.0],
                " Can measure delays up to 4 ns.",
            ),
            (
                &[0.3, 10.3, 20.3, 30.3],
                " Can measure delays up to 100 ns.",
            ),
            (
                &[1.0, 2.0, 5.0, 10.0, 20.0, 50.0],
                " Can measure delays up to 33.3 ns.",
            ),
            (
                &[0.0, 0.03, 0.06],
                " Can measure delays up to 33.3 \u{b5}s.",
            ),
        ] {
            assert_eq!(ends(megahertz), end, "{megahertz:?}");
        }
    }
}

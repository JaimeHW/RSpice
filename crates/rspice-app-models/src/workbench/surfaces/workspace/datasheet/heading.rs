//! What a column's heading says: the quantity it names, the unit it gives
//! it in, and the biases and temperature it was taken at, in the ways
//! datasheets, digitizers and spreadsheets write them: `IC (mA)`,
//! `I_C/mA`, `hFE at 25 °C`, `IC (mA) at IB = 20 µA`, `20 µA`.

use rspice_simulation::model_curves::{CurveDevice, PlottedQuantity, TEMPERATURE, units_of};

use super::table::number;

/// The plain unit of every quantity a curve is drawn in.
const PLAIN_UNITS: [&str; 10] = ["A", "V", "F", "C", "s", "Hz", "Ω", "°C", "dB", "°"];

/// A heading, taken apart.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Heading {
    /// The quantity it names, without its sign; empty where it names none.
    pub(super) name: String,
    /// The quantity is written with a minus, as a p-type device's is.
    pub(super) negative: bool,
    /// The unit, as written.
    pub(super) unit: String,
    pub(super) stated: Vec<Stated>,
}

/// A bias or a temperature a heading states.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Stated {
    /// The quantity; empty where the heading gives the value alone.
    pub(super) name: String,
    value: f64,
    unit: String,
    /// The value with its scale, where the unit is no more than a scale:
    /// `IB = 20u`.
    scaled: Option<f64>,
}

impl Stated {
    /// Whether the value is written in a unit of the quantity `unit` is.
    pub(super) fn is_in(&self, unit: &str) -> bool {
        !self.unit.is_empty() && read_unit(&self.unit, unit).is_some()
    }

    /// The value in the plain unit `unit`.
    pub(super) fn value_in(&self, unit: &str) -> Option<f64> {
        if self.unit.is_empty() {
            return Some(self.value);
        }
        read_unit(&self.unit, unit)
            .and_then(|given| rspice_simulation::model_curves::unit_scale(given, unit))
            .map(|scale| plain(self.value * scale))
            .or(self.scaled)
    }

    /// `text` as a value: a number and its unit.
    fn value(name: &str, text: &str) -> Option<Self> {
        let text = text.trim();
        let end = text
            .char_indices()
            .find(|(at, character)| {
                !(character.is_ascii_digit()
                    || *character == '.'
                    || (*at == 0 && matches!(character, '-' | '+' | '\u{2212}' | '\u{2013}')))
            })
            .map_or(text.len(), |(at, _)| at);
        Some(Self {
            name: name.trim().to_owned(),
            value: number(&text[..end])?,
            unit: text[end..].trim().to_owned(),
            scaled: number(text),
        })
    }

    /// A condition as a heading writes one: `VCE = 1 V`, or `25 °C`.
    fn read(text: &str) -> Option<Self> {
        match text.split_once(['=', ':']) {
            Some((name, value)) => Self::value(name, value),
            None => Self::value("", text).filter(|stated| is_unit(&stated.unit)),
        }
    }

    /// Whether the value is the temperature.
    pub(super) fn is_temperature(&self, device: CurveDevice) -> bool {
        if self.name.is_empty() {
            self.is_in(TEMPERATURE.unit)
        } else {
            names(&self.name, TEMPERATURE, device)
        }
    }
}

/// `value` without the last bits a change of scale leaves in it, so 20 µA
/// is 20e-6 however it was reached.
pub(super) fn plain(value: f64) -> f64 {
    format!("{value:.14e}").parse().unwrap_or(value)
}

/// The unit `text` writes, among those a quantity in `unit` is given in.
pub(super) fn read_unit(text: &str, unit: &str) -> Option<&'static str> {
    let text = text.trim().trim_matches(['(', ')', '[', ']']).trim();
    if unit.is_empty() {
        return matches!(text, "" | "-" | "\u{2013}" | "\u{2212}" | "1" | "A/A").then_some("");
    }
    let mut spelled = text.replace(['\u{b5}', '\u{3bc}'], "u");
    for (word, sign) in [
        ("ohms", "Ω"),
        ("ohm", "Ω"),
        ("\u{2126}", "Ω"),
        ("degrees", "°"),
        ("degree", "°"),
        ("deg", "°"),
        ("\u{ba}", "°"),
        ("\u{2103}", "°C"),
        ("° ", "°"),
    ] {
        if let Some(at) = spelled.to_ascii_lowercase().find(word) {
            spelled.replace_range(at..at + word.len(), sign);
        }
    }
    if unit == "°C" && matches!(spelled.as_str(), "C" | "c") {
        spelled = "°C".to_owned();
    }
    let given = units_of(unit);
    let spelling = |name: &str| name.replace('\u{b5}', "u");
    given
        .iter()
        .copied()
        .find(|name| spelling(name) == spelled)
        .or_else(|| {
            // Old datasheets print their units in capitals.
            let mut alike = given
                .iter()
                .copied()
                .filter(|name| spelling(name).eq_ignore_ascii_case(&spelled));
            alike.next().filter(|_| alike.next().is_none())
        })
}

/// Whether `text` is a unit of some quantity a curve is drawn in.
pub(super) fn is_unit(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && (read_unit(text, "").is_some()
            || PLAIN_UNITS
                .iter()
                .any(|unit| read_unit(text, unit).is_some()))
}

/// Take `text`, a column's heading, apart.
pub(super) fn read(text: &str) -> Heading {
    let mut heading = Heading::default();
    let (main, after) = split_at(text);
    for part in conditions(after) {
        heading.stated.extend(Stated::read(part));
    }
    let mut parts = main.split([',', ';']);
    let first = parts.next().unwrap_or_default().trim();
    for part in parts.flat_map(conditions) {
        match Stated::read(part) {
            Some(stated) => heading.stated.push(stated),
            None if heading.unit.is_empty() && is_unit(part) => part.clone_into(&mut heading.unit),
            None => {}
        }
    }
    // A condition after the name with nothing between them: `hFE 25 °C`,
    // `IC IB = 20 µA`.
    let words = first
        .char_indices()
        .filter(|(at, character)| {
            !character.is_whitespace()
                && first[..*at]
                    .chars()
                    .next_back()
                    .is_none_or(char::is_whitespace)
        })
        .map(|(at, _)| at);
    let mut name = first;
    for at in words {
        let rest = &first[at..];
        let condition = match rest.split_once('=') {
            Some((before, _)) => !before.trim().contains(char::is_whitespace),
            None => rest.starts_with(|character: char| {
                character.is_ascii_digit() || matches!(character, '-' | '+' | '\u{2212}')
            }),
        };
        if condition && let Some(stated) = Stated::read(rest) {
            heading.stated.insert(0, stated);
            name = &first[..at];
            break;
        }
    }
    let (name, unit) = name_and_unit(name.trim());
    if !unit.is_empty() {
        unit.clone_into(&mut heading.unit);
    }
    let name = name.trim_matches('|');
    let unsigned = name.trim_start_matches(['-', '\u{2212}', '\u{2013}']);
    heading.negative = unsigned.len() < name.len() && !unsigned.is_empty();
    unsigned
        .trim()
        .trim_matches('|')
        .clone_into(&mut heading.name);
    heading
}

/// `text` before and after the "at" or "@" that starts its conditions.
fn split_at(text: &str) -> (&str, &str) {
    let lower = text.to_ascii_lowercase();
    [" at ", "@", " for "]
        .into_iter()
        .filter_map(|word| Some((lower.find(word)?, word.len())))
        .min()
        .map_or((text, ""), |(at, length)| {
            (&text[..at], &text[at + length..])
        })
}

/// The conditions `text` lists, apart.
fn conditions(text: &str) -> impl Iterator<Item = &str> {
    text.split([',', ';'])
        .flat_map(|part| part.split(" and "))
        .map(str::trim)
        .filter(|part| !part.is_empty())
}

/// `text` as a name and the unit after it: in brackets, after a slash, or
/// the last word.
fn name_and_unit(text: &str) -> (&str, &str) {
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(inner) = text.strip_suffix(close)
            && let Some(at) = inner.rfind(open)
        {
            let unit = inner[at + 1..].trim();
            if unit.is_empty() || is_unit(unit) {
                return (text[..at].trim(), if unit.is_empty() { "-" } else { unit });
            }
        }
    }
    for separator in ['/', ' '] {
        if let Some((name, unit)) = text.rsplit_once(separator)
            && !name.trim().is_empty()
            && is_unit(unit)
        {
            return (name.trim(), unit.trim());
        }
    }
    (text, "")
}

/// A name with nothing in it but what tells it from others: `I_{C}` and
/// `Ic` are `IC`.
fn letters(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_uppercase)
        .collect()
}

/// Whether `name` says nothing of what the column holds: none at all, or
/// what a digitizer calls its axes.
pub(super) fn is_opaque(name: &str) -> bool {
    let name = letters(name);
    let word = name.trim_end_matches(|character: char| character.is_ascii_digit());
    matches!(
        word,
        "" | "X"
            | "Y"
            | "DATA"
            | "DATASET"
            | "DEFAULTDATASET"
            | "CURVE"
            | "SERIES"
            | "TRACE"
            | "VALUE"
            | "COLUMN"
            | "POINT"
            | "POINTS"
            | "V"
            | "I"
    )
}

/// Whether `name` is what a digitizer calls an X axis.
pub(super) fn is_x_axis(name: &str) -> bool {
    let name = letters(name);
    name.trim_end_matches(|character: char| character.is_ascii_digit()) == "X"
}

/// Whether `name` names `quantity`, among the ways datasheets write it.
pub(super) fn names(name: &str, quantity: PlottedQuantity, device: CurveDevice) -> bool {
    let name = name.trim();
    if name == quantity.name {
        return true;
    }
    let spelled = letters(name);
    // A time is written t and a temperature T.
    if spelled == "T" {
        return false;
    }
    if spelled == letters(quantity.name) || written_as(quantity.name).contains(&spelled.as_str()) {
        return true;
    }
    // A p-type device's voltages are printed from its source or emitter too.
    device.mirrors(quantity.unit)
        && matches!(
            (quantity.name, spelled.as_str()),
            ("VCE", "VEC") | ("VBE", "VEB") | ("VCB", "VBC") | ("VGS", "VSG") | ("VDS", "VSD")
        )
}

/// What else datasheets and instruments write for `quantity`.
fn written_as(quantity: &str) -> &'static [&'static str] {
    match quantity {
        "VF" => &["VD", "VAK", "FORWARDVOLTAGE"],
        "IF" => &["ID", "IAK", "FORWARDCURRENT"],
        "VR" => &["REVERSEVOLTAGE"],
        "IR" => &["REVERSECURRENT", "LEAKAGECURRENT"],
        "CJ" => &[
            "C",
            "CD",
            "CT",
            "CAPACITANCE",
            "DIODECAPACITANCE",
            "JUNCTIONCAPACITANCE",
            "TOTALCAPACITANCE",
        ],
        "t" => &["TIME"],
        "T" => &[
            "TJ",
            "TA",
            "TC",
            "TAMB",
            "TEMP",
            "TEMPERATURE",
            "JUNCTIONTEMPERATURE",
            "AMBIENTTEMPERATURE",
            "CASETEMPERATURE",
        ],
        "VCE" => &["COLLECTOREMITTERVOLTAGE"],
        "VBE" => &["BASEEMITTERVOLTAGE"],
        "VCB" => &["COLLECTORBASEVOLTAGE"],
        "IC" => &["COLLECTORCURRENT"],
        "IB" => &["BASECURRENT"],
        "hFE" => &[
            "BETA",
            "\u{392}",
            "BF",
            "GAIN",
            "CURRENTGAIN",
            "DCCURRENTGAIN",
        ],
        "VGS" => &["GATESOURCEVOLTAGE", "GATETOSOURCEVOLTAGE"],
        "VDS" => &["DRAINSOURCEVOLTAGE", "DRAINTOSOURCEVOLTAGE"],
        "ID" => &["IDS", "DRAINCURRENT"],
        "RDS(on)" => &[
            "RON",
            "RDS",
            "ONRESISTANCE",
            "DRAINSOURCEONRESISTANCE",
            "DRAINTOSOURCEONRESISTANCE",
        ],
        "Ciss" => &["INPUTCAPACITANCE"],
        "Coss" => &["OUTPUTCAPACITANCE"],
        "Crss" => &["REVERSETRANSFERCAPACITANCE"],
        "QG" => &["Q", "GATECHARGE", "TOTALGATECHARGE"],
        "f" => &["FREQ", "FREQUENCY"],
        "Gain" => &["AOL", "AVOL", "AVD", "MAG", "MAGNITUDE", "OPENLOOPGAIN"],
        "VOUT" => &["VO", "OUT", "OUTPUTVOLTAGE"],
        "IOUT" => &["IO", "IL", "OUTPUTCURRENT", "LOADCURRENT"],
        "Output high" => &["VOH"],
        "Output low" => &["VOL"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_simulation::model_curves::Polarity;

    const NPN: CurveDevice = CurveDevice::Bipolar(Polarity::N);

    #[test]
    fn a_heading_is_taken_apart_however_it_is_written() {
        let said = |text: &str| {
            let heading = read(text);
            (heading.name, heading.negative, heading.unit)
        };
        let is = |name: &str, unit: &str| (name.to_owned(), false, unit.to_owned());
        assert_eq!(said("IC (mA)"), is("IC", "mA"));
        assert_eq!(said("I_C/mA"), is("I_C", "mA"));
        assert_eq!(said("Collector current, mA"), is("Collector current", "mA"));
        assert_eq!(said("Id [A]"), is("Id", "A"));
        assert_eq!(said("RDS(on) (mOhm)"), is("RDS(on)", "mOhm"));
        assert_eq!(said("RDS(on)"), is("RDS(on)", ""));
        assert_eq!(said("hFE"), is("hFE", ""));
        assert_eq!(
            said("\u{2212}IC (mA)"),
            ("IC".to_owned(), true, "mA".to_owned())
        );
    }

    #[test]
    fn the_conditions_of_a_heading_are_read_with_their_units() {
        let stated = |text: &str, unit: &str| {
            let heading = read(text);
            let [stated] = &heading.stated[..] else {
                panic!("{text:?}: {heading:?}");
            };
            (heading.name, stated.name.clone(), stated.value_in(unit))
        };
        let is = |name: &str, of: &str, value: f64| (name.to_owned(), of.to_owned(), Some(value));
        assert_eq!(
            stated("IC (mA) at IB = 20 \u{b5}A", "A"),
            is("IC", "IB", 20.0e-6)
        );
        assert_eq!(stated("IC IB=20u", "A"), is("IC", "IB", 20.0e-6));
        assert_eq!(stated("40 uA", "A"), is("", "", 40.0e-6));
        assert_eq!(stated("hFE at 125 \u{b0}C", "°C"), is("hFE", "", 125.0));
        assert_eq!(stated("hFE @-55C", "°C"), is("hFE", "", -55.0));
        assert_eq!(stated("hFE, TA = 25 degC", "°C"), is("hFE", "TA", 25.0));
        let both = read("hFE at VCE = 1 V and 25 \u{b0}C").stated;
        assert_eq!(both.len(), 2);
        assert!(both[1].is_temperature(NPN));
        assert_eq!(both[0].value_in("V"), Some(1.0));
    }

    #[test]
    fn a_unit_is_read_in_the_spellings_datasheets_print() {
        for (text, unit, given) in [
            ("MA", "A", "mA"),
            ("uA", "A", "µA"),
            ("\u{3bc}A", "A", "µA"),
            ("mOhm", "Ω", "mΩ"),
            ("MOhm", "Ω", "MΩ"),
            ("PF", "F", "pF"),
            ("nC", "C", "nC"),
            ("C", "°C", "°C"),
            ("deg C", "°C", "°C"),
            ("deg", "°", "°"),
            ("MHZ", "Hz", "MHz"),
            ("db", "dB", "dB"),
        ] {
            assert_eq!(read_unit(text, unit), Some(given), "{text}");
        }
        assert_eq!(read_unit("mV", "A"), None);
        assert_eq!(read_unit("mA", ""), None);
    }

    #[test]
    fn a_quantity_is_known_by_what_datasheets_call_it() {
        let quantity = |name: &'static str, unit: &'static str| PlottedQuantity { name, unit };
        assert!(names("Beta", quantity("hFE", ""), NPN));
        assert!(names("I_{C}", quantity("IC", "A"), NPN));
        assert!(names("rds(on)", quantity("RDS(on)", "Ω"), NPN));
        assert!(!names("T", quantity("t", "s"), NPN));
        assert!(names("t", quantity("t", "s"), NPN));
        assert!(names("Tj", TEMPERATURE, NPN));
        assert!(!names("VEC", quantity("VCE", "V"), NPN));
        let pnp = CurveDevice::Bipolar(Polarity::P);
        assert!(names("VEC", quantity("VCE", "V"), pnp));
        assert!(is_opaque("Y2") && is_x_axis("x") && !is_opaque("fT"));
    }
}

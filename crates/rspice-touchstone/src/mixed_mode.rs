//! Mixed-mode data, converted to single-ended ports.
//!
//! A differential port D i,j and its common mode C i,j are formed from
//! single-ended ports i and j, j being the reference (Touchstone 2.0,
//! "Introduction to Mixed-Mode Concepts"): `V_D = V_i − V_j`,
//! `I_D = (I_i − I_j)/2`, `V_C = (V_i + V_j)/2`, `I_C = I_i + I_j`, with the
//! differential reference twice and the common reference half the ports'
//! common single-ended reference, which makes the waves
//! `a_D = (a_i − a_j)/√2` and `a_C = (a_i + a_j)/√2`.
//!
//! With the orthogonal T whose rows map single-ended waves to the file's
//! order (`a_mm = T·a`), `S = Tᵗ·S_mm·T` (Appendix A, (S5)). For voltages
//! and currents, `V_mm = Tv·V` and `I_mm = Ti·I` with `Ti = Tv⁻ᵗ`, so
//! `Y = Tvᵗ·Y_mm·Tv` and `Z = Tiᵗ·Z_mm·Ti`.

use crate::{Complex64, Error, ParameterKind};

/// What one entry of `[Mixed-Mode Order]` describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    SingleEnded,
    Differential,
    Common,
}

/// One descriptor: `S3`, `D1,2` or `C1,2`. Ports count from one; for a pair
/// the second is the reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeDescriptor {
    pub mode: Mode,
    pub port: usize,
    pub reference_port: Option<usize>,
}

pub(crate) fn parse_descriptor(token: &str, line: usize) -> Result<ModeDescriptor, Error> {
    let refuse = || -> Error {
        format!("Touchstone line {line}: '{token}' is not a mixed-mode descriptor (S<port>, D<port>,<port> or C<port>,<port>)").into()
    };
    let mut chars = token.chars();
    let letter = chars.next().ok_or_else(refuse)?.to_ascii_uppercase();
    let rest = chars.as_str();
    let port = |text: &str| -> Result<usize, Error> {
        match text.parse::<usize>() {
            Ok(port) if port > 0 && text.bytes().all(|b| b.is_ascii_digit()) => Ok(port),
            _ => Err(refuse()),
        }
    };
    match letter {
        'S' => Ok(ModeDescriptor {
            mode: Mode::SingleEnded,
            port: port(rest)?,
            reference_port: None,
        }),
        'D' | 'C' => {
            let (first, second) = rest.split_once(',').ok_or_else(refuse)?;
            let (first, second) = (port(first)?, port(second)?);
            if first == second {
                return Err(refuse());
            }
            Ok(ModeDescriptor {
                mode: if letter == 'D' {
                    Mode::Differential
                } else {
                    Mode::Common
                },
                port: first,
                reference_port: Some(second),
            })
        }
        _ => Err(refuse()),
    }
}

/// The rules of `[Mixed-Mode Order]` (Touchstone 2.0): one descriptor per
/// port; every port in one single-ended or two mixed-mode descriptors; a D
/// for every C on the same pair and the reverse; and, for S data, one
/// reference value for both ports of a pair.
pub(crate) fn validate(
    descriptors: &[ModeDescriptor],
    ports: usize,
    references: &[f64],
    kind: ParameterKind,
) -> Result<(), Error> {
    if descriptors.len() != ports {
        return Err(format!(
            "[Mixed-Mode Order] lists {} descriptors for {ports} ports",
            descriptors.len()
        )
        .into());
    }
    let mut single = vec![0usize; ports + 1];
    let mut paired = vec![0usize; ports + 1];
    for descriptor in descriptors {
        let members = [Some(descriptor.port), descriptor.reference_port];
        for port in members.into_iter().flatten() {
            if port > ports {
                return Err(format!(
                    "[Mixed-Mode Order] names port {port}, but the file has {ports} ports"
                )
                .into());
            }
            match descriptor.mode {
                Mode::SingleEnded => single[port] += 1,
                Mode::Differential | Mode::Common => paired[port] += 1,
            }
        }
        if descriptor.mode != Mode::SingleEnded {
            let partner = if descriptor.mode == Mode::Differential {
                Mode::Common
            } else {
                Mode::Differential
            };
            let matched = descriptors.iter().any(|other| {
                other.mode == partner
                    && other.port == descriptor.port
                    && other.reference_port == descriptor.reference_port
            });
            if !matched {
                return Err(format!(
                    "[Mixed-Mode Order] has a {} descriptor for ports {},{} without its {} partner",
                    if descriptor.mode == Mode::Differential {
                        "differential"
                    } else {
                        "common-mode"
                    },
                    descriptor.port,
                    descriptor.reference_port.unwrap_or(0),
                    if partner == Mode::Differential {
                        "differential"
                    } else {
                        "common-mode"
                    },
                )
                .into());
            }
            let (i, j) = (descriptor.port, descriptor.reference_port.unwrap_or(0));
            if kind == ParameterKind::S && references[i - 1] != references[j - 1] {
                return Err(format!(
                    "ports {i} and {j} form a mixed-mode pair, so they need one reference resistance, not {} and {} ohms",
                    references[i - 1],
                    references[j - 1]
                )
                .into());
            }
        }
    }
    for port in 1..=ports {
        let valid =
            (single[port] == 1 && paired[port] == 0) || (single[port] == 0 && paired[port] == 2);
        if !valid {
            return Err(format!(
                "[Mixed-Mode Order] must name port {port} once as single-ended or in one differential and common-mode pair"
            )
            .into());
        }
    }
    Ok(())
}

/// The rows mapping single-ended quantities to the file's order: waves
/// (`T`), voltages (`Tv`) and currents (`Ti`).
fn transform(descriptors: &[ModeDescriptor], which: Quantity) -> Vec<f64> {
    let n = descriptors.len();
    let mut t = vec![0.0; n * n];
    let half_root = std::f64::consts::FRAC_1_SQRT_2;
    for (row, descriptor) in descriptors.iter().enumerate() {
        let i = descriptor.port - 1;
        match (descriptor.mode, descriptor.reference_port) {
            (Mode::SingleEnded, _) | (_, None) => t[row * n + i] = 1.0,
            (mode, Some(reference)) => {
                let j = reference - 1;
                let (first, second) = match (mode, which) {
                    (Mode::Differential, Quantity::Wave) => (half_root, -half_root),
                    (Mode::Common, Quantity::Wave) => (half_root, half_root),
                    (Mode::Differential, Quantity::Voltage) => (1.0, -1.0),
                    (Mode::Common, Quantity::Voltage) => (0.5, 0.5),
                    (Mode::Differential, Quantity::Current) => (0.5, -0.5),
                    (Mode::Common, Quantity::Current) => (1.0, 1.0),
                    (Mode::SingleEnded, _) => unreachable!("handled above"),
                };
                t[row * n + i] = first;
                t[row * n + j] = second;
            }
        }
    }
    t
}

#[derive(Clone, Copy)]
enum Quantity {
    Wave,
    Voltage,
    Current,
}

/// `Lᵗ·M·L` for a real L.
fn congruence(l: &[f64], m: &[Complex64], n: usize) -> Vec<Complex64> {
    let mut temp = vec![Complex64::new(0.0, 0.0); n * n];
    for row in 0..n {
        for column in 0..n {
            let mut sum = Complex64::new(0.0, 0.0);
            for k in 0..n {
                sum += m[row * n + k] * l[k * n + column];
            }
            temp[row * n + column] = sum;
        }
    }
    let mut out = vec![Complex64::new(0.0, 0.0); n * n];
    for row in 0..n {
        for column in 0..n {
            let mut sum = Complex64::new(0.0, 0.0);
            for k in 0..n {
                sum += l[k * n + row] * temp[k * n + column];
            }
            out[row * n + column] = sum;
        }
    }
    out
}

/// The single-ended matrix of a mixed-mode one of `kind` (S, Y or Z).
pub(crate) fn to_single_ended(
    kind: ParameterKind,
    descriptors: &[ModeDescriptor],
    matrix: &[Complex64],
) -> Vec<Complex64> {
    let n = descriptors.len();
    let quantity = match kind {
        ParameterKind::Y => Quantity::Voltage,
        ParameterKind::Z => Quantity::Current,
        _ => Quantity::Wave,
    };
    congruence(&transform(descriptors, quantity), matrix, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(re: f64) -> Complex64 {
        Complex64::new(re, 0.0)
    }

    /// Two single-ended 50 Ω resistors to ground, R1 on port 1 and R2 on
    /// port 2, written mixed-mode both ways and read back single-ended.
    #[test]
    fn a_pair_of_loads_reads_back_single_ended() {
        let (r1, r2, r0) = (30.0_f64, 80.0_f64, 50.0_f64);
        let g1 = (r1 - r0) / (r1 + r0);
        let g2 = (r2 - r0) / (r2 + r0);
        // S_mm = T·S·Tᵗ with T rows D=(1,−1)/√2, C=(1,1)/√2.
        let dd = (g1 + g2) / 2.0;
        let dc = (g1 - g2) / 2.0;
        let order = [
            ModeDescriptor {
                mode: Mode::Differential,
                port: 1,
                reference_port: Some(2),
            },
            ModeDescriptor {
                mode: Mode::Common,
                port: 1,
                reference_port: Some(2),
            },
        ];
        let s = to_single_ended(ParameterKind::S, &order, &[c(dd), c(dc), c(dc), c(dd)]);
        for (got, want) in s.iter().zip([g1, 0.0, 0.0, g2]) {
            assert!((got - c(want)).norm() < 1e-12, "{s:?}");
        }
        // Z: V_D = V1 − V2, I_D = (I1 − I2)/2 ... Z_std = diag(r1, r2).
        // Z_mm = Tv·Z·Ti⁻¹ = Tv·Z·Tvᵗ.
        let zdd = r1 + r2;
        let zdc = (r1 - r2) / 2.0;
        let zcc = (r1 + r2) / 4.0;
        let z = to_single_ended(ParameterKind::Z, &order, &[c(zdd), c(zdc), c(zdc), c(zcc)]);
        for (got, want) in z.iter().zip([r1, 0.0, 0.0, r2]) {
            assert!((got - c(want)).norm() < 1e-12, "{z:?}");
        }
    }

    #[test]
    fn descriptors_follow_the_rules() {
        let parse = |t: &str| parse_descriptor(t, 1);
        assert!(parse("D1,2").is_ok());
        assert!(parse("s3").is_ok());
        for bad in ["D", "1", "D1", "D1,1", "X1", "S0", "D1,,2"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let order = |tokens: &[&str]| tokens.iter().map(|t| parse(t).unwrap()).collect::<Vec<_>>();
        let check = |tokens: &[&str], references: &[f64]| {
            validate(&order(tokens), tokens.len(), references, ParameterKind::S)
        };
        assert!(check(&["D1,2", "C1,2", "S3"], &[50.0; 3]).is_ok());
        // A differential port without its common mode.
        assert!(check(&["D1,2", "S3", "S2"], &[50.0; 3]).is_err());
        // Port 2 in a pair and single-ended as well.
        assert!(check(&["D1,2", "C1,2", "S2"], &[50.0; 3]).is_err());
        // A pair needs one reference resistance.
        let error = check(&["D1,2", "C1,2"], &[50.0, 75.0]).unwrap_err();
        assert!(
            error.to_string().contains("one reference resistance"),
            "{error}"
        );
    }
}

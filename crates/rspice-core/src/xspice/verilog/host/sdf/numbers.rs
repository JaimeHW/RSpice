//! Select and scale SDF delays in decimal before rounding to the design clock.
//! A half-tick must not move to the previous tick through an intermediate f64.

#[derive(Clone, Copy, Debug)]
struct Decimal {
    units: i128,
    exponent: i32,
}

impl Decimal {
    fn parse(text: &str) -> Result<Self, String> {
        let invalid = || format!("invalid or out-of-range SDF number '{text}'");
        let (value, power) = match text.split_once(['e', 'E']) {
            Some((value, exponent)) => (value, exponent.parse::<i32>().map_err(|_| invalid())?),
            None => (text, 0),
        };
        let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let mut units = 0_i128;
        if whole.is_empty() && fraction.is_empty() {
            return Err(invalid());
        }
        for digit in whole.bytes().chain(fraction.bytes()) {
            if !digit.is_ascii_digit() {
                return Err(invalid());
            }
            units = units
                .checked_mul(10)
                .and_then(|n| n.checked_add(i128::from(digit - b'0')))
                .ok_or_else(invalid)?;
        }
        Ok(Self {
            units: if value.starts_with('-') {
                -units
            } else {
                units
            },
            exponent: power
                .checked_sub(i32::try_from(fraction.len()).map_err(|_| invalid())?)
                .ok_or_else(invalid)?,
        })
    }

    fn ticks(self, factor: Self, shift: i32) -> Result<i64, String> {
        let overflow = || "SDF delay exceeds the supported tick range".to_owned();
        let raw = self.units.checked_mul(factor.units).ok_or_else(overflow)?;
        if raw == 0 {
            return Ok(0);
        }
        let power = self
            .exponent
            .checked_add(factor.exponent)
            .and_then(|p| p.checked_add(shift))
            .ok_or_else(overflow)?;
        let ticks = if power >= 0 {
            raw.checked_mul(10_i128.checked_pow(power as u32).ok_or_else(overflow)?)
                .ok_or_else(overflow)?
        } else if let Some(divisor) = 10_i128.checked_pow(power.unsigned_abs()) {
            let halfway = (raw % divisor).abs() >= divisor / 2;
            raw / divisor + if halfway { raw.signum() } else { 0 }
        } else {
            0
        };
        i64::try_from(ticks).map_err(|_| overflow())
    }
}

/// Positions in min:typ:max are 0, 1 and 2. With FROM_MTM each corner uses
/// its own value. Other scale types use one value and the selected factor.
#[derive(Clone, Copy, Debug)]
pub(super) struct Selection {
    source: usize,
    factor: Decimal,
    precision: i8,
}

impl Selection {
    pub(super) fn new(
        precision: i8,
        default: usize,
        mtm: &str,
        factors: &str,
        from: &str,
    ) -> Result<Self, String> {
        let corner = match mtm.to_ascii_uppercase().as_str() {
            "MINIMUM" => 0,
            "TYPICAL" => 1,
            "MAXIMUM" => 2,
            "" | "TOOL_CONTROL" if default < 3 => default,
            _ => return Err(format!("invalid SDF MTM_SPEC '{mtm}'")),
        };
        let source = match from.to_ascii_uppercase().as_str() {
            "" | "FROM_MTM" => corner,
            "FROM_MINIMUM" => 0,
            "FROM_TYPICAL" => 1,
            "FROM_MAXIMUM" => 2,
            _ => return Err(format!("invalid SDF SCALE_TYPE '{from}'")),
        };
        let factors = if factors.is_empty() { "1:1:1" } else { factors };
        let [Some(a), Some(b), Some(c)] = triple(factors)? else {
            return Err(format!("incomplete SDF SCALE_FACTORS '{factors}'"));
        };
        if [a, b, c].iter().any(|f| f.units < 0) {
            return Err(format!("negative SDF SCALE_FACTORS '{factors}'"));
        }
        Ok(Self {
            source,
            factor: [a, b, c][corner],
            precision,
        })
    }

    pub(super) fn delay(self, value: &str, timescale: i8) -> Result<Option<i64>, String> {
        let selected = if value.contains(':') {
            triple(value)?[self.source]
        } else {
            Some(Decimal::parse(value)?)
        };
        selected
            .map(|v| {
                v.ticks(
                    self.factor,
                    i32::from(timescale) - i32::from(self.precision),
                )
            })
            .transpose()
    }
}

fn triple(text: &str) -> Result<[Option<Decimal>; 3], String> {
    let invalid = || format!("invalid SDF min:typ:max triple '{text}'");
    let mut values = [None; 3];
    let mut parts = text.split(':');
    for slot in &mut values {
        let part = parts.next().ok_or_else(invalid)?;
        if !part.is_empty() {
            *slot = Some(Decimal::parse(part)?);
        }
    }
    if parts.next().is_some() || values.iter().all(Option::is_none) {
        return Err(invalid());
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_scaling_rounds_once_and_preserves_missing_corners() {
        let normal = Selection::new(-12, 1, "", "", "").unwrap();
        assert_eq!(normal.delay(":0.5005:1", -9).unwrap(), Some(501));
        assert_eq!(normal.delay("-0.0005", -9).unwrap(), Some(-1));
        assert_eq!(normal.delay("1::3", -9).unwrap(), None);
        assert_eq!(
            normal.delay("9007199254740993", -12).unwrap(),
            Some(9007199254740993)
        );
        let scaled = Selection::new(-12, 0, "MAXIMUM", "0.5:1:1.5", "FROM_TYPICAL").unwrap();
        assert_eq!(scaled.delay("1:1.001:3", -9).unwrap(), Some(1502));
        for value in [
            "1:2",
            "::",
            "1.2.3",
            "1e+90",
            "NaN",
            "1:no:3",
            "9223372036854775808",
        ] {
            assert!(normal.delay(value, -12).is_err(), "{value}");
        }
    }
}

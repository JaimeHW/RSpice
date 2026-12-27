//! Measured and reported numbers that need not be finite: the level in decibels of a node with
//! no signal, a ratio with nothing below the line. JSON has no such numbers, so each is written
//! as the word for it.

use serde::de::{Unexpected, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const INFINITE: &str = "infinite";
const MINUS_INFINITE: &str = "minus infinite";
const UNDEFINED: &str = "undefined";

struct Extended(f64);

impl Serialize for Extended {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            value if value.is_finite() => serializer.serialize_f64(value),
            value if value.is_nan() => serializer.serialize_str(UNDEFINED),
            value if value > 0.0 => serializer.serialize_str(INFINITE),
            _ => serializer.serialize_str(MINUS_INFINITE),
        }
    }
}

impl<'de> Deserialize<'de> for Extended {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Number;
        impl Visitor<'_> for Number {
            type Value = Extended;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(
                    formatter,
                    "a number, \"{INFINITE}\", \"{MINUS_INFINITE}\" or \"{UNDEFINED}\""
                )
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Extended, E> {
                Ok(Extended(value))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Extended, E> {
                Ok(Extended(value as f64))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Extended, E> {
                Ok(Extended(value as f64))
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Extended, E> {
                match value {
                    INFINITE => Ok(Extended(f64::INFINITY)),
                    MINUS_INFINITE => Ok(Extended(f64::NEG_INFINITY)),
                    UNDEFINED => Ok(Extended(f64::NAN)),
                    other => Err(E::invalid_value(Unexpected::Str(other), &self)),
                }
            }
        }
        deserializer.deserialize_any(Number)
    }
}

pub fn serialize<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    Extended(*value).serialize(serializer)
}

pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    Extended::deserialize(deserializer).map(|value| value.0)
}

/// The same for a number that may be absent.
pub mod option {
    use super::{Deserialize, Deserializer, Extended, Serialize, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
        value.map(Extended).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<f64>, D::Error> {
        Option::<Extended>::deserialize(deserializer).map(|value| value.map(|value| value.0))
    }
}

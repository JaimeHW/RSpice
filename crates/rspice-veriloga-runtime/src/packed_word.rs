//! Declaration metadata for a packed word or a fixed record. A member is a view of the
//! original vector, never a second waveform. Offsets count from the LSB.

use std::collections::HashSet;

/// An index names a table in the containing layout. Two enum fields of
/// the same type share the table, including its X/Z encodings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PackedKind {
    Bits,
    Struct,
    Union,
    Enumeration(u32),
    /// An unpacked record is nominal. The number identifies the original
    /// declaration in the expanded compilation unit. Storage offsets are
    /// private to the runtime, not SystemVerilog bit-select indices.
    Record(u32),
    /// One IEEE 754 binary64 field. Only valid inside a fixed record.
    Real,
    /// A record field that cannot retain X or Z.
    TwoState,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct PackedLabel {
    pub name: String,
    /// Exactly the declared number of bits, MSB first.
    pub bits: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct PackedField {
    /// An earlier entry in `fields`, or the enclosing word itself.
    pub parent: Option<u32>,
    pub name: String,
    pub offset: u32,
    /// Left and right indices as written. No range denotes a scalar.
    pub range: Option<(i64, i64)>,
    pub signed: bool,
    pub kind: PackedKind,
}

impl PackedField {
    pub fn width(&self) -> Option<u32> {
        if self.kind == PackedKind::Real {
            return (self.range.is_none() && !self.signed).then_some(64);
        }
        let (left, right) = self.range.unwrap_or((0, 0));
        u32::try_from(left.abs_diff(right)).ok()?.checked_add(1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct PackedWordLayout {
    pub kind: PackedKind,
    /// In declaration order, a parent before any of its members.
    pub fields: Vec<PackedField>,
    pub enumerations: Vec<Vec<PackedLabel>>,
}

impl PackedWordLayout {
    /// Check positions, exact struct coverage, union overlay and enum
    /// encodings before accepting an external declaration. A flat walk
    /// also bounds the stack for untrusted nesting.
    pub fn validate(&self, width: u32) -> Result<(), &'static str> {
        let record = matches!(self.kind, PackedKind::Record(_));
        if width == 0
            || matches!(
                self.kind,
                PackedKind::Bits | PackedKind::Real | PackedKind::TwoState
            )
        {
            return Err("a typed word needs an aggregate or enum");
        }
        let mut widths = vec![None; self.enumerations.len()];
        let mut check = |kind: PackedKind, bits: u32| {
            if let PackedKind::Enumeration(i) = kind {
                let slot = widths.get_mut(i as usize).ok_or("unknown enum table")?;
                if slot.replace(bits).is_some_and(|previous| previous != bits) {
                    return Err("inconsistent enum widths");
                }
            }
            Ok(())
        };
        check(self.kind, width)?;
        let mut names = HashSet::new();
        let mut remaining = Vec::with_capacity(self.fields.len() + 1);
        remaining.push((self.kind, 0u32, width, width));
        for field in &self.fields {
            if field.name.is_empty() || !names.insert((field.parent, &field.name)) {
                return Err("empty or duplicate member name");
            }
            let index = field.parent.map_or(0, |i| (i as usize).saturating_add(1));
            let (parent, start, parent_width, left) =
                remaining.get_mut(index).ok_or("invalid parent field")?;
            let bits = field.width().ok_or("invalid field width")?;
            if record {
                if field.parent.is_some()
                    || !matches!(
                        field.kind,
                        PackedKind::Bits | PackedKind::TwoState | PackedKind::Real
                    )
                {
                    return Err("a fixed record requires flat scalar or vector members");
                }
            } else if matches!(
                field.kind,
                PackedKind::Real | PackedKind::TwoState | PackedKind::Record(_)
            ) {
                return Err("a record member cannot be packed");
            }
            match parent {
                PackedKind::Struct | PackedKind::Record(_) => {
                    *left = left
                        .checked_sub(bits)
                        .ok_or("members exceed struct width")?;
                    if Some(field.offset) != start.checked_add(*left) {
                        return Err("incorrect struct member position");
                    }
                }
                PackedKind::Union if field.offset == *start && *parent_width == bits => {
                    *left = 0;
                }
                _ => return Err("invalid packed member"),
            }
            check(field.kind, bits)?;
            remaining.push((field.kind, field.offset, bits, bits));
        }
        if remaining.iter().any(|(kind, _, _, left)| {
            matches!(
                kind,
                PackedKind::Struct | PackedKind::Union | PackedKind::Record(_)
            ) && *left != 0
        }) {
            return Err("incomplete packed aggregate");
        }
        for (labels, width) in self.enumerations.iter().zip(widths) {
            let width = width.ok_or("unused enum table")? as usize;
            let mut names = HashSet::new();
            let mut codes = HashSet::new();
            if labels.is_empty()
                || labels.iter().any(|label| {
                    label.name.is_empty()
                        || !names.insert(&label.name)
                        || !codes.insert(&label.bits)
                        || label.bits.len() != width
                        || !label
                            .bits
                            .bytes()
                            .all(|b| matches!(b, b'0' | b'1' | b'x' | b'z'))
                })
            {
                return Err("invalid enum table");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;

    #[test]
    fn real_fields_are_only_valid_in_whole_fixed_records() {
        let mut word = PackedWordLayout {
            kind: PackedKind::Record(7),
            fields: vec![
                PackedField {
                    name: "voltage".into(),
                    parent: None,
                    offset: 1,
                    kind: PackedKind::Real,
                    range: None,
                    signed: false,
                },
                PackedField {
                    name: "valid".into(),
                    parent: None,
                    offset: 0,
                    kind: PackedKind::TwoState,
                    range: None,
                    signed: false,
                },
            ],
            enumerations: vec![],
        };
        assert_eq!(word.fields[0].width(), Some(64));
        assert!(word.validate(65).is_ok());
        assert!(word.validate(64).is_err());
        word.fields[0].range = Some((63, 0));
        assert!(word.validate(65).is_err());
        word.fields[0].range = None;
        word.fields[1].offset = 1;
        assert!(word.validate(65).is_err());
        word.fields[1].offset = 0;
        word.kind = PackedKind::Struct;
        assert!(word.validate(65).is_err());
    }
}

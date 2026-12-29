//! Declaration order can differ from numeric order. Compact consecutive
//! encodings need only a range. Sparse and four-state enums keep a sorted
//! index into declaration order, so a lookup never scans the list.
use super::{FourStateBit, FourStateValue};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnumTable {
    width: u32,
    two_state: bool,
    values: Encodings,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum Encodings {
    Consecutive {
        first: u64,
        count: u32,
    },
    Explicit {
        entries: Box<[FourStateValue]>,
        order: Box<[u32]>,
    },
}

fn compare(a: &FourStateValue, b: &FourStateValue) -> std::cmp::Ordering {
    a.aval().cmp(b.aval()).then_with(|| a.bval().cmp(b.bval()))
}

impl EnumTable {
    pub(crate) fn new(entries: Box<[FourStateValue]>, two_state: bool) -> Option<Self> {
        let width = entries.first()?.width();
        let count = u32::try_from(entries.len()).ok()?;
        let values = if let Some(first) = entries[0].to_u64()
            && first.checked_add(u64::from(count - 1)).is_some()
            && entries
                .iter()
                .enumerate()
                .all(|(i, e)| e.to_u64() == Some(first + i as u64))
        {
            Encodings::Consecutive { first, count }
        } else {
            let mut order = (0..count).collect::<Vec<_>>();
            order.sort_unstable_by(|&a, &b| compare(&entries[a as usize], &entries[b as usize]));
            Encodings::Explicit {
                entries,
                order: order.into_boxed_slice(),
            }
        };
        Some(Self {
            width,
            two_state,
            values,
        })
    }

    pub(crate) fn valid(&self, width: u32) -> bool {
        if width == 0 || self.width != width || width > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH {
            return false;
        }
        match &self.values {
            Encodings::Consecutive { first, count } => {
                width <= 64
                    && *count > 0
                    && first
                        .checked_add(u64::from(*count - 1))
                        .is_some_and(|last| width == 64 || last < 1_u64 << width)
            }
            Encodings::Explicit { entries, order } => {
                !entries.is_empty()
                    && u32::try_from(entries.len()).is_ok()
                    && entries.len() == order.len()
                    && entries
                        .iter()
                        .all(|e| e.width() == width && (!self.two_state || !e.has_unknown()))
                    && order.iter().all(|&i| (i as usize) < entries.len())
                    && order.windows(2).all(|pair| {
                        compare(&entries[pair[0] as usize], &entries[pair[1] as usize]).is_lt()
                    })
            }
        }
    }

    pub(crate) fn step(
        &self,
        value: &FourStateValue,
        count: u32,
        previous: bool,
    ) -> FourStateValue {
        let advance = |i: u64, n: u64| {
            // The usual single step needs no division.
            let count = u64::from(count);
            let delta = if count < n { count } else { count % n };
            let next = if previous { i + n - delta } else { i + delta };
            if next < n { next } else { next - n }
        };
        match &self.values {
            Encodings::Consecutive { first, count } => {
                if let Some(i) = value.to_u64().and_then(|v| v.checked_sub(*first))
                    && i < u64::from(*count)
                {
                    return FourStateValue::from_u64(
                        self.width,
                        first + advance(i, u64::from(*count)),
                    );
                }
            }
            Encodings::Explicit { entries, order } => {
                if let Ok(i) = order.binary_search_by(|&pos| compare(&entries[pos as usize], value))
                {
                    let pos = advance(u64::from(order[i]), entries.len() as u64);
                    return entries[pos as usize].clone();
                }
            }
        }
        let initial = if self.two_state {
            FourStateBit::Zero
        } else {
            FourStateBit::Unknown
        };
        FourStateValue::splat(self.width, initial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_malformed_tables_before_runtime_lookup() {
        let bit = |i| FourStateValue::from_u64(2, i);
        let mut table = EnumTable::new(Box::new([bit(2), bit(3)]), false).unwrap();
        assert!(table.valid(2));
        assert!(!table.valid(3));
        for (first, count) in [(0, 0), (3, 2), (u64::MAX, 2)] {
            table.values = Encodings::Consecutive { first, count };
            assert!(!table.valid(2));
        }
        for order in [[0, 0], [0, 1], [1, 2]] {
            table.values = Encodings::Explicit {
                entries: Box::new([bit(2), bit(1)]),
                order: Box::new(order),
            };
            assert!(!table.valid(2));
        }
        assert!(
            !EnumTable::new(
                Box::new([FourStateValue::splat(2, FourStateBit::Unknown)]),
                true
            )
            .unwrap()
            .valid(2)
        );
    }
}

//! The order of the objects in a drawing's lists.
//!
//! The order of the parts is part of the drawing: it says in which order a
//! cell has its ports. So a new object says behind which other one it is, and
//! so does one that got another place.

use serde::{Deserialize, Serialize};

use super::object::Drawn;
use crate::fast_hash::FastMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    First,
    /// Right behind the object with this id.
    After(u64),
}

/// Of the places that objects had, `None` for a new object, which of the
/// objects can stay where they are while the others are put between them.
pub(super) fn longest_rising(places: &[Option<usize>]) -> Vec<bool> {
    let mut stays: Vec<bool> = places.iter().map(Option::is_some).collect();
    let held =
        || (places.iter().enumerate()).filter_map(|(at, place)| place.map(|place| (at, place)));
    if held().map(|(_, place)| place).is_sorted() {
        return stays;
    }
    // The last object of the best row of each length, and what each object
    // follows in its row.
    let mut ends: Vec<(usize, usize)> = Vec::new();
    let mut follows: Vec<Option<usize>> = vec![None; places.len()];
    for (at, place) in held() {
        let length = ends.partition_point(|&(_, end)| end < place);
        follows[at] = length.checked_sub(1).map(|shorter| ends[shorter].0);
        if length == ends.len() {
            ends.push((at, place));
        } else {
            ends[length] = (at, place);
        }
    }
    stays.fill(false);
    let mut next = ends.last().map(|&(at, _)| at);
    while let Some(at) = next {
        stays[at] = true;
        next = follows[at];
    }
    stays
}

/// Put each of the `placed` objects where it says. One that says nothing, or
/// that follows an object that is not there, comes last.
pub(super) fn put_in_order<T: Drawn>(list: &mut Vec<T>, placed: Vec<(Option<Order>, T)>) {
    let mut placed = placed.into_iter().peekable();
    while let Some((_, object)) = placed.next_if(|(order, _)| match order {
        None => true,
        Some(Order::First) => list.is_empty(),
        Some(Order::After(id)) => list.last().is_some_and(|last| last.id() == *id),
    }) {
        list.push(object);
    }
    if placed.peek().is_none() {
        return;
    }
    let mut first = Vec::new();
    let mut last = Vec::new();
    let mut behind: FastMap<u64, Vec<T>> = FastMap::default();
    let mut asked_for = Vec::new();
    for (order, object) in placed {
        match order {
            None => last.push(object),
            Some(Order::First) => first.push(object),
            Some(Order::After(id)) => {
                asked_for.push(id);
                behind.entry(id).or_default().push(object);
            }
        }
    }
    let held = std::mem::take(list);
    list.reserve(held.len() + asked_for.len() + first.len() + last.len());
    let mut add = |object: T, behind: &mut FastMap<u64, Vec<T>>| {
        let mut waiting = vec![object];
        while let Some(object) = waiting.pop() {
            let id = object.id();
            list.push(object);
            if let Some(next) = behind.remove(&id) {
                waiting.extend(next.into_iter().rev());
            }
        }
    };
    for object in first.into_iter().chain(held).chain(last) {
        add(object, &mut behind);
    }
    for id in asked_for {
        for object in behind.remove(&id).unwrap_or_default() {
            add(object, &mut behind);
        }
    }
}

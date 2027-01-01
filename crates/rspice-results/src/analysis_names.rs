//! What a run calls its analyses.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// The name of each of `analyses`, in their order, with the number that tells
/// it from the run's others of that name: `STB 1` and `STB 2` of a deck's two
/// `.stb` cards. A name no other has stands as it is.
///
/// Each analysis comes with the member of a family it is solved at, the trial
/// of a study or the point of a sweep. One analysis solved at every member
/// keeps one name at all of them: what is counted is how many share a name at
/// one member.
#[must_use]
pub fn numbered<Name, Member>(analyses: impl IntoIterator<Item = (Name, Member)>) -> Vec<String>
where
    Name: Into<String>,
    Member: Eq + Hash,
{
    let mut met: HashMap<(String, Member), usize> = HashMap::new();
    let mut shared = HashSet::new();
    let places: Vec<(String, usize)> = analyses
        .into_iter()
        .map(|(name, member)| {
            let name = name.into();
            let place = met.entry((name.clone(), member)).or_default();
            *place += 1;
            if *place > 1 {
                shared.insert(name.clone());
            }
            (name, *place)
        })
        .collect();
    places
        .into_iter()
        .map(|(name, place)| {
            if shared.contains(&name) {
                format!("{name} {place}")
            } else {
                name
            }
        })
        .collect()
}

//! Who uses a part: the project's components, each with the drawing it is
//! in, so a list of them says where each one is and goes to it.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use rspice_vocabulary::natural_order::natural_cmp;

use super::Catalog;
use crate::state::{CellViewRef, Component, ComponentType};
use crate::workbench::app_state::cell_usage::Drawing;

/// A component of the project that uses a part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartUser {
    /// Its name in its drawing, `M3`.
    pub name: String,
    /// Its identity in its drawing.
    pub id: u64,
    pub kind: ComponentType,
    /// Whether it is a functional part, which may be a named device.
    pub on_a_part: bool,
    pub drawn_in: Arc<DrawnIn>,
}

/// A drawing that users of a part are in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawnIn {
    pub cell_view: CellViewRef,
    /// What a list calls the drawing beside its users: its cell's name, or
    /// its whole path where the project has another drawing of a cell of
    /// that name. `None` for the drawing in the editor, whose components go
    /// by their own names.
    pub called: Option<String>,
    /// Its place among the drawings: the one in the editor first.
    pub(super) place: usize,
}

impl PartUser {
    pub(super) fn of(drawn_in: &Arc<DrawnIn>, component: &Component) -> Self {
        Self {
            name: component.name.clone(),
            id: component.id,
            kind: component.kind,
            on_a_part: (component.library_cell.as_ref())
                .is_some_and(|binding| binding.is_builtin_functional()),
            drawn_in: Arc::clone(drawn_in),
        }
    }

    /// The user as a sentence names it: `M1`, or `M3 in bias` in another
    /// drawing than the one in the editor.
    #[must_use]
    pub fn spoken(&self) -> String {
        match &self.drawn_in.called {
            Some(called) => format!("{} in {called}", self.name),
            None => self.name.clone(),
        }
    }

    /// Whether it names the model it runs, so it can be given another. A
    /// placed cell runs what its symbol was made for, unless it is a
    /// functional part.
    #[must_use]
    pub fn takes_a_model(&self) -> bool {
        self.kind != ComponentType::CellInstance || self.on_a_part
    }
}

/// `users` by the drawing they are in, in the order the index lists them.
pub fn by_drawing(users: &[PartUser]) -> impl Iterator<Item = &[PartUser]> {
    users.chunk_by(|left, right| left.drawn_in == right.drawn_in)
}

/// Every component of `drawings` with the drawing it is in.
pub(super) fn components<'a>(
    drawings: &'a [Drawing<'a>],
) -> impl Iterator<Item = (Arc<DrawnIn>, &'a Component)> {
    let mut cells: HashMap<String, usize> = HashMap::new();
    for drawing in drawings {
        *cells
            .entry(drawing.cell_view.cell.to_ascii_lowercase())
            .or_default() += 1;
    }
    drawings
        .iter()
        .enumerate()
        .flat_map(move |(place, drawing)| {
            let cell = &drawing.cell_view.cell;
            let drawn_in = Arc::new(DrawnIn {
                cell_view: drawing.cell_view.clone(),
                called: (!drawing.in_editor).then(|| {
                    if cells.get(&cell.to_ascii_lowercase()) == Some(&1) {
                        cell.clone()
                    } else {
                        drawing.cell_view.display_path()
                    }
                }),
                place,
            });
            drawing
                .document
                .components
                .iter()
                .map(move |component| (Arc::clone(&drawn_in), component))
        })
}

/// The placements of the parts that ship with RSpice and are placed as
/// cells of their own.
#[derive(Default)]
pub(super) struct BuiltInPlacements {
    /// Of each functional part, by its subcircuit in upper case.
    pub functional: BTreeMap<String, Vec<PartUser>>,
    /// Of each Verilog-A model, by the name its device is compiled under.
    pub veriloga: BTreeMap<String, Vec<PartUser>>,
}

impl BuiltInPlacements {
    pub fn of(drawings: &[Drawing<'_>]) -> Self {
        let mut placed = Self::default();
        for (drawn_in, component) in components(drawings) {
            let Some(binding) = component.library_cell.as_ref() else {
                continue;
            };
            // A named device's placements are the device's users.
            if binding.functional_device().is_some() {
                continue;
            }
            let users = if let Some(contract) = &binding.builtin_functional {
                (placed.functional).entry(contract.subcircuit.to_ascii_uppercase())
            } else if let Some(contract) = &binding.generated_veriloga {
                placed.veriloga.entry(contract.model_name.clone())
            } else {
                continue;
            };
            users.or_default().push(PartUser::of(&drawn_in, component));
        }
        placed
    }
}

/// Put each part's users in the order of their drawings and, in each, in
/// name order. A family of size bins is used by the names of several.
pub(super) fn in_order(catalog: &mut Catalog) {
    let parts = Arc::make_mut(&mut catalog.parts);
    for part in catalog.undefined.iter_mut().chain(parts) {
        part.used_by.sort_by(|left, right| {
            (left.drawn_in.place.cmp(&right.drawn_in.place))
                .then_with(|| natural_cmp(&left.name, &right.name))
        });
    }
}

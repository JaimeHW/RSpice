//! The refusal of a global the deck would write as more than one node: what
//! each written cell view shares with the others, judged by
//! [`rspice_design::connectivity::shared_nodes`] once every card is written.

use super::NetlistGenerator;
use rspice_design::connectivity::shared_nodes::{ViewNodes, split_globals};
use rspice_design_model::cell_view::CellViewRef;

/// One written cell view: where it is drawn, and the nodes it shares.
#[derive(Debug, Default)]
pub(super) struct WrittenView {
    pub(super) reference: Option<CellViewRef>,
    pub(super) nodes: ViewNodes,
}

impl NetlistGenerator<'_> {
    /// The nodes this cell view shares, once its cards are written.
    pub(super) fn take_view_nodes(
        &mut self,
        master: Option<(&str, &CellViewRef, &[String])>,
    ) -> WrittenView {
        let name = master.map(|(name, _, _)| name.to_owned());
        let formals = master.map_or_else(Vec::new, |(_, _, formals)| formals.to_vec());
        let mut nodes = ViewNodes::of(&self.connectivity, name, formals);
        nodes.placements = std::mem::take(&mut self.placed_masters);
        WrittenView {
            reference: master.map(|(_, reference, _)| reference.clone()),
            nodes,
        }
    }

    /// Refuse a global that the deck would write as more than one node.
    pub(super) fn refuse_split_globals(&mut self) {
        let top = self.take_view_nodes(None);
        let mut views = std::mem::take(&mut self.view_nodes);
        views.push(top);
        let (places, nodes): (Vec<_>, Vec<_>) = views
            .into_iter()
            .map(|view| (view.reference, view.nodes))
            .unzip();
        let place = |view: usize| {
            places[view]
                .as_ref()
                .or(self.cell_view.as_ref())
                .map_or_else(
                    || "the top drawing".to_owned(),
                    |view| format!("{}/{}", view.library, view.cell),
                )
        };
        let refusals = split_globals(&nodes)
            .iter()
            .map(|split| split.message(place).into())
            .collect::<Vec<_>>();
        self.errors.extend(refusals);
    }
}

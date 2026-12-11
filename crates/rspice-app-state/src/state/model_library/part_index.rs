//! Whether a part a model library holds is a card or a subcircuit.

/// Whether a part is a `.model` card or a `.subckt` definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryPartKind {
    Model,
    Subcircuit,
}

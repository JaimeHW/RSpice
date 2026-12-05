//! Durable annotation placement.
use super::super::{
    design_note::{DesignNote, DesignNoteError, DesignNoteKind, SymbolTextAlign},
    documentation_shape::{
        DocumentationShape, DocumentationShapeError, DocumentationShapeGeometry,
    },
};
use super::{DocumentEdit, Schematic};
use rspice_design_model::Point;
impl Schematic {
    pub fn place_design_note(
        &mut self,
        pos: Point,
        kind: DesignNoteKind,
        text: String,
        lettering: (u16, SymbolTextAlign),
    ) -> Result<DocumentEdit<u64>, DesignNoteError> {
        let id = self.allocate_id();
        let (size_percent, align) = lettering;
        let note = DesignNote::new(id, pos, kind, text)?
            .with_text_size_percent(size_percent)
            .with_alignment(align);
        self.begin_operation("place design note");
        self.document.design_notes.push(note);
        Ok(DocumentEdit {
            value: id,
            committed: self.end_operation(),
        })
    }
    pub fn place_documentation_shape(
        &mut self,
        geometry: DocumentationShapeGeometry,
    ) -> Result<DocumentEdit<u64>, DocumentationShapeError> {
        let id = self.allocate_id();
        let shape = DocumentationShape::new(id, geometry)?;
        self.begin_operation("draw documentation shape");
        self.document.documentation_shapes.push(shape);
        Ok(DocumentEdit {
            value: id,
            committed: self.end_operation(),
        })
    }
    pub fn set_placed_port_contract(&mut self, id: u64, name: &str, params: &str) {
        let component = self
            .document
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("newly allocated port exists");
        name.clone_into(&mut component.value);
        params.clone_into(&mut component.params);
    }
}

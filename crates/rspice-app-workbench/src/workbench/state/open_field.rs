//! The text field being typed in, and the wait for it to let go.
//!
//! A form's field and a table's cell take what was typed when they let go of
//! the keyboard: on Enter, on Tab, or on a press elsewhere. A command can
//! come before that. Ctrl+S leaves the keyboard where it is, and a button in
//! the title bar or a page in the navigator is drawn, and answers its press,
//! before the page that holds the field. So whatever reads what the fields
//! hold, or takes the reader to another page, first asks the field to let go
//! ([`OpenField::let_go`]) and waits:
//!
//! 1. The frame it was asked in draws to its end, so the keys of that frame
//!    land in the field.
//! 2. As the next frame begins, the field loses the keyboard. Its page draws
//!    that as it draws Tab, and takes or refuses the text by its own rule.
//! 3. In the frame after, what waited goes on.
//! 4. The keyboard goes back to the field if it is still there and nothing
//!    else has taken the keyboard, with its caret where it was.
//!
//! This holds for every field there is, so a new page needs nothing of its
//! own. The source editors are no such fields: what is typed there is in the
//! document at once, and they keep the keyboard, the caret and the selection.

/// The text field that has the keyboard, and whether something waits for it
/// to let go.
#[derive(Debug, Clone, Default)]
pub struct OpenField {
    /// The field that had the keyboard as the frame began.
    typing: Option<egui::Id>,
    step: Step,
    /// The field gets the keyboard back once what waited has gone on: it was
    /// taken from it, and the reader did not leave it.
    returns: bool,
    /// Something was typed in the field since it has the keyboard, or since
    /// what waited had its text taken.
    edited: bool,
    /// This frame's Escape gives up what was typed in the field.
    given_up: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Step {
    /// Nothing waits.
    #[default]
    Rest,
    /// Something waits: the field loses the keyboard as the next frame
    /// begins.
    Asked,
    /// The field has lost the keyboard, and its page takes what it held as
    /// it draws this frame.
    LettingGo,
    /// What waited goes on in this frame.
    LetGo,
}

impl OpenField {
    /// Have the field being typed in let go of the keyboard. True when the
    /// caller has to wait, and to ask again in the frames that follow; false
    /// when no field is being typed in, or once it has let go.
    pub fn let_go(&mut self) -> bool {
        match self.step {
            Step::Rest if self.typing.is_some() => {
                self.step = Step::Asked;
                true
            }
            Step::Asked | Step::LettingGo => true,
            Step::Rest | Step::LetGo => false,
        }
    }

    /// Whether the field being typed in holds text that is not taken yet.
    pub fn holds_text(&self) -> bool {
        self.typing.is_some() && self.edited
    }

    /// Whether something waits, so the next frame has to come at once.
    pub fn is_waited_for(&self) -> bool {
        self.step != Step::Rest
    }

    /// Whether this frame's Escape gives up what was typed in a field, which
    /// takes it as it draws. egui takes the keyboard from the field before
    /// anything draws, so the field that had it is told by what is kept here.
    pub fn takes_escape(&self) -> bool {
        self.given_up
    }

    /// Begin a frame, before anything of it is drawn or any key is read.
    pub fn begin_frame(&mut self, ctx: &egui::Context) {
        self.given_up =
            self.holds_text() && ctx.input(|input| input.key_pressed(egui::Key::Escape));
        match self.step {
            Step::Rest => {}
            Step::Asked => {
                // Keys that arrived since land in the field first.
                if !keys_arrived(ctx) {
                    self.returns = self.typing.is_some()
                        && ctx.memory(|memory| memory.focused()) == self.typing;
                    if let Some(field) = self.typing.filter(|_| self.returns) {
                        ctx.memory_mut(|memory| memory.surrender_focus(field));
                    }
                    self.step = Step::LettingGo;
                }
                return;
            }
            Step::LettingGo => {
                self.step = Step::LetGo;
                self.edited = false;
                return;
            }
            Step::LetGo => {
                self.step = Step::Rest;
                if let Some(field) = self.typing.filter(|_| std::mem::take(&mut self.returns))
                    && ctx.memory(|memory| memory.focused().is_none())
                    && ctx.read_response(field).is_some()
                {
                    ctx.memory_mut(|memory| memory.request_focus(field));
                }
            }
        }
        let typing = if ctx.text_edit_focused() {
            ctx.memory(|memory| memory.focused())
        } else {
            None
        };
        self.edited =
            typing.is_some() && (text_arrived(ctx) || self.edited && typing == self.typing);
        self.typing = typing;
    }

    /// End a frame, once all of it is drawn. A field that let go of the
    /// keyboard in it has had its text taken, so nothing waits for it.
    pub fn end_frame(&mut self, ctx: &egui::Context) {
        if self.step == Step::Rest && ctx.memory(|memory| memory.focused()) != self.typing {
            self.typing = None;
        }
    }
}

/// Whether this frame changes the text of the field that has the keyboard.
fn text_arrived(ctx: &egui::Context) -> bool {
    ctx.input(|input| {
        input.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Text(_)
                    | egui::Event::Paste(_)
                    | egui::Event::Ime(_)
                    | egui::Event::Cut
                    | egui::Event::Key {
                        key: egui::Key::Backspace | egui::Key::Delete,
                        pressed: true,
                        ..
                    }
            )
        })
    })
}

/// Whether this frame brings the field keys, or text of any other kind.
fn keys_arrived(ctx: &egui::Context) -> bool {
    ctx.input(|input| {
        input.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Text(_)
                    | egui::Event::Paste(_)
                    | egui::Event::Ime(_)
                    | egui::Event::Key { pressed: true, .. }
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use rspice_ui_kit::raster::HeadlessContext as _;

    use super::OpenField;

    /// A form of one field that takes its text when it is left, as every form
    /// does.
    #[derive(Default)]
    struct Form {
        text: String,
        taken: String,
    }

    fn frame(
        ctx: &egui::Context,
        open: &mut OpenField,
        form: &mut Form,
        typed: &str,
        asks: bool,
    ) -> bool {
        let field = egui::Id::new("a form's field");
        let input = egui::RawInput {
            events: (!typed.is_empty())
                .then(|| egui::Event::Text(typed.to_owned()))
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let mut waits = false;
        let _ = ctx.run_headless(input, |ui| {
            open.begin_frame(ui.ctx());
            waits = asks && open.let_go();
            let response = ui.add(egui::TextEdit::singleline(&mut form.text).id(field));
            if response.lost_focus() {
                form.taken.clone_from(&form.text);
            }
        });
        waits
    }

    /// A command raised while a field is typed in waits until the field has
    /// taken its text, that of the same frame with it, and the field then has
    /// the keyboard again.
    #[test]
    fn what_waits_goes_on_once_the_field_has_taken_its_text() {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let mut open = OpenField::default();
        let mut form = Form::default();
        let field = egui::Id::new("a form's field");
        assert!(!frame(&ctx, &mut open, &mut form, "", true));

        ctx.memory_mut(|memory| memory.request_focus(field));
        let _ = frame(&ctx, &mut open, &mut form, "", false);
        let _ = frame(&ctx, &mut open, &mut form, "4", false);
        assert_eq!(form.taken, "");

        assert!(frame(&ctx, &mut open, &mut form, "7", true));
        assert!(frame(&ctx, &mut open, &mut form, "k", true));
        assert!(frame(&ctx, &mut open, &mut form, "", true));
        assert_eq!(form.taken, "47k");
        assert!(!frame(&ctx, &mut open, &mut form, "", true));
        assert!(!open.let_go(), "nothing waits again in the same frame");

        let _ = frame(&ctx, &mut open, &mut form, "", false);
        assert!(ctx.memory(|memory| memory.has_focus(field)));
        let _ = frame(&ctx, &mut open, &mut form, "0", false);
        assert_eq!(form.text, "47k0", "the caret is where it was");
    }
}

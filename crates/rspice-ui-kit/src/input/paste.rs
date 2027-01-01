//! A Paste chosen from a table's menu or pressed on its bar.
//!
//! The desktop answers [`super::request_paste`] with a paste event of the
//! next frame. A browser hands a page the clipboard on the keyboard's paste
//! alone: for any other the page has to ask it, and the answer comes some
//! frames later, or is a refusal. The host names what asks the browser
//! ([`read_with`]), and a table asks and takes its answer the same way on
//! both.

use egui::{Context, Event, Id};

/// Asks the platform's clipboard for its text and passes the answer on when
/// it comes: `None` where the platform refused.
pub type ClipboardReader = fn(Box<dyn FnOnce(Option<String>)>);

/// Frames an answer waits for the table that asked. One that draws no more,
/// or has another row chosen by then, leaves it.
const ANSWER_FRAMES: u64 = 2;

/// The table that asked, and what it was answered.
#[derive(Clone)]
struct Waiting {
    owner: Id,
    /// The frame it asked in, and once it is answered the frame of that.
    since: u64,
    text: Option<String>,
}

/// Read the clipboard with `reader`, on a platform that gives a page no
/// paste event for its own menus.
pub fn read_with(ctx: &Context, reader: ClipboardReader) {
    ctx.data_mut(|data| data.insert_temp(reader_id(), reader));
}

/// Ask the clipboard for its text for `owner`, in place of what was asked
/// before. [`take`] gives it in a later frame. The identity names what the
/// paste goes over as well as the table, so that a choice made meanwhile
/// leaves the answer unused.
pub fn request(ctx: &Context, owner: Id) {
    let asked = ctx.cumulative_frame_nr();
    keep(ctx, owner, asked, None);
    let Some(reader) = reader(ctx) else {
        super::request_paste(ctx);
        return;
    };
    let ctx = ctx.clone();
    reader(Box::new(move |text| {
        let current = waiting(&ctx)
            .is_some_and(|now| now.owner == owner && now.since == asked && now.text.is_none());
        if !current {
            return;
        }
        match text {
            Some(text) => keep(&ctx, owner, ctx.cumulative_frame_nr(), Some(text)),
            None => {
                forget(&ctx);
                ctx.data_mut(|data| data.insert_temp(refused_id(), true));
            }
        }
        ctx.request_repaint();
    }));
}

/// The text pasted into `owner`: what it asked for, or, with `keyboard`, the
/// keyboard's paste of this frame, taken from whatever is drawn after it.
#[must_use]
pub fn take(ctx: &Context, owner: Id, keyboard: bool) -> Option<String> {
    let mut asked = false;
    if let Some(own) = waiting(ctx).filter(|waiting| waiting.owner == owner) {
        let late = ctx.cumulative_frame_nr() > own.since + ANSWER_FRAMES;
        // The desktop's answer is an event; a browser's is kept here.
        let by_event = reader(ctx).is_none();
        if own.text.is_some() || (by_event && late) {
            forget(ctx);
        }
        if let Some(text) = own.text.filter(|_| !late) {
            return Some(text);
        }
        asked = by_event && !late;
    }
    if !asked && !keyboard {
        return None;
    }
    let text = ctx.input_mut(|input| {
        let text = input.events.iter().find_map(|event| match event {
            Event::Paste(text) => Some(text.clone()),
            _ => None,
        })?;
        input
            .events
            .retain(|event| !matches!(event, Event::Paste(_)));
        Some(text)
    })?;
    if asked {
        forget(ctx);
    }
    Some(text)
}

/// Whether the platform refused a paste that was asked for, said once.
#[must_use]
pub fn take_refusal(ctx: &Context) -> bool {
    ctx.data_mut(|data| data.remove_temp::<bool>(refused_id()))
        .unwrap_or_default()
}

fn reader(ctx: &Context) -> Option<ClipboardReader> {
    ctx.data(|data| data.get_temp(reader_id()))
}

fn waiting(ctx: &Context) -> Option<Waiting> {
    ctx.data(|data| data.get_temp(waiting_id()))
}

fn keep(ctx: &Context, owner: Id, since: u64, text: Option<String>) {
    ctx.data_mut(|data| data.insert_temp(waiting_id(), Waiting { owner, since, text }));
}

fn forget(ctx: &Context) {
    ctx.data_mut(|data| data.remove::<Waiting>(waiting_id()));
}

fn waiting_id() -> Id {
    Id::new("rspice_ui_kit.paste.waiting")
}

fn refused_id() -> Id {
    Id::new("rspice_ui_kit.paste.refused")
}

fn reader_id() -> Id {
    Id::new("rspice_ui_kit.paste.reader")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::HeadlessContext as _;
    use std::cell::RefCell;

    type Answer = Box<dyn FnOnce(Option<String>)>;

    thread_local! {
        /// What the stand-in browser has still to answer.
        static ASKED: RefCell<Vec<Answer>> = const { RefCell::new(Vec::new()) };
    }

    fn browser(answer: Answer) {
        ASKED.with_borrow_mut(|asked| asked.push(answer));
    }

    fn answer_first(text: Option<&str>) {
        let answer = ASKED.with_borrow_mut(|asked| asked.remove(0));
        answer(text.map(str::to_owned));
    }

    /// One frame that brings `events`, in which `draw` draws.
    fn frame<R>(ctx: &Context, events: Vec<Event>, draw: impl Fn(&Context) -> R) -> R {
        let drawn = RefCell::new(None);
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let _ = ctx.run_headless(input, |ui| {
            drawn.replace(Some(draw(ui.ctx())));
        });
        drawn.into_inner().expect("the frame drew")
    }

    fn tables() -> (Id, Id) {
        (Id::new("a table"), Id::new("another"))
    }

    /// The desktop's paste event goes to the table that asked, once, and one
    /// nobody asked for to the table with the keyboard.
    #[test]
    fn a_paste_event_goes_to_the_table_that_asked() {
        let (ctx, (table, other)) = (Context::default(), tables());
        let paste = || vec![Event::Paste("1\t2".to_owned())];
        frame(&ctx, Vec::new(), |ctx| request(ctx, table));
        let taken = frame(&ctx, paste(), |ctx| {
            (take(ctx, other, false), take(ctx, table, false))
        });
        assert_eq!(taken, (None, Some("1\t2".to_owned())));

        let taken = frame(&ctx, paste(), |ctx| {
            (take(ctx, table, false), take(ctx, other, true))
        });
        assert_eq!(taken, (None, Some("1\t2".to_owned())));
    }

    /// A browser answers frames later. The table that asked takes the text
    /// then, once; another row chosen meanwhile leaves it, and for good.
    #[test]
    fn a_browsers_answer_waits_for_the_table_that_asked() {
        let (ctx, (table, other)) = (Context::default(), tables());
        read_with(&ctx, browser);
        frame(&ctx, Vec::new(), |ctx| request(ctx, table));
        for _ in 0..5 {
            assert_eq!(frame(&ctx, Vec::new(), |ctx| take(ctx, table, false)), None);
        }
        answer_first(Some("3\t4"));
        let taken = frame(&ctx, Vec::new(), |ctx| {
            let first = (take(ctx, other, false), take(ctx, table, false));
            (first, take(ctx, table, false))
        });
        assert_eq!(taken, ((None, Some("3\t4".to_owned())), None));

        frame(&ctx, Vec::new(), |ctx| request(ctx, table));
        answer_first(Some("5\t6"));
        for _ in 0..4 {
            assert_eq!(frame(&ctx, Vec::new(), |ctx| take(ctx, other, false)), None);
        }
        assert_eq!(frame(&ctx, Vec::new(), |ctx| take(ctx, table, false)), None);
        assert!(!take_refusal(&ctx));
    }

    /// A refusal is said once, and an answer to a request that another has
    /// replaced is nobody's.
    #[test]
    fn a_browsers_refusal_is_said_once() {
        let (ctx, (table, other)) = (Context::default(), tables());
        read_with(&ctx, browser);
        frame(&ctx, Vec::new(), |ctx| request(ctx, table));
        frame(&ctx, Vec::new(), |ctx| request(ctx, other));
        answer_first(None);
        assert!(!take_refusal(&ctx), "the first request was replaced");
        answer_first(None);
        assert!(take_refusal(&ctx));
        assert!(!take_refusal(&ctx));
        assert_eq!(frame(&ctx, Vec::new(), |ctx| take(ctx, other, false)), None);
    }
}

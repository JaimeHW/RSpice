use super::*;
use crate::raster::HeadlessContext as _;
use egui::accesskit::{Node, Role};
use egui::{Event, PointerButton, Pos2};

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn edit(edit: OrderedListEdit) -> Option<OrderedListAction> {
    Some(OrderedListAction::Edit(edit))
}

/// A list on a page of its own, over names a test keeps.
struct Page {
    ctx: egui::Context,
    names: Vec<String>,
    ticked: Vec<String>,
    editable: bool,
    nodes: Vec<Node>,
    /// The name of the row that has the keyboard, as it is announced.
    focused: Option<String>,
    /// The seconds the last frame was drawn at.
    now: f64,
}

impl Page {
    fn new(values: &[&str], ticked: &[&str]) -> Self {
        let ctx = egui::Context::default();
        crate::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut page = Self {
            ctx,
            names: names(values),
            ticked: names(ticked),
            editable: true,
            nodes: Vec::new(),
            focused: None,
            now: 0.0,
        };
        page.frame(Vec::new());
        page
    }

    fn frame(&mut self, events: Vec<Event>) -> Option<OrderedListAction> {
        self.now += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(260.0, 400.0))),
            time: Some(self.now),
            events,
            ..Default::default()
        };
        let addable = names(&["schematic", "spice", "veriloga"]);
        let mut action = None;
        let output = self.ctx.clone().run_headless(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                action = OrderedList {
                    id: "views",
                    title: "Views, first match wins",
                    entry: "View",
                    lead: None,
                    names: &self.names,
                    tick: OrderedListTick {
                        head: "Stop",
                        verb: "Stop at",
                        tip: "",
                    },
                    ticked: &self.ticked,
                    addable: &addable,
                    add: "Add view",
                    all_added: "Every view is in the list.",
                    keeps_one: Some("The list needs a view."),
                    editable: self.editable,
                }
                .show(ui)
                .or(action.take());
            });
        });
        let tree = output
            .platform_output
            .accesskit_update
            .expect("the page reaches the accessibility tree");
        self.focused = tree
            .nodes
            .iter()
            .find(|(id, _)| *id == tree.focus)
            .and_then(|(_, node)| node.label().or(node.value()))
            .map(str::to_owned);
        self.nodes = tree.nodes.into_iter().map(|(_, node)| node).collect();
        action
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) -> Option<OrderedListAction> {
        self.frame(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }])
    }

    fn node(&self, name: &str) -> Option<&Node> {
        self.nodes
            .iter()
            .find(|node| node.label() == Some(name) || node.value() == Some(name))
    }

    fn at(&self, name: &str) -> Pos2 {
        let bounds = self
            .node(name)
            .and_then(|node| node.bounds())
            .unwrap_or_else(|| panic!("{name} is drawn"));
        pos2(
            ((bounds.x0 + bounds.x1) * 0.5) as f32,
            ((bounds.y0 + bounds.y1) * 0.5) as f32,
        )
    }

    fn press(&mut self, at: Pos2, pressed: bool) -> Option<OrderedListAction> {
        self.frame(vec![
            Event::PointerMoved(at),
            Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ])
    }

    fn click(&mut self, name: &str) -> Option<OrderedListAction> {
        let at = self.at(name);
        self.frame(vec![Event::PointerMoved(at)]);
        self.press(at, true);
        self.press(at, false)
    }
}

#[test]
fn an_edit_moves_takes_out_and_adds_without_a_double() {
    let mut views = names(&["schematic", "extracted", "spice"]);
    assert!(OrderedListEdit::Move { from: 0, to: 2 }.apply(&mut views));
    assert_eq!(views, names(&["extracted", "spice", "schematic"]));
    assert!(OrderedListEdit::Move { from: 2, to: 1 }.apply(&mut views));
    assert_eq!(views, names(&["extracted", "schematic", "spice"]));
    assert!(OrderedListEdit::Remove(1).apply(&mut views));
    assert!(!OrderedListEdit::Add("Spice".to_owned()).apply(&mut views));
    assert!(OrderedListEdit::Add("veriloga".to_owned()).apply(&mut views));
    assert_eq!(views, names(&["extracted", "spice", "veriloga"]));
    for nothing in [
        OrderedListEdit::Move { from: 0, to: 0 },
        OrderedListEdit::Move { from: 0, to: 3 },
        OrderedListEdit::Remove(3),
    ] {
        assert!(!nothing.apply(&mut views), "{nothing:?}");
    }
}

/// The keyboard stays on the row it moves, and after Delete goes on to the
/// row that took its place.
#[test]
fn the_keys_move_tick_and_take_out_the_row_they_are_on() {
    let mut page = Page::new(&["schematic", "extracted", "spice"], &["spice"]);
    page.click("View 1: schematic");
    let asked = page.key(Key::ArrowDown, Modifiers::ALT);
    assert_eq!(asked, edit(OrderedListEdit::Move { from: 0, to: 1 }));
    page.names.swap(0, 1);
    page.frame(Vec::new());
    assert_eq!(page.focused.as_deref(), Some("View 2: schematic"));
    let asked = page.key(Key::ArrowUp, Modifiers::ALT);
    assert_eq!(asked, edit(OrderedListEdit::Move { from: 1, to: 0 }));
    assert_eq!(
        page.key(Key::Space, Modifiers::NONE),
        Some(OrderedListAction::Tick { index: 1, on: true })
    );
    assert_eq!(
        page.key(Key::Delete, Modifiers::NONE),
        edit(OrderedListEdit::Remove(1))
    );
    page.names.remove(1);
    page.frame(Vec::new());
    assert_eq!(page.focused.as_deref(), Some("View 2: spice"));
    // The last row neither moves on nor wraps.
    assert_eq!(page.key(Key::ArrowDown, Modifiers::ALT), None);
    assert_eq!(
        page.key(Key::Space, Modifiers::NONE),
        Some(OrderedListAction::Tick {
            index: 1,
            on: false
        })
    );
}

#[test]
fn a_row_dragged_by_its_grip_lands_where_it_is_let_go() {
    let mut page = Page::new(&["schematic", "extracted", "spice"], &[]);
    let from = page.at("Drag to move schematic");
    let to = page.at("Drag to move spice");
    page.frame(vec![Event::PointerMoved(from)]);
    page.press(from, true);
    assert_eq!(page.frame(vec![Event::PointerMoved(to)]), None);
    assert_eq!(
        page.press(to, false),
        edit(OrderedListEdit::Move { from: 0, to: 2 })
    );
}

#[test]
fn the_only_row_stays_and_says_why() {
    let mut page = Page::new(&["schematic", "spice"], &[]);
    assert_eq!(page.click("Remove spice"), edit(OrderedListEdit::Remove(1)));
    page.names.pop();
    page.frame(Vec::new());
    assert!(
        page.node("Remove schematic")
            .is_some_and(|node| node.is_disabled())
    );
    assert_eq!(page.click("Remove schematic"), None);
    assert_eq!(
        crate::widgets::take_refused_press(&page.ctx).as_deref(),
        Some("The list needs a view.")
    );
    page.click("View 1: schematic");
    assert_eq!(page.key(Key::Delete, Modifiers::NONE), None);
    assert_eq!(
        crate::widgets::take_refused_press(&page.ctx).as_deref(),
        Some("The list needs a view.")
    );
}

#[test]
fn the_button_offers_the_names_the_list_does_not_hold() {
    let mut page = Page::new(&["schematic", "spice"], &[]);
    page.click("Add view");
    page.frame(Vec::new());
    assert!(page.node("schematic").is_none(), "the list holds it");
    assert_eq!(
        page.click("veriloga"),
        edit(OrderedListEdit::Add("veriloga".to_owned()))
    );
}

/// A list nobody changes states its names and ticks and has no control.
#[test]
fn a_list_that_does_not_change_has_no_control() {
    let mut page = Page::new(&["schematic", "spice"], &["spice"]);
    page.editable = false;
    page.frame(Vec::new());
    assert!(page.node("View 2: spice").is_some());
    assert!(
        page.node("Stop at spice").is_some_and(|node| {
            node.toggled() == Some(egui::accesskit::Toggled::True) && node.is_disabled()
        }),
        "the tick is stated"
    );
    assert!(
        page.nodes.iter().all(|node| node.role() != Role::Button),
        "no control"
    );
    page.click("View 1: schematic");
    assert_eq!(page.key(Key::Delete, Modifiers::NONE), None);
    assert_eq!(page.click("Stop at schematic"), None);
}

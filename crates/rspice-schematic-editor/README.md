# rspice-schematic-editor

This crate draws schematics and symbols in egui and translates pointer and
keyboard input into edits. The [Design workspace](../rspice-app-design)
checks each edit against the open document and manages undo.

## Editing sessions

A [schematic session](src/session.rs) keeps selection, zoom, snap settings
and unfinished gestures for one document. The [symbol editor](src/symbol_editor.rs)
edits a caller-owned draft. Component and object property forms also work
on drafts so a cancelled edit leaves the drawing unchanged.

## Entry points

1. Load the embedded artwork with `SymbolLibrary::load_embedded`. Use
   `component_palette` and `part_kind_name` for the device choices and labels.
2. Keep one `session::EditorSession` per schematic. Pass its view, symbols
   and overlays to [`view::scene::draw_content`](src/view/scene.rs).
3. Read events with `view::tool_input::ToolInput::read`. Use
   `view::pointer_target::pointer_target` for hit testing and
   `ToolPointerView::action` for the active tool. See the
   [host input loop](../rspice-app-design/src/schematic/view/interaction.rs).
4. For symbol edits, use `symbol_editor::draw_canvas` and
   `symbol_editor::interaction::edit_canvas` with a `SymbolEditorSession`.

## Boundaries

[`EditorRequestSource`](src/requests.rs) identifies the project, drawing,
occurrence, sheet and versions behind a request. Check those values again
before applying an edit. The same sheet can still be open after its objects
have changed.

[`rspice-design`](../rspice-design) owns connectivity and symbol artwork.
The host supplies probe status and operating-point values to the canvas
through `SceneOverlays`.

## Feature flags

`test-support` exposes `view::net_labels::hit_bounds` so interaction tests
can click the exact screen rectangle of a net label.

## Testing

```bash
cargo test --locked -p rspice-schematic-editor
```

Licensed under the [RSpice License](../../LICENSE).

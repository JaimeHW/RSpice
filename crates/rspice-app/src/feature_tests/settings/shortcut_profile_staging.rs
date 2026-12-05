//! Staging a shortcut profile import against the product's own commands.

use rspice_app_settings::workbench::shortcuts::profile_workflow::*;
use rspice_app_state::state::shortcuts::MAX_SHORTCUT_SEQUENCE_STROKES;

#[test]
fn syntax_envelope_and_sequence_errors_have_stable_paths() {
    let syntax = stage_shortcut_profile_json("{").unwrap_err();
    assert_eq!(syntax.json_path(), "$");
    assert_eq!(syntax.code(), "shortcut-profile.invalid-json");

    let format =
        stage_shortcut_profile_json(r#"{"format":"rspice.shortcuts/2","profile":{}}"#).unwrap_err();
    assert_eq!(format.json_path(), "$.format");

    let strokes = (0..=MAX_SHORTCUT_SEQUENCE_STROKES)
        .map(|_| serde_json::json!({"key": "A"}))
        .collect::<Vec<_>>();
    let source = serde_json::json!({
        "format": SHORTCUT_PROFILE_FORMAT,
        "profile": {"commands": {"save": {"bindings": [{
            "slot": "primary", "platforms": ["desktop"], "sequence": strokes
        }]}}}
    });
    let error = stage_shortcut_profile_json(&source.to_string()).unwrap_err();
    assert_eq!(
        error.json_path(),
        "$.profile.commands[\"save\"].bindings[0].sequence"
    );
    assert!(error.context().contains("maximum is 4"));
}

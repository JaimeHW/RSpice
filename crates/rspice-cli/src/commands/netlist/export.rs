//! Turn the sealed references of one prepared test into deck-relative sources.

use super::{Path, PathBuf, Value, json, prepare::Prepared, sha256};
use rspice_core::netlist::{lexer::quote_deck_path, parse_veriloga_source_directive};
use rspice_project::ProjectWorkspace;
use rspice_simulation::project_veriloga::source_profile::export_project_veriloga_source;
use std::collections::{BTreeMap, HashMap};

pub(super) struct Export {
    pub deck: String,
    pub files: BTreeMap<PathBuf, String>,
    pub hdl: Vec<Value>,
}

pub(super) fn relocate(
    workspace: &ProjectWorkspace,
    prepared: &Prepared,
    output: &Path,
) -> Result<Export, String> {
    let project = workspace.project.id();
    let parent = output.parent().unwrap_or(Path::new(""));
    let source = prepared.snapshot.executable_netlist();
    let mut deck = String::with_capacity(source.len());
    let mut files = BTreeMap::new();
    let mut hdl = Vec::new();
    let mut relocated = HashMap::<String, String>::new();
    for line in source.split_inclusive('\n') {
        let Some(card) = parse_veriloga_source_directive(line.trim()) else {
            deck.push_str(line);
            continue;
        };
        let key = card
            .file_path
            .to_str()
            .ok_or("Non-Unicode project source key")?;
        if let Some(directive) = relocated.get(line.trim()) {
            deck.push_str(directive);
            deck.push('\n');
            continue;
        }
        let name = output
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("The deck filename must be UTF-8 to reference Verilog-A files")?;
        let folder = format!("{name}.sources/{}", hdl.len() + 1);
        let (directive, documents) = if let Some(bundle) = workspace
            .project_sources
            .veriloga_bundle_for_source_key(project, key)
        {
            let exported = export_project_veriloga_source(project, bundle, line.trim(), &folder)?;
            (
                exported.directive,
                exported
                    .files
                    .into_iter()
                    .map(|file| (file.logical_path, file.source))
                    .collect::<Vec<_>>(),
            )
        } else if let Some(library) = prepared
            .origins
            .model_hdl
            .iter()
            .find(|library| key.starts_with(&library.key_prefix))
        {
            let path = format!("{folder}/{}", library.root);
            let quoted = quote_deck_path(&path)
                .ok_or_else(|| format!("Cannot name '{path}' on a Verilog-A directive"))?;
            let directive = line.trim().replacen(&format!("\"{key}\""), &quoted, 1);
            let directive = if let Some(module) = key
                .strip_prefix(&library.key_prefix)
                .and_then(|key| key.strip_suffix(".va"))
            {
                format!("{directive} module={module}")
            } else {
                directive
            };
            let documents = library
                .files
                .iter()
                .map(|(path, text)| (format!("{folder}/{path}"), text.clone()))
                .collect();
            (directive, documents)
        } else {
            return Err(format!("Unresolved project HDL source '{key}'"));
        };
        let written =
            parse_veriloga_source_directive(&directive).ok_or("Invalid exported Verilog-A card")?;
        let mut members = Vec::new();
        for (relative, source) in documents {
            if relative.contains(['\\', ':'])
                || relative
                    .split('/')
                    .any(|component| matches!(component, "" | "." | ".."))
                || !Path::new(&relative).starts_with(&folder)
            {
                return Err(format!("Invalid Verilog-A output path '{relative}'"));
            }
            members.push(json!({"path":relative,"sha256":sha256(&source)}));
            if files.insert(parent.join(&relative), source).is_some() {
                return Err(format!("Repeated Verilog-A output path '{relative}'"));
            }
        }
        if !files.contains_key(&parent.join(&written.file_path)) {
            return Err(format!(
                "Unresolved Verilog-A output path '{}'",
                written.file_path.display()
            ));
        }
        hdl.push(
            json!({"key":key,"alias":card.model_name,"module":written.selected_module,
                        "path":written.file_path,"files":members}),
        );
        deck.push_str(&directive);
        deck.push('\n');
        relocated.insert(line.trim().to_owned(), directive);
    }
    Ok(Export { deck, files, hdl })
}

// A selected configuration inserts its heading after the title. Plan-owned
// cards are appended before .end. Neither transformation edits component lines.
// Follow actual expanded origins rather than matching text (nested includes and
// different masters can legitimately repeat identical component cards).
fn source_map(prepared: &Prepared) -> Vec<Value> {
    let origins = &prepared.origins;
    let mut map = Vec::new();
    for (index, _) in prepared.snapshot.executable_netlist().lines().enumerate() {
        let line = index + 1;
        let generated = if origins.expansion.is_empty() {
            line
        } else if let Some(origin) = origins.expansion.locate(line) {
            if let Some(path) = origin.path {
                map.push(json!({"line":line,"file":path,"source_line":origin.line}));
                continue;
            }
            origin.line
        } else {
            continue;
        };
        let offset = usize::from(prepared.configuration.is_some() && generated > 1);
        if offset == 1 && generated == 2 {
            continue;
        }
        let Some(row) = generated
            .checked_sub(1 + offset)
            .and_then(|n| origins.generated.get(n))
        else {
            continue;
        };
        if row.cell_view.is_some() || row.component.is_some() || row.note.is_some() {
            map.push(
                json!({"line":line,"cell_view":row.cell_view.as_ref().map(|cell|cell.key()),
                "component":row.component,"note":row.note,"element":row.element,
                "instance":row.instance.as_ref().map(ToString::to_string),"nets":row.nets}),
            );
        }
    }
    map
}

pub(super) fn summary(
    prepared: &Prepared,
    exported: &Export,
    input: &Path,
    project: &super::input::Input,
    output: &Path,
) -> Value {
    let metadata = prepared.snapshot.metadata();
    let origins = &prepared.origins;
    let includes=metadata.sealed_source_dependencies.iter().map(|dep|{
        json!({"owner":dep.owner_path(),"line":dep.directive_line(),"requested":dep.requested_path(),
               "path":dep.resolved_path(),"section":dep.selected_section(),"sha256":sha256(dep.source())})
    }).collect::<Vec<_>>();
    let models=origins.models.bindings().iter().map(|model|json!({
        "source":model.source_label, "section":model.section,"sha256":sha256(&model.materialized_model_cards)
    })).collect::<Vec<_>>();
    let bindings=prepared.projection.plan().bindings().map(|binding|{
        let record=binding.binding();
        json!({"instance":binding.instance_path().to_string(),"view":record.resolved_reference().key(),
            "digest":record.binding_closure_digest().to_string(),
            "hdl":record.project_veriloga().map(|hdl|json!({"module":hdl.selected_module(),"alias":hdl.netlist_alias(),
                    "key":hdl.source_key(),"digest":hdl.source_closure_digest().to_string()}))})
    }).collect::<Vec<_>>();
    let hierarchy = origins
        .hierarchy
        .iter()
        .map(|row| {
            json!({"instance":row.occurrence.to_string(),"master":row.master,
        "view":row.master_reference.key(),"prefix":row.engine_prefix})
        })
        .collect::<Vec<_>>();
    crate::observability::envelope(
        "rspice.project.netlist",
        json!({
            "project":{"path":input,"sha256":project.sha256,"revision":metadata.project_revision},
            "top":prepared.projection.root().key(),"configuration":prepared.configuration,
            "preparation":{"snapshot_digest":metadata.snapshot_digest.to_string(),"source_digest":metadata.source_digest.to_string(),
                           "tasks":metadata.task_count,"model_digest":origins.models.digest().to_string()},
            "deck":{"path":output,"sha256":sha256(&exported.deck)},
            "includes":includes,
            "library_files":project.library_files.iter().map(|(path,digest)| json!({"path":path,"digest":digest})).collect::<Vec<_>>(),
            "model_sources":origins.model_sources.iter().map(|(path,digest)|json!({"path":path,"digest":digest.to_string()})).collect::<Vec<_>>(),
            "models":models,"hdl":exported.hdl,"bindings":bindings,"hierarchy":hierarchy,
            "source_map":source_map(prepared),"warnings":metadata.advisories
        }),
    )
}

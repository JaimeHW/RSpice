//! The deck header.
//!
//! The title line and the analysis, option, and include directives that
//! precede the instance cards. The first line of a SPICE deck is the title,
//! never a comment, and this is where that is guaranteed.

use super::*;

impl<'a> NetlistGenerator<'a> {
    //-------------------------------------------------------------------------

    /// Generate netlist header
    pub(super) fn generate_header(&mut self) {
        // No generation timestamp: the executable source is content-addressed
        // and a prepared run is rebuilt and digest-compared before dispatch, so
        // a wall-clock line would expire an authorized run whenever the two
        // builds straddled a second boundary. Run timing is retained on the run
        // receipt, which is where wall-clock telemetry belongs.
        //
        // The design heads its deck by library, cell and view, as Virtuoso's
        // netlist names its top cell and LTspice's the schematic it came
        // from; neither counts parts or nets, which say nothing a reader
        // acts on.
        let title = match &self.cell_view {
            Some(cell_view) if self.hierarchy_path.is_root() => {
                format!("* {}", cell_view.key())
            }
            _ => "* RSpice Netlist".to_string(),
        };
        self.lines.push(title);
        if self.hierarchy_path.is_root()
            && let Some(hierarchy) = self.hierarchy
        {
            let globals = hierarchy.global_net_names();
            if !globals.is_empty() {
                self.lines.push(format!(".GLOBAL {}", globals.join(" ")));
            }
        }
        self.lines.push(String::new());
    }

    /// Emit include directives for placed library cell instances.
    ///
    /// - Bindings to a Verilog-family source (Verilog, Verilog-A or
    ///   Verilog-AMS, a project bundle or a file) emit
    ///   `.VERILOGA "path" [module]`
    /// - Other source-backed bindings emit `.include "path"`, once per file.
    ///
    /// No placed part chooses a section of its file, and neither does a
    /// configuration: the test's choice for each model file is the only
    /// section a run reads, and the project's model files reach the deck
    /// through it. An `.include` reads the file's text outside its sections.
    pub(super) fn generate_library_view_includes(&mut self) {
        let mut includes =
            std::collections::BTreeMap::<String, (Option<String>, Option<String>)>::new();
        let mut generic_includes = std::collections::BTreeSet::<String>::new();
        let mut made_from = std::collections::BTreeMap::<(String, String), Option<String>>::new();

        for component in &self.schematic.components {
            let binding = match self.effective_library_binding(component) {
                Ok(Some(binding)) => binding.clone(),
                Ok(None) => continue,
                Err(error) => {
                    self.refuse(component, error);
                    continue;
                }
            };

            let Some(source_path) = binding.source_path.as_ref() else {
                continue;
            };
            // A part placed from a model file is found where the test reads
            // that file, the sections it chooses, so it brings no reading of
            // the file of its own.
            if self
                .hierarchy
                .is_some_and(|hierarchy| hierarchy.placed_from_a_model_file(&binding))
            {
                continue;
            }
            // Neither does one whose symbol was made from a model file the
            // project has. Without that file only a file on this computer
            // can still be read.
            let made_from = made_from
                .entry((binding.library.clone(), binding.cell.clone()))
                .or_insert_with(|| self.hierarchy?.symbol_model_library(&binding));
            if let Some(made_from) = made_from {
                if self.source_data.model_files.is_some_and(|files| {
                    files
                        .libraries()
                        .any(|file| file.name.eq_ignore_ascii_case(made_from))
                }) {
                    continue;
                }
                if rspice_model_library::is_kept_source_path(source_path)
                    || rspice_model_library::is_foreign_platform_absolute_path(source_path)
                {
                    let refusal = format!(
                        "its symbol was made from the model file \u{201c}{made_from}\u{201d}, \
                         which the project does not have. Add the file on the Models page."
                    );
                    self.refuse(component, refusal);
                    continue;
                }
            }

            let key = source_path.to_string_lossy().to_string();
            if rspice_design::schematic::component::names_verilog_family_source(source_path) {
                let model = binding
                    .module_name
                    .as_ref()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                if model.is_none() {
                    self.warnings.push(format!(
                        "Cell instance '{}' ({}/{}/{}) has no explicit Verilog-A module name; falling back to cell name during netlisting",
                        component.name, binding.library, binding.cell, binding.view
                    ));
                }
                if let Some((existing_model, _)) = includes.get(&key) {
                    if existing_model.as_deref() != model.as_deref() {
                        self.warnings.push(format!(
                            "Conflicting Verilog-A module bindings for include '{}': keeping '{}' and ignoring '{}'",
                            key,
                            existing_model.as_deref().unwrap_or("<none>"),
                            model.as_deref().unwrap_or("<none>")
                        ));
                    }
                } else {
                    let origin = binding.source_module().map(|module| {
                        format!(
                            "* {}/{}/{} (module {})",
                            binding.library,
                            binding.cell,
                            binding.view,
                            module.trim()
                        )
                    });
                    includes.insert(key, (model, origin));
                }
            } else {
                generic_includes.insert(key);
            }
        }

        if includes.is_empty() && generic_includes.is_empty() {
            return;
        }

        self.lines.push("* Library includes".to_string());
        for path in generic_includes {
            let quoted_path = Self::quote_path_for_netlist(&path);
            self.lines.push(format!(".include {quoted_path}"));
        }
        for (path, (model, origin)) in includes {
            let quoted_path = Self::quote_path_for_netlist(&path);
            self.lines.extend(origin);
            if let Some(model_name) = model {
                self.lines
                    .push(format!(".VERILOGA {} {}", quoted_path, model_name));
            } else {
                self.lines.push(format!(".VERILOGA {}", quoted_path));
            }
        }
        self.lines.push(String::new());
    }

    /// `.VERILOGA` registers a source/runtime globally for the executable
    /// deck. Nested subcircuit generators discover their own dependencies,
    /// so collect, validate, deduplicate, and hoist those directives once
    /// after the full hierarchy has been assembled.
    pub(super) fn hoist_veriloga_directives(&mut self) {
        let mut directives =
            std::collections::BTreeMap::<String, (Option<String>, Option<String>, String)>::new();
        let mut retained = Vec::with_capacity(self.lines.len());
        for (line, written_for) in self.lines.take_pairs() {
            let Some((path, model)) = parse_veriloga_directive(&line) else {
                retained.push((line, written_for));
                continue;
            };
            // The comment naming the design object travels with its source.
            let origin = retained
                .last()
                .is_some_and(|(previous, _)| is_veriloga_origin_comment(previous))
                .then(|| retained.pop().map(|(comment, _)| comment))
                .flatten();
            let model_key = model.as_deref().map(str::to_ascii_lowercase);
            match directives.get(&path) {
                Some((existing, _, _)) if *existing == model_key => {}
                Some((existing, _, _)) => self.errors.push(
                    format!(
                        "Verilog-A source '{path}' has conflicting module selections '{}' and '{}'",
                        existing.as_deref().unwrap_or("<compiler selected>"),
                        model_key.as_deref().unwrap_or("<compiler selected>")
                    )
                    .into(),
                ),
                None => {
                    directives.insert(
                        path,
                        (
                            model_key,
                            origin.map(|comment| comment.trim().to_owned()),
                            line.trim().to_owned(),
                        ),
                    );
                }
            }
        }
        remove_empty_library_include_sections(&mut retained);
        if directives.is_empty() {
            self.lines.set_pairs(retained);
            return;
        }
        let insertion = retained
            .iter()
            .position(|(line, _)| line.is_empty())
            .map_or(retained.len(), |index| index + 1);
        // The sources are deck-wide: they belong to the design's own netlist.
        let written_for = self.cell_origin();
        let mut section = Vec::with_capacity(directives.len() * 2 + 2);
        section.push("* Verilog-A sources".to_owned());
        section.extend(
            directives
                .into_values()
                .flat_map(|(_, origin, line)| origin.into_iter().chain([line])),
        );
        section.push(String::new());
        retained.splice(
            insertion..insertion,
            section.into_iter().map(|line| (line, written_for.clone())),
        );
        self.lines.set_pairs(retained);
    }
}

/// Whether `line` is the `* lib/cell/view (module name)` comment written above
/// a Verilog-A source line.
fn is_veriloga_origin_comment(line: &str) -> bool {
    line.trim_start()
        .strip_prefix("* ")
        .is_some_and(|comment| comment.contains(" (module ") && comment.ends_with(')'))
}

fn parse_veriloga_directive(line: &str) -> Option<(String, Option<String>)> {
    let (command, remainder) = take_token(line)?;
    if !command.eq_ignore_ascii_case(".veriloga") {
        return None;
    }
    let (path, remainder) = take_token(remainder)?;
    let remainder = remainder.trim();
    if remainder.is_empty() {
        return Some((path.to_owned(), None));
    }
    let (model, trailing) = take_token(remainder)?;
    trailing
        .trim()
        .is_empty()
        .then(|| (path.to_owned(), Some(model.to_owned())))
}

fn take_token(input: &str) -> Option<(&str, &str)> {
    let input = input.trim_start();
    let first = input.chars().next()?;
    if matches!(first, '\'' | '"') {
        // As the deck lexer reads it: to the next quote of its kind, with a
        // backslash kept as a Windows separator.
        let quoted = &input[first.len_utf8()..];
        let end = quoted.find(first)?;
        return Some((&quoted[..end], &quoted[end + first.len_utf8()..]));
    }
    let end = input.find(char::is_whitespace).unwrap_or(input.len());
    (end > 0).then_some((&input[..end], &input[end..]))
}

fn remove_empty_library_include_sections(lines: &mut Vec<(String, WrittenLine)>) {
    // Masters strip blank lines before their cards are appended. The next
    // blank can be after the entire .subckt, so never drain through it. An
    // emptied heading owns at most the blank immediately following it.
    let mut kept = 0;
    let mut index = 0;
    while index < lines.len() {
        if lines[index].0.trim() == "* Library includes" {
            let next = lines.get(index + 1).map(|(text, _)| text.as_str());
            let command = next
                .and_then(|line| line.split_whitespace().next())
                .unwrap_or("");
            if ![".include", ".inc", ".lib"]
                .iter()
                .any(|name| command.eq_ignore_ascii_case(name))
            {
                index += 1 + usize::from(next == Some(""));
                continue;
            }
        }
        lines.swap(index, kept);
        kept += 1;
        index += 1;
    }
    lines.truncate(kept);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hierarchical_veriloga_directives_are_hoisted_and_deduplicated_once() {
        let schematic = rspice_design::schematic::owned::Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        generator.lines = WrittenLines::from(vec![
            "* RSpice Netlist".to_owned(),
            String::new(),
            "* Library includes".to_owned(),
            ".VERILOGA \"__rspice_project__/exact/model.va\" owned".to_owned(),
            String::new(),
            ".subckt child p n".to_owned(),
            "* Library includes".to_owned(),
            ".veriloga \"__rspice_project__/exact/model.va\" OWNED".to_owned(),
            String::new(),
            ".ends child".to_owned(),
        ]);

        generator.hoist_veriloga_directives();

        assert!(generator.errors.is_empty(), "{:?}", generator.errors);
        assert_eq!(
            generator
                .lines
                .iter()
                .filter(|line| line
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with(".veriloga"))
                .count(),
            1
        );
        let directive = generator
            .lines
            .iter()
            .position(|line| {
                line.trim_start()
                    .to_ascii_lowercase()
                    .starts_with(".veriloga")
            })
            .unwrap();
        let subcircuit = generator
            .lines
            .iter()
            .position(|line| line.starts_with(".subckt"))
            .unwrap();
        assert!(directive < subcircuit);
        assert!(
            !generator
                .lines
                .iter()
                .any(|line| line == "* Library includes")
        );
    }

    #[test]
    fn a_veriloga_source_line_is_headed_by_the_cell_and_module_it_serves() {
        let mut schematic = rspice_design::schematic::owned::Schematic::default();
        let mut binding = rspice_design::schematic::component::LibraryCellInstance::new(
            "work", "ota", "veriloga",
        );
        binding.source_path = Some(std::path::PathBuf::from("C:/models/ota.va"));
        binding.module_name = Some("ota_core_1a2b3c4d".to_owned());
        binding.set_source_module("ota_core");
        binding.terminal_order = vec!["p".to_owned(), "n".to_owned()];
        binding.interface_bound = true;
        schematic.document_mut_for_test().components.push(
            rspice_design::schematic::component::Component::new(
                1,
                rspice_design::schematic::component_type::ComponentType::CellInstance,
                rspice_design_model::Point::origin(),
            )
            .with_library_cell(binding),
        );
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());

        generator.generate_library_view_includes();
        generator.hoist_veriloga_directives();

        assert!(generator.errors.is_empty(), "{:?}", generator.errors);
        let directive = generator
            .lines
            .iter()
            .position(|line| line.starts_with(".VERILOGA"))
            .expect("the source line is written");
        assert_eq!(
            generator.lines[directive - 1],
            "* work/ota/veriloga (module ota_core)"
        );
        assert_eq!(
            generator.lines[directive],
            ".VERILOGA \"C:/models/ota.va\" ota_core_1a2b3c4d"
        );
    }

    /// The source a binding names decides its line, not its view's name: a
    /// Verilog or Verilog-AMS module under any view name loads with
    /// `.VERILOGA`, as a project bundle's key does, and a SPICE file with
    /// `.include`.
    #[test]
    fn a_verilog_family_source_loads_as_hdl_whatever_its_view_is_called() {
        let mut schematic = rspice_design::schematic::owned::Schematic::default();
        for (id, (view, source)) in [
            ("behavioral", "C:/models/mix.vams"),
            ("verilog", "__rspice_project__/p/b/d/m/inv.v"),
            ("veriloga", "C:/models/cells.sp"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut binding = rspice_design::schematic::component::LibraryCellInstance::new(
                "work",
                format!("cell{id}"),
                view,
            );
            binding.source_path = Some(std::path::PathBuf::from(source));
            binding.module_name = Some(format!("module{id}"));
            binding.terminal_order = vec!["a".to_owned(), "y".to_owned()];
            binding.interface_bound = true;
            schematic.document_mut_for_test().components.push(
                rspice_design::schematic::component::Component::new(
                    u64::try_from(id).unwrap_or_default() + 1,
                    rspice_design::schematic::component_type::ComponentType::CellInstance,
                    rspice_design_model::Point::origin(),
                )
                .with_library_cell(binding),
            );
        }
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());

        generator.generate_library_view_includes();

        assert!(generator.errors.is_empty(), "{:?}", generator.errors);
        for line in [
            ".VERILOGA \"C:/models/mix.vams\" module0",
            ".VERILOGA \"__rspice_project__/p/b/d/m/inv.v\" module1",
            ".include \"C:/models/cells.sp\"",
        ] {
            assert!(
                generator.lines.iter().any(|written| written == line),
                "{line} in {:#?}",
                generator.lines
            );
        }
    }

    #[test]
    fn a_master_without_blank_lines_keeps_the_cards_after_its_hoisted_source() {
        let schematic = rspice_design::schematic::owned::Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        generator.lines = WrittenLines::from(vec![
            "* RSpice Netlist".into(),
            String::new(),
            ".subckt child p n".into(),
            "* Library includes".into(),
            ".VERILOGA \"models/ota.va\" ota_1".into(),
            "X1 p n ota_1".into(),
            ".ends child".into(),
        ]);
        generator.hoist_veriloga_directives();
        let text = generator.lines.join("\n");
        assert!(
            text.contains(".subckt child p n\nX1 p n ota_1\n.ends child"),
            "{text}"
        );
    }

    #[test]
    fn a_hoisted_source_keeps_one_comment_however_many_subcircuits_named_it() {
        let schematic = rspice_design::schematic::owned::Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        generator.lines = WrittenLines::from(vec![
            "* RSpice Netlist".to_owned(),
            String::new(),
            "* Library includes".to_owned(),
            "* work/ota/veriloga (module ota)".to_owned(),
            ".VERILOGA \"models/ota.va\" ota_1".to_owned(),
            String::new(),
            ".subckt child p n".to_owned(),
            "* Library includes".to_owned(),
            "* work/ota/veriloga (module ota)".to_owned(),
            ".VERILOGA \"models/ota.va\" ota_1".to_owned(),
            String::new(),
            ".ends child".to_owned(),
        ]);

        generator.hoist_veriloga_directives();

        assert_eq!(
            generator
                .lines
                .iter()
                .filter(|line| line.as_str() == "* work/ota/veriloga (module ota)")
                .count(),
            1,
            "{:#?}",
            generator.lines
        );
    }

    #[test]
    fn conflicting_module_selections_fail_closed() {
        let schematic = rspice_design::schematic::owned::Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        generator.lines = WrittenLines::from(vec![
            "* RSpice Netlist".to_owned(),
            String::new(),
            ".veriloga \"models/device core.va\" first".to_owned(),
            ".veriloga \"models/device core.va\" second".to_owned(),
        ]);

        generator.hoist_veriloga_directives();

        assert_eq!(generator.errors.len(), 1);
        assert!(generator.errors[0].contains("conflicting module selections"));
    }
}

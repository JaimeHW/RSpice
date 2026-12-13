//! Find in all files: a search the find bar asks of the page, run over
//! every file of the Verilog-A source in front, each match one row of the
//! References page of the bottom dock.

use crate::state::{ProjectSourceBundle, find_all_in_source_bounded};
use crate::workbench::MessageId;
use crate::workbench::WorkbenchSession;
use crate::workbench::state::{SourceReference, SourceReferences};
use crate::workbench::text_editor::virtual_text_editor::FindInFiles;

/// Every match of `search` in each file of `bundle`, its main file first,
/// listed on the References page, and the count said on the status bar.
/// The build profile is not searched: it is settings, not source.
pub fn list_matches_in_bundle(
    wb: &mut WorkbenchSession,
    bundle: &ProjectSourceBundle,
    search: &FindInFiles,
) {
    let rows = matches_in_bundle(bundle, search);
    let files = rows
        .iter()
        .map(|row| crate::state::project_source_path_key(&row.logical_path))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let messages = wb.messages();
    let count = rows.len();
    if count > 0 {
        wb.show_references(SourceReferences::matches(
            search.query.clone(),
            bundle.id(),
            bundle.revision().get(),
            rows,
        ));
    }
    wb.prompt(match count {
        0 => messages.format(MessageId::SourceNoMatches, &[("name", &search.query)]),
        count => messages.format(
            MessageId::SourceMatchesFound,
            &[
                (
                    "matches",
                    &messages.counted(
                        count,
                        MessageId::EditorFindOneMatch,
                        MessageId::EditorFindMatches,
                    ),
                ),
                ("name", &search.query),
                (
                    "files",
                    &messages.counted(files, MessageId::CountOneFile, MessageId::CountFiles),
                ),
            ],
        ),
    });
}

/// The matches of `search` in each file of `bundle`, as References rows.
fn matches_in_bundle(bundle: &ProjectSourceBundle, search: &FindInFiles) -> Vec<SourceReference> {
    let root = bundle.root().logical_path();
    let paths = std::iter::once(root).chain(
        bundle
            .files()
            .iter()
            .map(crate::state::ProjectSourceFile::logical_path)
            .filter(|path| {
                !crate::state::project_source_paths_equal(path, root)
                    && !bundle.is_build_profile(path)
            }),
    );
    matches_in_files(
        paths.filter_map(|path| bundle.file_content(path).map(|text| (path, text))),
        search,
    )
}

/// The matches of `search` in each of `files`, a path and its text, in
/// their order.
fn matches_in_files<'a>(
    files: impl Iterator<Item = (&'a str, &'a str)>,
    search: &FindInFiles,
) -> Vec<SourceReference> {
    let mut rows = Vec::new();
    for (path, text) in files {
        let Ok(found) = find_all_in_source_bounded(text, &search.query, search.options, usize::MAX)
        else {
            continue;
        };
        let (mut line, mut counted) = (0, 0);
        for found in found.matches() {
            let start = found.byte_range().start;
            line += text[counted..start].matches('\n').count();
            counted = start;
            let line_start = text[..start].rfind('\n').map_or(0, |newline| newline + 1);
            let line_end = text[start..]
                .find('\n')
                .map_or(text.len(), |relative| start + relative);
            rows.push(SourceReference {
                logical_path: path.to_owned(),
                include: None,
                line: line + 1,
                column: text[line_start..start].chars().count() + 1,
                text: text[line_start..line_end].trim().to_owned(),
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::FindOptions;

    #[test]
    fn every_file_is_searched_in_order_and_each_match_placed() {
        let files = [
            (
                "amp.va",
                "`include \"stage.va\"\nmodule amp;\n  real gain;\nendmodule\n",
            ),
            (
                "stage.va",
                "module stage;\n  real gain, gain2;\nendmodule\n",
            ),
        ];
        let rows = matches_in_files(
            files.into_iter(),
            &FindInFiles {
                query: "gain".to_owned(),
                options: FindOptions {
                    whole_word: true,
                    ..FindOptions::default()
                },
            },
        );
        let places = rows
            .iter()
            .map(|row| {
                (
                    row.logical_path.as_str(),
                    row.line,
                    row.column,
                    row.text.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            places,
            [
                ("amp.va", 3, 8, "real gain;"),
                ("stage.va", 2, 8, "real gain, gain2;"),
            ]
        );
    }
}

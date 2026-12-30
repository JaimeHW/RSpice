//! Names files as another person's computer can: by their names, without the
//! folders of this one.

use std::borrow::Cow;

use rspice_model_library::is_kept_source_path;

/// `text` with every file it names by a full path named by its file name.
#[must_use]
pub fn without_folders(text: &str) -> Cow<'_, str> {
    cut(text, |_| false)
}

/// The same, but for the names the project itself gives the files it keeps.
pub(crate) fn without_other_folders(text: &str) -> Cow<'_, str> {
    cut(text, |path| {
        is_kept_source_path(std::path::Path::new(path)) || path.contains("__rspice_")
    })
}

fn cut(text: &str, stays: impl Fn(&str) -> bool) -> Cow<'_, str> {
    // A setting that is a path and nothing else can hold spaces.
    let whole = text.trim();
    let on_a_server = whole.matches('/').count() > 3 && !whole.contains(char::is_whitespace);
    if starts_a_path(whole, on_a_server) && !whole.contains(['"', '\'', '\n', '=']) {
        return match named(whole).filter(|_| !stays(whole)) {
            Some(name) => Cow::Owned(text.replacen(whole, name, 1)),
            None => Cow::Borrowed(text),
        };
    }
    let mut written = String::new();
    let mut kept = 0;
    let mut before = None;
    let mut skip_to = 0;
    for (at, letter) in text.char_indices() {
        let starts = before.is_none_or(|letter: char| {
            letter.is_whitespace() || matches!(letter, '"' | '\'' | '=' | '(' | ',' | '<')
        });
        if at >= skip_to
            && starts
            && starts_a_path(&text[at..], matches!(before, Some('"' | '\'' | '=')))
        {
            let rest = &text[at..];
            let line = rest.find(['\n', '\r']).unwrap_or(rest.len());
            let end = match before {
                Some(quote @ ('"' | '\'')) => rest[..line].find(quote),
                _ => None,
            }
            .unwrap_or_else(|| bare_path(&rest[..line]));
            skip_to = at + end;
            if let Some(name) = named(&rest[..end]).filter(|_| !stays(&rest[..end])) {
                written.push_str(&text[kept..at]);
                written.push_str(name);
                kept = skip_to;
            }
        }
        before = Some(letter);
    }
    if kept == 0 {
        return Cow::Borrowed(text);
    }
    written.push_str(&text[kept..]);
    Cow::Owned(written)
}

/// Where the path that starts `line` ends when no quotation marks say so. A
/// space ends it, except within the name of a folder.
fn bare_path(line: &str) -> usize {
    let ends = |letter: char| {
        letter.is_whitespace() || matches!(letter, '"' | '\'' | ')' | ',' | ';' | '>')
    };
    let word = |from: usize| line[from..].find(ends).map_or(line.len(), |at| from + at);
    let mut end = word(0);
    // A slash alone may lead a net's path or divide.
    if line.starts_with('/') && !in_a_persons_folder(line) {
        return end;
    }
    while let Some(slash) = line[..end].rfind(['/', '\\'])
        && !line[slash..end].contains('.')
        && let Some(next) = line[end..].find(&line[slash..=slash])
        && !line[end..end + next].contains(['"', '\'', '=', '(', ')', ',', ';', '<', '>', ':'])
        && !line[..end + next].ends_with(char::is_whitespace)
    {
        end = word(end + next);
    }
    end
}

fn in_a_persons_folder(path: &str) -> bool {
    ["/home/", "/Users/", "/root/"]
        .iter()
        .any(|home| path.starts_with(home))
}

/// Puts every text of `value` through [`without_other_folders`], and every
/// name of a field.
pub(crate) fn name_files_only(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) => {
            if let Cow::Owned(named) = without_other_folders(text) {
                *text = named;
            }
        }
        Value::Array(values) => values.iter_mut().for_each(name_files_only),
        Value::Object(fields) => {
            let full: Vec<String> = (fields.keys())
                .filter(|name| matches!(without_other_folders(name), Cow::Owned(_)))
                .cloned()
                .collect();
            for name in full {
                if let Some(held) = fields.remove(&name) {
                    fields.insert(without_other_folders(&name).into_owned(), held);
                }
            }
            fields.values_mut().for_each(name_files_only);
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Two slashes start a comment, or, where a `value` stands, a file of another
/// computer.
fn starts_a_path(text: &str, value: bool) -> bool {
    let bytes = text.as_bytes();
    let drive = bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let share = text.starts_with(r"\\") && bytes.len() > 3 && bytes[2] != b'\\';
    let root =
        bytes.first() == Some(&b'/') && bytes.get(1).is_some_and(|next| value || next != &b'/');
    drive || share || root || text.starts_with("~/")
}

/// The file name of the full path `path`. `None` for what only looks like
/// one.
fn named(path: &str) -> Option<&str> {
    let slashed = path.starts_with('/');
    let folder = path.trim_end_matches(['/', '\\']);
    let (_, name) = folder.rsplit_once(['/', '\\'])?;
    // A slash also leads a net's path in some tools and divides in others:
    // a file has an extension, or lies in a person's folder.
    let is_file = !slashed
        || (folder.matches('/').count() > 1 && name.contains('.'))
        || in_a_persons_folder(path);
    (is_file && !name.is_empty() && !name.ends_with(':')).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_path_becomes_the_name_of_its_file_and_nothing_else_changes() {
        for (text, named) in [
            (
                ".lib \"C:\\Users\\Ann Lee\\kit\\nmos.lib\" tt\n.include /home/ann/a.inc\n",
                ".lib \"nmos.lib\" tt\n.include a.inc\n",
            ),
            (
                "V1 in 0 PWL FILE='//server/share/step.csv'",
                "V1 in 0 PWL FILE='step.csv'",
            ),
            (
                r"V1 in 0 PWL FILE='\\server\share\step.csv' R=1",
                "V1 in 0 PWL FILE='step.csv' R=1",
            ),
            (
                "V1 in 0 PWL FILE=//server/share/step.csv R=1",
                "V1 in 0 PWL FILE=step.csv R=1",
            ),
            ("//server/share/step.csv", "step.csv"),
            ("assign a =// see b/c.v", "assign a =// see b/c.v"),
            (r"C:\Users\Ann Lee\pad 2.s2p", "pad 2.s2p"),
            ("file=~/models/x.lib, next", "file=x.lib, next"),
            (
                r"file=C:\Users\Ann van Lee\kit\r.csv tc=1",
                "file=r.csv tc=1",
            ),
            (".include /home/ann lee/a.inc", ".include a.inc"),
            (r".lib C:\kit\a.lib D:\kit\b.lib", ".lib a.lib b.lib"),
            (r"* from D:\work with a/b = 2", "* from work with a/b = 2"),
            (
                "`include \"D:/va/disciplines.h\"",
                "`include \"disciplines.h\"",
            ),
            ("B1 out 0 V={V(a) / V(b) /2}", "B1 out 0 V={V(a) / V(b) /2}"),
            (".save /X1/net3 v(/top/a)", ".save /X1/net3 v(/top/a)"),
            ("// comment /* text */", "// comment /* text */"),
            ("models/nmos.lib", "models/nmos.lib"),
            (
                "/rspice-browser/model-sources/ab12/x.lib",
                "/rspice-browser/model-sources/ab12/x.lib",
            ),
        ] {
            assert_eq!(without_other_folders(text), named);
        }
    }

    #[test]
    fn a_page_names_no_folder_at_all() {
        let kept = "/rspice-browser/model-sources/ab12/x.lib";
        assert_eq!(without_folders(kept), "x.lib");
    }

    #[test]
    fn every_text_of_a_value_is_named_and_so_is_every_field() {
        let mut value = serde_json::json!({
            "C:\\work\\a.lib": [1, "/Users/ann/b.lib", {"text": "* D:\\c.cir made this"}],
        });
        name_files_only(&mut value);
        assert_eq!(
            value,
            serde_json::json!({"a.lib": [1, "b.lib", {"text": "* c.cir made this"}]})
        );
    }
}

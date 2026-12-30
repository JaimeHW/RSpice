//! What a Console message carries when it leaves the reader's screen.
//!
//! The support bundle and the diagnostic folder's session log both write the
//! Console's messages to a file someone else may read, so both pass them
//! through one function: the reader's home directory becomes `<HOME>`, and a
//! message is bounded in length.

/// The longest message text kept, in bytes.
const MAX_MESSAGE_BYTES: usize = 2_048;

/// `message` as it may be shared: `home` replaced by `<HOME>` in every
/// spelling of the path, and the text cut at [`MAX_MESSAGE_BYTES`] on a
/// character boundary.
pub fn redact_log_message(message: &str, home: Option<&str>) -> String {
    let mut redacted = home.map_or_else(
        || message.to_owned(),
        |home| without_home(message, home, cfg!(windows)),
    );
    if redacted.len() > MAX_MESSAGE_BYTES {
        let mut boundary = MAX_MESSAGE_BYTES;
        while !redacted.is_char_boundary(boundary) {
            boundary -= 1;
        }
        redacted.truncate(boundary);
        redacted.push_str("\u{2026}<truncated>");
    }
    redacted
}

const fn is_separator(character: char) -> bool {
    matches!(character, '/' | '\\')
}

/// `message` with the folder `home` written `<HOME>`, whichever slashes it is
/// spelled with, single or doubled, and in any letter case where `any_case`.
fn without_home(message: &str, home: &str, any_case: bool) -> String {
    let home = home.trim_end_matches(is_separator);
    if home.is_empty() {
        return message.to_owned();
    }
    let folders = home
        .split(is_separator)
        .enumerate()
        .filter(|(index, folder)| *index == 0 || !folder.is_empty())
        .map(|(_, folder)| folder)
        .collect::<Vec<_>>();
    let mut redacted = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(character) = rest.chars().next() {
        if let Some(after) = after_home(rest, &folders, any_case) {
            redacted.push_str("<HOME>");
            rest = after;
        } else {
            redacted.push(character);
            rest = &rest[character.len_utf8()..];
        }
    }
    redacted
}

/// What follows the home folder in `text`, where `text` starts with it. A
/// longer name that starts as its last folder does is another folder.
fn after_home<'a>(text: &'a str, folders: &[&str], any_case: bool) -> Option<&'a str> {
    let mut rest = text;
    for (index, folder) in folders.iter().enumerate() {
        if index > 0 {
            let after = rest.trim_start_matches(is_separator);
            if after.len() == rest.len() {
                return None;
            }
            rest = after;
        }
        rest = after_name(rest, folder, any_case)?;
    }
    let mut next = rest.chars();
    let longer = match next.next() {
        Some('.') => next.next().is_some_and(char::is_alphanumeric),
        Some(character) => character.is_alphanumeric() || matches!(character, '_' | '-'),
        None => false,
    };
    (!longer).then_some(rest)
}

fn after_name<'a>(text: &'a str, name: &str, any_case: bool) -> Option<&'a str> {
    let mut rest = text.chars();
    for expected in name.chars() {
        let held = rest.next()?;
        if held != expected && !(any_case && held.to_lowercase().eq(expected.to_lowercase())) {
            return None;
        }
    }
    Some(rest.as_str())
}

/// The reader's home directory, as the text [`redact_log_message`] replaces.
pub fn home_directory() -> Option<String> {
    dirs::home_dir().map(|path| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_loses_the_home_directory_and_keeps_utf8_boundaries_when_cut() {
        let text = format!(r"C:\Users\James\project\deck.sp {}", "μ".repeat(2_100));
        let redacted = redact_log_message(&text, Some(r"C:\Users\James"));
        assert!(redacted.starts_with(r"<HOME>\project\deck.sp"));
        assert!(redacted.ends_with("\u{2026}<truncated>"));
        assert!(redacted.is_char_boundary(redacted.len()));
    }

    #[test]
    fn every_spelling_of_the_home_directory_is_removed() {
        let windows = |text| without_home(text, r"C:\Users\Jane", true);
        assert_eq!(windows("read C:/Users/Jane/a.sp"), "read <HOME>/a.sp");
        assert_eq!(windows(r"c:\users\jane\a.sp"), r"<HOME>\a.sp");
        assert_eq!(
            windows(r#"{"path":"C:\\Users\\Jane\\a.sp"}"#),
            r#"{"path":"<HOME>\\a.sp"}"#
        );
        assert_eq!(windows(r"in 'C:\Users\Jane'."), "in '<HOME>'.");
        assert_eq!(windows(r"kept in C:\Users\Jane."), "kept in <HOME>.");

        let unix = |text| without_home(text, "/Users/jane/", false);
        assert_eq!(
            unix("/Users/jane/a.sp and /Users/jane"),
            "<HOME>/a.sp and <HOME>"
        );
    }

    #[test]
    fn a_folder_that_only_starts_like_the_home_directory_is_left_whole() {
        for text in [
            r"C:\Users\Janet\a.sp",
            r"C:\Users\Jane.old",
            r"C:\Users\Jane-2\a",
        ] {
            assert_eq!(without_home(text, r"C:\Users\Jane", true), text);
        }
        for text in ["/Users/janet/a.sp", "/users/jane/a.sp"] {
            assert_eq!(without_home(text, "/Users/jane", false), text);
        }
        assert_eq!(without_home("/a/b", "/", false), "/a/b");
    }
}

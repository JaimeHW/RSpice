//! The named devices RSpice ships, one for each part number.
//!
//! A device has a folder of its own, `models/spice/parts/GROUP/NAME/`, with
//! its model in `NAME.lib` and its page in `record.json`: its maker, the codes
//! it is ordered by, its data sheet and its ratings. Both are compiled in, so
//! every platform has the same library. A run needs the models alone, so the
//! pages are a list of their own, which a program that shows none leaves out.

/// The model of one named device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamedPart {
    /// The part number, which is the name the model gives itself.
    pub name: &'static str,
    /// The kind of device, which is the folder its own folder stands in.
    pub group: &'static str,
    /// The file as it ships: a comment that says what the device is, then its
    /// model.
    pub text: &'static str,
}

impl NamedPart {
    /// The device's model as one logical line, its continuation lines joined
    /// and its comment left out.
    #[must_use]
    pub fn card(&self) -> String {
        let mut card = String::new();
        for line in self.text.lines().filter(|line| !line.starts_with('*')) {
            match line.strip_prefix('+') {
                Some(more) => {
                    card.push(' ');
                    card.push_str(more.trim());
                }
                None => card.push_str(line.trim()),
            }
        }
        card
    }

    /// The device's model as its file has it, without the comment above it.
    #[must_use]
    pub fn model(&self) -> &'static str {
        model_in(self.text)
    }

    /// The type the device's model is a card of: a kind of semiconductor, or
    /// the functional part the device runs on.
    #[must_use]
    pub fn model_type(&self) -> &'static str {
        self.text
            .lines()
            .find(|line| !line.starts_with('*'))
            .and_then(|card| card.split([' ', '(']).nth(2))
            .unwrap_or_default()
    }
}

/// The model in a device's `text`, without the comment above it. A device is
/// what its model says: a new comment does not make it another one.
#[must_use]
pub fn model_in(text: &str) -> &str {
    let comment = (text.split_inclusive('\n'))
        .take_while(|line| line.starts_with('*') || line.trim().is_empty())
        .map(str::len)
        .sum::<usize>();
    text[comment..].trim_end()
}

/// Compile in the two files of each device of the list.
macro_rules! named_parts {
    ($($group:literal / $name:literal),* $(,)?) => {
        /// Every named device's model, in the order the library lists them.
        pub const NAMED_PARTS: &[NamedPart] = &[$(NamedPart {
            name: $name,
            group: $group,
            text: include_str!(concat!(
                "../../../../models/spice/parts/", $group, "/", $name, "/", $name, ".lib"
            )),
        }),*];

        /// Every named device's page, as `record.json` holds it, beside its
        /// name and in the order of [`NAMED_PARTS`].
        pub const NAMED_PART_RECORDS: &[(&str, &str)] = &[$((
            $name,
            include_str!(concat!(
                "../../../../models/spice/parts/", $group, "/", $name, "/record.json"
            )),
        )),*];
    };
}

named_parts! {
    "bipolar" / "2N3904",
    "bipolar" / "2N3906",
    "diodes" / "1N4001",
    "diodes" / "1N4002",
    "diodes" / "1N4003",
    "diodes" / "1N4004",
    "diodes" / "1N4005",
    "diodes" / "1N4006",
    "diodes" / "1N4007",
    "diodes" / "1N4148",
    "diodes" / "1N4733A",
    "diodes" / "1N5817",
    "diodes" / "1N5818",
    "diodes" / "1N5819",
    "diodes" / "1N5820",
    "diodes" / "1N5821",
    "diodes" / "1N5822",
    "mosfets" / "2N7002",
    "regulators" / "LM317",
}

/// The named device called `name`, compared without regard to case, as SPICE
/// compares model names.
#[must_use]
pub fn named_part(name: &str) -> Option<&'static NamedPart> {
    NAMED_PARTS
        .iter()
        .find(|part| part.name.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    /// A folder the list leaves out would ship nothing, and nobody would see
    /// that it is missing.
    #[test]
    fn the_list_names_every_folder_of_the_library() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/spice/parts");
        let folders = |path: &Path| {
            std::fs::read_dir(path)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
                .map(|entry| entry.expect("the folder reads").file_name())
                .map(|name| name.into_string().expect("a plain name"))
                .collect::<Vec<_>>()
        };
        let on_disk = folders(&root)
            .into_iter()
            .flat_map(|group| {
                folders(&root.join(&group))
                    .into_iter()
                    .map(move |name| format!("{group}/{name}"))
            })
            .collect::<BTreeSet<_>>();
        let listed = NAMED_PARTS
            .iter()
            .map(|part| format!("{}/{}", part.group, part.name))
            .collect::<BTreeSet<_>>();
        assert_eq!(listed, on_disk);
        assert_eq!(listed.len(), NAMED_PARTS.len(), "a device is listed twice");
    }

    #[test]
    fn a_file_says_what_its_device_is_and_defines_it_alone() {
        for part in NAMED_PARTS {
            assert!(part.text.starts_with("* "), "{}", part.name);
            let card = part.card();
            let words = card.split_whitespace().collect::<Vec<_>>();
            assert_eq!(&words[..2], [".model", part.name], "{card}");
            assert_eq!(words[2].split('(').next(), Some(part.model_type()));
            assert!(!part.model_type().is_empty(), "{card}");
            let begun = part
                .text
                .lines()
                .filter(|line| !line.starts_with(['*', '+']))
                .count();
            assert_eq!(begun, 1, "{} holds one model", part.name);
            assert!(named_part(&part.name.to_ascii_lowercase()).is_some());
        }
        assert_eq!(named_part("1N4149"), None);
    }
}

//! The file an imported symbol is drawn from, and the names its pins take.

use super::*;

impl ImportedGraphicSource {
    pub(super) fn validate(&self) -> Result<(), SymbolDefinitionError> {
        if self.source.len() > MAX_IMPORTED_GRAPHIC_BYTES {
            return Err(SymbolDefinitionError::Import(format!(
                "{} is larger than the {MAX_IMPORTED_GRAPHIC_BYTES} bytes a symbol's file may have",
                self.source_name
            )));
        }
        Ok(())
    }
}

/// The portable spelling of a terminal an imported symbol names. A name a
/// terminal can hold is itself; otherwise `+` reads `p` and `-` reads `n`
/// as their own words (`In+` is `In_p`, `+IN` is `p_IN`, `V-` is `V_n`), any
/// other character is a word break, and a leading digit gains a `p`.
pub fn portable_terminal_name(name: &str) -> String {
    let name = name.trim();
    if validate_key(name).is_ok() {
        return name.to_owned();
    }
    let mut spelled = String::with_capacity(name.len() + 4);
    for character in name.chars() {
        match character {
            '+' => spelled.push_str("_p_"),
            '-' => spelled.push_str("_n_"),
            character if character.is_ascii_alphanumeric() => spelled.push(character),
            _ => spelled.push('_'),
        }
    }
    let mut portable = spelled
        .split('_')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if portable.is_empty() || portable.starts_with(|character: char| character.is_ascii_digit()) {
        portable.insert(0, 'p');
    }
    portable
}

//! A bounded reader for the parenthesized SDF exchange syntax. Consume one
//! cell at a time so that a whole-design file does not need a second tree.

pub(super) struct Form<'a> {
    pub line: usize,
    pub item: Item<'a>,
}

pub(super) enum Item<'a> {
    Word(&'a str),
    Quoted(&'a str),
    List(Vec<Form<'a>>),
}

impl<'a> Form<'a> {
    pub fn word(&self) -> Result<&'a str, String> {
        match self.item {
            Item::Word(word) => Ok(word),
            _ => Err(format!(
                "line {}: expected an SDF identifier or number",
                self.line
            )),
        }
    }

    pub fn list(&self) -> Result<&[Form<'a>], String> {
        match &self.item {
            Item::List(items) => Ok(items),
            _ => Err(format!("line {}: expected '('", self.line)),
        }
    }

    pub fn parts(&self) -> Result<(&'a str, &[Form<'a>]), String> {
        let (name, tail) = self
            .list()?
            .split_first()
            .ok_or_else(|| format!("line {}: empty SDF record", self.line))?;
        Ok((name.word()?, tail))
    }

    pub fn error(&self, detail: &str) -> String {
        format!("line {}: {detail}", self.line)
    }
}

struct Cursor<'a> {
    rest: &'a str,
    line: usize,
}

impl<'a> Cursor<'a> {
    fn skip(&mut self, bytes: usize) {
        self.line += self.rest.as_bytes()[..bytes]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        self.rest = &self.rest[bytes..];
    }

    fn next(&mut self) -> Result<Option<u8>, String> {
        loop {
            let trimmed = self
                .rest
                .trim_start_matches(|c: char| c.is_ascii_whitespace());
            self.skip(self.rest.len() - trimmed.len());
            if self.rest.starts_with("//") {
                self.skip(self.rest.find('\n').unwrap_or(self.rest.len()));
            } else if let Some(comment) = self.rest.strip_prefix("/*") {
                let end = comment
                    .find("*/")
                    .ok_or_else(|| format!("line {}: unterminated SDF comment", self.line))?;
                self.skip(end + 4);
            } else {
                return Ok(self.rest.as_bytes().first().copied());
            }
        }
    }

    fn form(&mut self, depth: usize) -> Result<Form<'a>, String> {
        let token = self.next()?;
        let line = self.line;
        let item = match token {
            Some(b'(') => {
                if depth >= 32 {
                    return Err(format!("line {line}: SDF records nested too deeply"));
                }
                self.skip(1);
                let mut children = Vec::new();
                while self.next()? != Some(b')') {
                    children.push(self.form(depth + 1)?);
                }
                self.skip(1);
                Item::List(children)
            }
            Some(b'"') => {
                self.skip(1);
                let mut escaped = false;
                let end = self
                    .rest
                    .bytes()
                    .position(|b| {
                        let done = !escaped && b == b'"';
                        escaped = !escaped && b == b'\\';
                        done
                    })
                    .ok_or_else(|| format!("line {line}: unterminated SDF string"))?;
                let value = &self.rest[..end];
                self.skip(end + 1);
                Item::Quoted(value)
            }
            Some(b')') | None => return Err(format!("line {line}: unexpected end of SDF record")),
            _ => {
                let n = self
                    .rest
                    .bytes()
                    .position(|b| b.is_ascii_whitespace() || matches!(b, b'(' | b')' | b'"'))
                    .unwrap_or(self.rest.len());
                let text = &self.rest[..n];
                self.skip(n);
                Item::Word(text)
            }
        };
        Ok(Form { line, item })
    }
}

pub(super) fn records<'a>(
    source: &'a str,
    mut visit: impl FnMut(Form<'a>) -> Result<(), String>,
) -> Result<(), String> {
    let mut input = Cursor {
        rest: source,
        line: 1,
    };
    if input.next()? != Some(b'(') {
        return Err(format!("line {}: expected (DELAYFILE ...)", input.line));
    }
    input.skip(1);
    let name = input.form(0)?;
    if !name.word()?.eq_ignore_ascii_case("DELAYFILE") {
        return Err(name.error("expected DELAYFILE"));
    }
    while input.next()? != Some(b')') {
        visit(input.form(1)?)?;
    }
    input.skip(1);
    if input.next()?.is_some() {
        return Err(format!(
            "line {}: extra input following DELAYFILE",
            input.line
        ));
    }
    Ok(())
}

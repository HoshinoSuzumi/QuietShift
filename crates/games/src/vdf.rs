use std::path::Path;

/// A node in a Valve KeyValues (VDF / ACF) document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VdfValue {
    String(String),
    Table(Vec<(String, VdfValue)>),
}

impl VdfValue {
    /// Case-insensitive lookup in a `Table`.
    pub(crate) fn get(&self, key: &str) -> Option<&VdfValue> {
        let entries = self.as_table()?;
        entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            VdfValue::String(s) => Some(s.as_str()),
            VdfValue::Table(_) => None,
        }
    }

    pub(crate) fn as_table(&self) -> Option<&[(String, VdfValue)]> {
        match self {
            VdfValue::Table(entries) => Some(entries.as_slice()),
            VdfValue::String(_) => None,
        }
    }
}

/// Read and parse a VDF/ACF file from disk, handling UTF-8, UTF-8 BOM, and UTF-16 LE BOM.
pub(crate) fn parse_file(path: &Path) -> Option<VdfValue> {
    let bytes = std::fs::read(path).ok()?;
    let text = decode_text(&bytes);
    parse(&text)
}

/// Decode text bytes with UTF-8 BOM or UTF-16 LE BOM tolerance.
pub(crate) fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len() >= 2 {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_le_bytes(chunk))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(slice).into_owned()
}

/// Parse a Valve KeyValues (VDF / ACF) document into a root `VdfValue::Table`.
pub(crate) fn parse(input: &str) -> Option<VdfValue> {
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut parser = Parser::new(input);
    let entries = parser.parse_table(false)?;
    Some(VdfValue::Table(entries))
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(ch) = self.peek() {
                if ch.is_whitespace() {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.rest().starts_with("//") {
                while let Some(ch) = self.bump() {
                    if ch == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn parse_table(&mut self, expect_closing_brace: bool) -> Option<Vec<(String, VdfValue)>> {
        let mut entries = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                None => {
                    return if expect_closing_brace {
                        // Tolerate truncated trailing brace if we already parsed entries.
                        Some(entries)
                    } else {
                        Some(entries)
                    };
                }
                Some('}') => {
                    if expect_closing_brace {
                        self.bump();
                        return Some(entries);
                    } else {
                        // Unexpected stray brace at top-level; stop gracefully.
                        return Some(entries);
                    }
                }
                Some('{') => {
                    // Malformed anonymous block; skip cleanly.
                    self.bump();
                    let _ = self.parse_table(true);
                }
                Some(_) => {
                    let key = self.parse_atom()?;
                    self.skip_ws_and_comments();
                    match self.peek() {
                        Some('{') => {
                            self.bump();
                            let table = self.parse_table(true)?;
                            entries.push((key, VdfValue::Table(table)));
                        }
                        Some('}') | None => {
                            // Key without value; ignore malformed entry.
                            if expect_closing_brace && self.peek() == Some('}') {
                                self.bump();
                            }
                            return Some(entries);
                        }
                        Some(_) => {
                            let val = self.parse_atom()?;
                            entries.push((key, VdfValue::String(val)));
                        }
                    }
                }
            }
        }
    }

    fn parse_atom(&mut self) -> Option<String> {
        self.skip_ws_and_comments();
        match self.peek()? {
            '"' => self.parse_quoted(),
            _ => self.parse_unquoted(),
        }
    }

    fn parse_quoted(&mut self) -> Option<String> {
        if self.bump() != Some('"') {
            return None;
        }
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '"' => return Some(out),
                '\\' => match self.bump() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => {
                        // Preserve unrecognized escapes (e.g. unescaped Windows path segments).
                        out.push('\\');
                        out.push(other);
                    }
                    None => {
                        out.push('\\');
                        return Some(out);
                    }
                },
                other => out.push(other),
            }
        }
        Some(out)
    }

    fn parse_unquoted(&mut self) -> Option<String> {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() || ch == '{' || ch == '}' || ch == '"' {
                break;
            }
            self.bump();
        }
        if self.pos == start {
            None
        } else {
            Some(self.src[start..self.pos].to_string())
        }
    }
}

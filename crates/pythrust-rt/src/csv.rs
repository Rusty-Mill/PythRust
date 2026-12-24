//! CSV (card #1916, D248): CPython's `excel` dialect, `QUOTE_MINIMAL`,
//! with a delimiter and a quote character of the program's choosing.
//! Safe and free of the C ABI, so the compiler includes this file too
//! (its `lib.rs`): one source for both backends, as [`crate::textio`].
//!
//! The reader is CPython 3.13's state machine (`Modules/_csv.c`,
//! `parse_process_char`) run over text read whole: a row ends where the
//! machine returns to its start, so a quoted field spans lines, a doubled
//! quote is a literal one, an unterminated quoted field ends at the end
//! of the text, and an empty line is the empty row.

/// A dialect: the excel one with these two characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dialect {
    pub delimiter: char,
    pub quote: char,
}

impl Default for Dialect {
    fn default() -> Self {
        Dialect {
            delimiter: ',',
            quote: '"',
        }
    }
}

/// What the machine is in between characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    StartRecord,
    StartField,
    InField,
    InQuotedField,
    QuoteInQuotedField,
    EatNewline,
}

/// The end of a line, as a character no line holds.
const EOL: Option<char> = None;

/// One row being read.
struct Reader {
    dialect: Dialect,
    state: State,
    field: String,
    fields: Vec<String>,
}

impl Reader {
    fn save_field(&mut self) {
        self.fields.push(std::mem::take(&mut self.field));
    }

    /// The end of a field at `c`: a newline ends the row, `EOL` ends the
    /// line and so the row.
    fn end_field(&mut self, c: Option<char>) {
        self.save_field();
        self.state = match c {
            EOL => State::StartRecord,
            _ => State::EatNewline,
        };
    }

    /// Feeds `c`, or the end of a line.
    fn feed(&mut self, c: Option<char>) {
        let newline = matches!(c, Some('\n' | '\r'));
        let ends = newline || c == EOL;
        let State::StartRecord = self.state else {
            return self.field_char(c, ends);
        };
        if c == EOL {
            return;
        }
        if newline {
            self.state = State::EatNewline;
            return;
        }
        self.state = State::StartField;
        self.field_char(c, ends);
    }

    fn field_char(&mut self, c: Option<char>, ends: bool) {
        let d = self.dialect;
        let is = |x: char| c == Some(x);
        match self.state {
            State::StartRecord => {}
            State::StartField if ends => self.end_field(c),
            State::StartField if is(d.quote) => self.state = State::InQuotedField,
            State::StartField | State::InField if is(d.delimiter) => {
                self.save_field();
                self.state = State::StartField;
            }
            State::StartField | State::InField if ends => self.end_field(c),
            State::StartField | State::InField => {
                self.field.extend(c);
                self.state = State::InField;
            }
            State::InQuotedField if is(d.quote) => self.state = State::QuoteInQuotedField,
            State::InQuotedField => self.field.extend(c),
            State::QuoteInQuotedField if is(d.quote) => {
                self.field.push(d.quote);
                self.state = State::InQuotedField;
            }
            State::QuoteInQuotedField if is(d.delimiter) => {
                self.save_field();
                self.state = State::StartField;
            }
            State::QuoteInQuotedField if ends => self.end_field(c),
            State::QuoteInQuotedField => {
                self.field.extend(c);
                self.state = State::InField;
            }
            State::EatNewline if c == EOL => self.state = State::StartRecord,
            // Only a text read without universal newlines reaches this.
            State::EatNewline => {}
        }
    }
}

/// The rows `text` holds, each line of it ending at its `"\n"`.
pub fn parse(text: &str, dialect: Dialect) -> Vec<Vec<String>> {
    let mut r = Reader {
        dialect,
        state: State::StartRecord,
        field: String::new(),
        fields: Vec::new(),
    };
    let mut rows = Vec::new();
    for line in text.split_inclusive('\n') {
        line.chars().for_each(|c| r.feed(Some(c)));
        r.feed(EOL);
        if r.state == State::StartRecord {
            rows.push(std::mem::take(&mut r.fields));
        }
    }
    if r.state == State::InQuotedField {
        r.save_field();
        rows.push(std::mem::take(&mut r.fields));
    }
    rows
}

/// A row as CPython's `writer.writerow` writes it: fields quoted when
/// they hold the delimiter, the quote character, `"\r"` or `"\n"`, and a
/// lone empty field as `""`; the row ends in `"\r\n"`.
pub fn format_row<S: AsRef<str>>(row: &[S], dialect: Dialect) -> String {
    let Dialect { delimiter, quote } = dialect;
    let mut out = String::new();
    for (i, field) in row.iter().enumerate() {
        if i > 0 {
            out.push(delimiter);
        }
        let field = field.as_ref();
        let special = |c: char| c == delimiter || c == quote || c == '\r' || c == '\n';
        let lone_empty = row.len() == 1 && field.is_empty();
        if !lone_empty && !field.chars().any(special) {
            out.push_str(field);
            continue;
        }
        out.push(quote);
        for c in field.chars() {
            if c == quote {
                out.push(quote);
            }
            out.push(c);
        }
        out.push(quote);
    }
    out.push_str("\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<Vec<String>> {
        parse(text, Dialect::default())
    }

    fn v(r: &[&[&str]]) -> Vec<Vec<String>> {
        r.iter()
            .map(|row| row.iter().map(|s| s.to_string()).collect())
            .collect()
    }

    #[test]
    fn plain_and_quoted_fields() {
        assert_eq!(rows("a,b\n1,2\n"), v(&[&["a", "b"], &["1", "2"]]));
        assert_eq!(rows("a,\"b,c\",d"), v(&[&["a", "b,c", "d"]]));
        assert_eq!(rows("\"say \"\"hi\"\"\",x\n"), v(&[&["say \"hi\"", "x"]]));
    }

    #[test]
    fn empty_fields_and_empty_lines() {
        assert_eq!(rows("a,,b,\n"), v(&[&["a", "", "b", ""]]));
        assert_eq!(rows("\n"), v(&[&[]]));
        assert_eq!(rows("a\n\nb\n"), v(&[&["a"], &[], &["b"]]));
        assert_eq!(rows(""), v(&[]));
        assert_eq!(rows("\"\"\n"), v(&[&[""]]));
    }

    #[test]
    fn quoted_field_spans_lines() {
        assert_eq!(rows("a,\"x\ny\",b\nc\n"), v(&[&["a", "x\ny", "b"], &["c"]]));
    }

    #[test]
    fn unterminated_quote_ends_at_the_end_of_the_text() {
        assert_eq!(rows("a,\"b\nc"), v(&[&["a", "b\nc"]]));
        assert_eq!(rows("a,\""), v(&[&["a", ""]]));
    }

    #[test]
    fn text_after_a_closing_quote_continues_the_field() {
        assert_eq!(rows("\"ab\"cd,e\n"), v(&[&["abcd", "e"]]));
        assert_eq!(rows("ab\"cd\n"), v(&[&["ab\"cd"]]));
    }

    #[test]
    fn other_delimiter_and_quote() {
        let d = Dialect {
            delimiter: ';',
            quote: '\'',
        };
        assert_eq!(parse("a;'b;c';\"d\"\n", d), v(&[&["a", "b;c", "\"d\""]]));
    }

    #[test]
    fn writer_quotes_minimally() {
        let d = Dialect::default();
        assert_eq!(format_row(&["a", "b c", "1"], d), "a,b c,1\r\n");
        assert_eq!(
            format_row(&["a,b", "say \"x\""], d),
            "\"a,b\",\"say \"\"x\"\"\"\r\n"
        );
        assert_eq!(format_row(&["x\ny"], d), "\"x\ny\"\r\n");
        assert_eq!(format_row(&[""], d), "\"\"\r\n");
        assert_eq!(format_row(&["", ""], d), ",\r\n");
        assert_eq!(format_row::<&str>(&[], d), "\r\n");
    }

    #[test]
    fn writer_and_reader_round_trip() {
        let d = Dialect::default();
        let row = ["a,b", "", "q\"q", "line\nbreak"];
        assert_eq!(parse(&format_row(&row, d), d), v(&[&row]));
    }
}

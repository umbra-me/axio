//! CSV and TSV after RFC 4180: quoted fields, `""` for a quote, line breaks
//! inside quotes, and CRLF, LF or CR between records. A byte order mark is
//! skipped and invalid UTF-8 is replaced. Like most readers, a quote inside
//! a bare field is kept as text, as in `5" pipe`.
//!
//! Only the first [`BYTE_CAP`] bytes are read. Malformed input keeps the
//! rows before the bad record and reports where it is.

use super::table::{MAX_COLUMNS, MAX_ROWS};
use std::io::{self, Read};

/// Bytes read from the reader; the rest of the file is not shown.
pub const BYTE_CAP: u64 = 8 * 1024 * 1024;
/// A cell longer than this many bytes is cut.
pub const CELL_CAP: usize = 4 * 1024;
/// How much of the start the delimiter is guessed from.
const SNIFF_BYTES: usize = 64 * 1024;
const SNIFF_RECORDS: usize = 10;
const BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Debug, PartialEq, Eq)]
pub struct Malformed {
    /// The line, from 1, of the field that went wrong.
    pub line: usize,
    pub reason: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Grid {
    pub delimiter: u8,
    /// Rows as read; they may differ in length.
    pub rows: Vec<Vec<String>>,
    pub more_rows: usize,
    pub more_columns: usize,
    /// How many cells were cut at [`CELL_CAP`].
    pub cut_cells: usize,
    /// The file went on past [`BYTE_CAP`].
    pub truncated: bool,
    pub error: Option<Malformed>,
}

/// Reads at most [`BYTE_CAP`] bytes of `reader`. With no `delimiter`, picks
/// comma, tab or semicolon from the first records.
pub fn read<R: Read>(reader: R, delimiter: Option<u8>) -> io::Result<Grid> {
    let mut bytes = Vec::new();
    reader.take(BYTE_CAP + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() as u64 > BYTE_CAP;
    bytes.truncate(BYTE_CAP as usize);
    let text = bytes.strip_prefix(BOM).unwrap_or(&bytes);
    let delimiter = delimiter.unwrap_or_else(|| sniff(text));

    let mut grid = Grid {
        delimiter,
        rows: Vec::new(),
        more_rows: 0,
        more_columns: 0,
        cut_cells: 0,
        truncated,
        error: None,
    };
    let mut records = Records::new(text, delimiter, truncated);
    while let Some(record) = records.next(grid.rows.len() < MAX_ROWS) {
        match record {
            Ok(record) => {
                grid.more_columns = grid
                    .more_columns
                    .max(record.count.saturating_sub(MAX_COLUMNS));
                grid.cut_cells += record.cut;
                match record.fields {
                    Some(fields) => grid.rows.push(fields),
                    None => grid.more_rows += 1,
                }
            }
            Err(error) => {
                grid.error = Some(error);
                break;
            }
        }
    }
    Ok(grid)
}

/// The candidate that splits the first records into the same number of
/// fields, more than one; failing that, the one that splits the first
/// record most. Ties go to comma, then tab.
fn sniff(text: &[u8]) -> u8 {
    let sample = &text[..text.len().min(SNIFF_BYTES)];
    let cut = sample.len() < text.len();
    let mut best = (b',', (false, 0));
    for delimiter in *b",\t;" {
        let mut records = Records::new(sample, delimiter, cut);
        let mut counts = Vec::new();
        while counts.len() < SNIFF_RECORDS
            && let Some(Ok(record)) = records.next(false)
        {
            counts.push(record.count);
        }
        let first = counts.first().copied().unwrap_or(0);
        let score = (first > 1 && counts.iter().all(|&n| n == first), first);
        if score > best.1 {
            best = (delimiter, score);
        }
    }
    best.0
}

struct Record {
    /// The first [`MAX_COLUMNS`] fields, when they are kept.
    fields: Option<Vec<String>>,
    count: usize,
    cut: usize,
}

struct Records<'a> {
    text: &'a [u8],
    pos: usize,
    line: usize,
    delimiter: u8,
    /// The text stops at a cap, so a record running into its end is cut,
    /// not malformed.
    cut: bool,
}

enum End {
    Field,
    Record,
    Text,
}

impl<'a> Records<'a> {
    fn new(text: &'a [u8], delimiter: u8, cut: bool) -> Self {
        Records {
            text,
            pos: 0,
            line: 1,
            delimiter,
            cut,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    /// The next record; `keep` says whether to build its fields.
    fn next(&mut self, keep: bool) -> Option<Result<Record, Malformed>> {
        loop {
            if self.pos >= self.text.len() {
                return None;
            }
            let mut record = Record {
                fields: keep.then(Vec::new),
                count: 0,
                cut: 0,
            };
            let mut cell = Vec::new();
            loop {
                let (start, from) = (self.line, self.pos);
                cell.clear();
                let quoted = self.peek() == Some(b'"');
                let field = if quoted {
                    self.quoted(&mut cell, keep)
                } else {
                    Ok(self.bare(&mut cell, keep))
                };
                let (end, cut) = match field {
                    Ok(field) => field,
                    Err(_) if self.cut => return None,
                    Err(reason) => {
                        return Some(Err(Malformed {
                            line: start,
                            reason,
                        }));
                    }
                };
                if matches!(end, End::Text) && self.cut {
                    return None;
                }
                let blank = record.count == 0 && matches!(self.text[from], b'\r' | b'\n');
                if blank {
                    break;
                }
                record.count += 1;
                if let Some(fields) = &mut record.fields
                    && fields.len() < MAX_COLUMNS
                {
                    record.cut += usize::from(cut);
                    fields.push(decode(&mut cell, cut));
                }
                if !matches!(end, End::Field) {
                    return Some(Ok(record));
                }
            }
        }
    }

    fn push(cell: &mut Vec<u8>, byte: u8, keep: bool, cut: &mut bool) {
        if !keep {
            return;
        }
        if cell.len() < CELL_CAP {
            cell.push(byte);
        } else {
            *cut = true;
        }
    }

    fn bare(&mut self, cell: &mut Vec<u8>, keep: bool) -> (End, bool) {
        let mut cut = false;
        while let Some(byte) = self.peek() {
            if byte == self.delimiter || byte == b'\r' || byte == b'\n' {
                return (self.terminator(), cut);
            }
            Self::push(cell, byte, keep, &mut cut);
            self.pos += 1;
        }
        (End::Text, cut)
    }

    fn quoted(&mut self, cell: &mut Vec<u8>, keep: bool) -> Result<(End, bool), &'static str> {
        let mut cut = false;
        self.pos += 1;
        loop {
            let byte = self.peek().ok_or("a quoted field is never closed")?;
            self.pos += 1;
            if byte == b'"' {
                if self.peek() != Some(b'"') {
                    break;
                }
                self.pos += 1;
            } else if byte == b'\n' || (byte == b'\r' && self.peek() != Some(b'\n')) {
                self.line += 1;
            }
            Self::push(cell, byte, keep, &mut cut);
        }
        match self.peek() {
            None => Ok((End::Text, cut)),
            Some(byte) if byte == self.delimiter || byte == b'\r' || byte == b'\n' => {
                Ok((self.terminator(), cut))
            }
            Some(_) => Err("text after a closing quote"),
        }
    }

    /// Steps over the delimiter or line break at `pos`.
    fn terminator(&mut self) -> End {
        let byte = self.text[self.pos];
        self.pos += 1;
        if byte == self.delimiter {
            return End::Field;
        }
        if byte == b'\r' && self.peek() == Some(b'\n') {
            self.pos += 1;
        }
        self.line += 1;
        End::Record
    }
}

fn decode(cell: &mut Vec<u8>, cut: bool) -> String {
    // A cut can split a character; drop its first bytes rather than show a
    // replacement character for them.
    if cut
        && let Err(error) = std::str::from_utf8(cell)
        && error.error_len().is_none()
    {
        cell.truncate(error.valid_up_to());
    }
    String::from_utf8_lossy(cell).into_owned()
}

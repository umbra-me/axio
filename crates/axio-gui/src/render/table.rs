//! GitHub Flavored Markdown tables: a header row, a delimiter row that sets
//! each column's alignment, then body rows until a blank line or another
//! block. Cells are split before inline parsing, as GitHub does, so a pipe
//! inside inline code ends the cell unless it is written `\|`.

/// Columns past this are dropped and counted.
pub const MAX_COLUMNS: usize = 64;
/// Body rows past this are counted, not kept.
pub const MAX_ROWS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    None,
    Left,
    Center,
    Right,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Table {
    pub align: Vec<Align>,
    pub header: Vec<String>,
    /// Each row has exactly one cell per column.
    pub rows: Vec<Vec<String>>,
    pub more_rows: usize,
    pub more_columns: usize,
}

impl Table {
    /// The marker shown under a table cut at [`MAX_ROWS`].
    pub fn more_rows_label(&self) -> Option<String> {
        match self.more_rows {
            0 => None,
            1 => Some("1 more row".into()),
            n => Some(format!("{n} more rows")),
        }
    }
}

/// The table that starts at `lines[0]`, and how many lines it takes.
pub fn parse(lines: &[&str]) -> Option<(Table, usize)> {
    let (head, delimiter) = (lines.first()?, lines.get(1)?);
    if !head.contains('|') && !delimiter.contains('|') {
        return None;
    }
    let mut fields = cells(head);
    let mut header = Vec::new();
    let mut align = Vec::new();
    let mut more_columns = 0;
    for marker in cells(delimiter) {
        let alignment = alignment(marker)?;
        let field = fields.next()?;
        if header.len() < MAX_COLUMNS {
            header.push(unescape(field));
            align.push(alignment);
        } else {
            more_columns += 1;
        }
    }
    if fields.next().is_some() {
        return None;
    }
    let width = header.len();
    let mut table = Table {
        more_columns,
        align,
        header,
        rows: Vec::new(),
        more_rows: 0,
    };
    let mut used = 2;
    for line in &lines[2..] {
        if ends_table(line) {
            break;
        }
        used += 1;
        if table.rows.len() == MAX_ROWS {
            table.more_rows += 1;
            continue;
        }
        let mut row: Vec<_> = cells(line).take(width).map(unescape).collect();
        row.resize(width, String::new());
        table.rows.push(row);
    }
    Some((table, used))
}

fn ends_table(line: &str) -> bool {
    let line = line.trim_start();
    line.is_empty()
        || line.starts_with('>')
        || line.starts_with('#')
        || line.starts_with("```")
        || line.starts_with("~~~")
}

/// Split on unescaped pipes before allocating any retained cell text.
fn cells(line: &str) -> impl Iterator<Item = &str> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut escaped = false;
    let parts = line.split_terminator(move |c| {
        let split = c == '|' && !escaped;
        escaped = c == '\\' && !escaped;
        split
    });
    // A blank row still has one empty field.
    line.is_empty()
        .then_some("")
        .into_iter()
        .chain(parts)
        .map(str::trim)
}

fn unescape(cell: &str) -> String {
    cell.replace(r"\|", "|")
}

fn alignment(cell: &str) -> Option<Align> {
    let left = cell.starts_with(':');
    let right = cell.len() > 1 && cell.ends_with(':');
    let dashes = &cell[usize::from(left)..cell.len() - usize::from(right)];
    if dashes.is_empty() || !dashes.bytes().all(|b| b == b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => Align::Center,
        (true, false) => Align::Left,
        (false, true) => Align::Right,
        (false, false) => Align::None,
    })
}

//! Text shared by the terminal and CLI-only turn renderers.

use super::{clean, clip};
use crate::provider::Stop;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Styles the TUI can paint. CLI-only output uses the text directly.
#[derive(Clone, Copy)]
pub enum Style {
    Mark,
    Title,
    Dim,
    Error,
    Success,
    Active,
}

/// A blank line on stderr separates answer text and tool output.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Shown {
    #[default]
    Nothing,
    Text,
    Tool,
}

impl Shown {
    pub fn change(&mut self, next: Self) -> bool {
        let previous = std::mem::replace(self, next);
        previous != Self::Nothing && previous != next
    }
}

/// The tool being displayed and the location needed to number a later edit.
#[derive(Default)]
pub struct ToolCall {
    name: String,
    input: Value,
    edit_at: Option<usize>,
    edit_before: Option<(PathBuf, String)>,
}

impl ToolCall {
    /// Capture the old file for a batch, or the match location for a single edit.
    pub fn new(name: &str, input: &Value, cwd: &Path) -> Self {
        let mut call = Self {
            name: clean(name),
            input: super::clean_value(input),
            ..Self::default()
        };
        if name == "Edit" && input.get("edits").is_some() {
            call.edit_before = crate::tools::edit_batch_path(cwd, input)
                .ok()
                .and_then(|path| {
                    let before = std::fs::read_to_string(&path).ok()?;
                    Some((path, before))
                });
        } else {
            call.edit_at = call
                .edit_path(cwd)
                .and_then(|path| std::fs::read_to_string(path).ok())
                .and_then(|file| file.find(call.input["old_string"].as_str()?));
        }
        call
    }

    pub fn parts(&self) -> (&str, &Value) {
        (&self.name, &self.input)
    }

    fn edit_path(&self, cwd: &Path) -> Option<PathBuf> {
        match self.name.as_str() {
            "Edit" => self.input["file_path"].as_str().map(|path| cwd.join(path)),
            _ => None,
        }
    }

    /// Format the cleaned result, reading the edited file for line numbers.
    pub fn result_lines(
        &self,
        result: &Result<String, String>,
        cwd: &Path,
        paint: impl Fn(Style, &str) -> String,
    ) -> Vec<String> {
        if let Ok(text) = result
            && self.name == "Edit"
            && self.input.get("edits").is_some()
        {
            if let Some((path, before)) = &self.edit_before
                && let Ok(after) = std::fs::read_to_string(path)
            {
                let diff = combined_edit_diff(before, &after, Some(MAX_DIFF_LINES), &paint);
                if !diff.is_empty() {
                    return diff;
                }
            }
            return vec![paint(Style::Dim, text)];
        }
        let after = result
            .is_ok()
            .then(|| self.edit_path(cwd))
            .flatten()
            .and_then(|path| std::fs::read_to_string(path).ok());
        let edit = after.as_deref().map(|file| (file, self.edit_at));
        tool_lines(&self.name, &self.input, result, edit, cwd, paint)
    }
}

pub fn clean_result(result: &Result<String, String>) -> Result<String, String> {
    match result {
        Ok(text) => Ok(clean(text)),
        Err(error) => Err(clean(error)),
    }
}

pub fn tool_header(
    name: &str,
    title: &str,
    detail: &str,
    paint: impl Fn(Style, &str) -> String,
) -> String {
    let mark = paint(Style::Mark, tool_mark(name));
    let title = paint(Style::Title, title);
    if detail.is_empty() {
        format!("{mark} {title}")
    } else {
        format!("{mark} {title} {}", paint(Style::Dim, detail))
    }
}

pub fn stop_line(stop: &Stop) -> Option<String> {
    Some(match stop {
        Stop::EndTurn | Stop::ToolUse => return None,
        Stop::MaxTokens => "stopped: the reply hit the output limit".to_string(),
        Stop::Refusal => "stopped: the model declined".to_string(),
        Stop::Pause => "stopped: the search was paused too many times".to_string(),
        Stop::Other(reason) => format!("stopped: {}", clean(reason)),
    })
}

/// Format a sub-agent's completion from its cleaned label and error.
pub fn subagent_line(
    label: &str,
    error: Option<&str>,
    summary: &str,
    paint: impl Fn(Style, &str) -> String,
) -> String {
    let (mark, detail) = match error {
        None => (paint(Style::Success, "✓"), format!("· {}", clean(summary))),
        Some(error) => (
            paint(Style::Error, "✗"),
            clip(error.lines().next().unwrap_or(""), 100),
        ),
    };
    format!("{mark} {label} {}", paint(Style::Dim, &detail))
}

/// The mark before a tool call's header: what kind of work it is, in one
/// column of a common terminal font.
fn tool_mark(name: &str) -> &'static str {
    match name {
        "Bash" => "$",
        "Read" => "≡",
        "Write" => "+",
        "Edit" => "✎",
        "Grep" | "Glob" | "WebSearch" => "⌕",
        "WebFetch" => "↗",
        "Agent" => "◆",
        "TodoWrite" => "☰",
        "TaskStop" => "■",
        _ if name.starts_with("mcp__") => "◇",
        _ => "●",
    }
}

/// Whole changed lines with their numbers and one line of context, found
/// by locating `new_string` in the edited file.
/// `at` is where `old_string` began before the edit, when known; the new
/// text starts there afterwards.
fn edit_diff(
    input: &Value,
    after: &str,
    at: Option<usize>,
    paint: &impl Fn(Style, &str) -> String,
) -> Option<Vec<String>> {
    let (old, new) = (input["old_string"].as_str()?, input["new_string"].as_str()?);
    if new.is_empty() {
        return None;
    }
    let start = at
        .filter(|&i| after.get(i..).is_some_and(|rest| rest.starts_with(new)))
        .or_else(|| after.find(new))?;
    let end = start + new.len();
    let line_start = after[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = after[end..].find('\n').map_or(after.len(), |i| end + i);
    let (prefix, suffix) = (&after[line_start..start], &after[end..line_end]);
    let first = after[..line_start].matches('\n').count() + 1;
    let old_full = format!("{prefix}{old}{suffix}");
    let new_full = &after[line_start..line_end];
    let old_lines: Vec<&str> = old_full.lines().collect();
    let new_lines: Vec<&str> = new_full.lines().collect();
    let all: Vec<&str> = after.lines().collect();
    // (sign, line number, text): the line before, the diff, the line after.
    let mut rows: Vec<(char, usize, &str)> = Vec::new();
    if first > 1 {
        rows.push((' ', first - 1, all[first - 2]));
    }
    for op in line_diff(&old_lines, &new_lines) {
        rows.push(match op {
            Op::Same(n) => (' ', first + n, new_lines[n]),
            Op::Del(o) => ('-', first + o, old_lines[o]),
            Op::Add(n) => ('+', first + n, new_lines[n]),
        });
    }
    let next = first + new_lines.len();
    if let Some(l) = all.get(next - 1) {
        rows.push((' ', next, l));
    }
    Some(diff_lines(&rows, Some(MAX_DIFF_LINES), paint))
}

/// One numbered diff from the original file to the end of the batch.
pub fn combined_edit_diff(
    before: &str,
    after: &str,
    limit: Option<usize>,
    paint: &impl Fn(Style, &str) -> String,
) -> Vec<String> {
    let old: Vec<&str> = before.split_inclusive('\n').collect();
    let new: Vec<&str> = after.split_inclusive('\n').collect();
    let rows: Vec<_> = line_diff(&old, &new)
        .into_iter()
        .map(|op| match op {
            Op::Same(n) => (' ', n + 1, new[n]),
            Op::Del(o) => ('-', o + 1, old[o]),
            Op::Add(n) => ('+', n + 1, new[n]),
        })
        .collect();
    diff_lines(&rows, limit, &|style, row| {
        paint(style, &clean(row.trim_end_matches('\n')))
    })
}

fn diff_lines(
    rows: &[(char, usize, &str)],
    limit: Option<usize>,
    paint: &impl Fn(Style, &str) -> String,
) -> Vec<String> {
    let changed = |k: usize| rows.get(k).is_some_and(|r| r.0 != ' ');
    let width = rows
        .iter()
        .map(|r| r.1)
        .max()
        .unwrap_or(1)
        .to_string()
        .len();
    let (mut out, mut shown, mut gap) = (Vec::new(), 0, false);
    let total = rows.iter().filter(|r| r.0 != ' ').count();
    for (k, (sign, n, text)) in rows.iter().enumerate() {
        let near = changed(k) || (k > 0 && changed(k - 1)) || changed(k + 1);
        if !near {
            gap = true;
            continue;
        }
        if limit.is_some_and(|limit| shown >= limit) {
            out.push(paint(
                Style::Dim,
                &format!("{:>width$}   … {} more changed lines", "", total - shown),
            ));
            break;
        }
        // A gap marker only between shown lines, never above the first.
        if std::mem::take(&mut gap) && !out.is_empty() {
            out.push(paint(Style::Dim, &format!("{:>width$}   ⋮", "")));
        }
        let code = match sign {
            '-' => Style::Error,
            '+' => Style::Success,
            _ => Style::Dim,
        };
        out.push(paint(code, &format!("{n:>width$} {sign} {text}")));
        shown += usize::from(*sign != ' ');
    }
    out
}

const MAX_DIFF_LINES: usize = 16;

#[derive(Debug, PartialEq)]
pub(crate) enum Op {
    Same(usize),
    Del(usize),
    Add(usize),
}

/// A line diff: the longest common subsequence for blocks of a few hundred
/// lines, else common ends and a plain replacement in between.
pub(crate) fn line_diff(a: &[&str], b: &[&str]) -> Vec<Op> {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (am, bm) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut ops: Vec<Op> = (0..head).map(Op::Same).collect();
    if am.len() * bm.len() <= 250_000 {
        // lcs[i][j]: common subsequence length of am[i..] and bm[j..].
        let mut lcs = vec![vec![0u32; bm.len() + 1]; am.len() + 1];
        for i in (0..am.len()).rev() {
            for j in (0..bm.len()).rev() {
                lcs[i][j] = if am[i] == bm[j] {
                    lcs[i + 1][j + 1] + 1
                } else {
                    lcs[i + 1][j].max(lcs[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < am.len() || j < bm.len() {
            if i < am.len() && j < bm.len() && am[i] == bm[j] {
                ops.push(Op::Same(head + j));
                (i, j) = (i + 1, j + 1);
            } else if j == bm.len() || (i < am.len() && lcs[i + 1][j] >= lcs[i][j + 1]) {
                ops.push(Op::Del(head + i));
                i += 1;
            } else {
                ops.push(Op::Add(head + j));
                j += 1;
            }
        }
    } else {
        ops.extend((0..am.len()).map(|i| Op::Del(head + i)));
        ops.extend((0..bm.len()).map(|j| Op::Add(head + j)));
    }
    ops.extend((b.len() - tail..b.len()).map(Op::Same));
    ops
}

/// Result lines under a tool header, with styling supplied by the caller.
pub fn tool_lines(
    name: &str,
    input: &Value,
    result: &Result<String, String>,
    // For Edit: the file after the change, to number the lines, and where
    // the old text began.
    after: Option<(&str, Option<usize>)>,
    cwd: &Path,
    paint: impl Fn(Style, &str) -> String,
) -> Vec<String> {
    let text = match result {
        // A command's output is still output; only its status is the failure.
        Err(e) if name == "Bash" => {
            let lines: Vec<&str> = e.lines().filter(|l| !l.trim().is_empty()).collect();
            let status = lines
                .last()
                .filter(|l| l.starts_with('[') && l.ends_with(']'))
                .map(|l| l.trim_matches(['[', ']']));
            let output = &lines[..lines.len() - usize::from(status.is_some())];
            let start = output.len().saturating_sub(4);
            let mut out = Vec::new();
            if start > 0 {
                out.push(paint(
                    Style::Dim,
                    &format!("… {start} lines above · Ctrl-O shows all"),
                ));
            }
            out.extend(
                output[start..]
                    .iter()
                    .map(|l| paint(Style::Dim, &clip(l, 160))),
            );
            out.push(paint(
                Style::Error,
                &format!("✗ {}", status.unwrap_or("failed")),
            ));
            return out;
        }
        Err(e) => {
            let lines: Vec<&str> = e.lines().filter(|l| !l.trim().is_empty()).collect();
            let shown = lines.len().saturating_sub(4);
            return lines[shown..]
                .iter()
                .map(|l| paint(Style::Error, &format!("✗ {l}")))
                .collect();
        }
        Ok(t) => t,
    };
    let count = |s: &str| s.lines().count();
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    match name {
        "Read" if text.starts_with("[image") => vec![paint(Style::Dim, "looked at the image")],
        "Read" => vec![paint(
            Style::Dim,
            &format!("read {}", plural(count(text), "line")),
        )],
        "Write" => vec![paint(
            Style::Dim,
            &format!(
                "wrote {}",
                plural(count(input["content"].as_str().unwrap_or("")), "line")
            ),
        )],
        "Edit" => {
            let numbered = after
                .filter(|_| input["replace_all"] != true)
                .and_then(|(a, at)| edit_diff(input, a, at, &paint));
            if let Some(mut lines) = numbered {
                // A long edit shows its start; the file holds the rest.
                const SHOWN: usize = 16;
                if lines.len() > SHOWN + 2 {
                    let more = lines.len() - SHOWN;
                    lines.truncate(SHOWN);
                    lines.push(paint(Style::Dim, &format!("  … {more} more lines changed")));
                }
                return lines;
            }
            let mut out = Vec::new();
            for (sign, code, key) in [
                ("-", Style::Error, "old_string"),
                ("+", Style::Success, "new_string"),
            ] {
                let lines: Vec<&str> = input[key].as_str().unwrap_or("").lines().collect();
                for l in lines.iter().take(6) {
                    out.push(paint(code, &format!("{sign} {l}")));
                }
                if lines.len() > 6 {
                    out.push(paint(Style::Dim, &format!("  … {} more", lines.len() - 6)));
                }
            }
            if input["replace_all"] == true {
                out.push(paint(Style::Dim, text));
            }
            out
        }
        "TodoWrite" => text
            .lines()
            .map(|l| {
                let item = |mark: &str| {
                    l.strip_prefix(mark)
                        .map(|rest| rest.strip_prefix(' ').unwrap_or(rest))
                };
                if let Some(rest) = item("[x]") {
                    paint(Style::Success, &format!("✓ {rest}"))
                } else if let Some(rest) = item("[>]") {
                    paint(Style::Active, &format!("▸ {rest}"))
                } else if let Some(rest) = item("[ ]") {
                    paint(Style::Dim, &format!("○ {rest}"))
                } else {
                    paint(Style::Dim, l)
                }
            })
            .collect(),
        "Grep" | "Glob" => {
            let n = count(text);
            let prefix = format!("{}/", cwd.display());
            let mut out: Vec<String> = text
                .lines()
                .take(3)
                .map(|l| paint(Style::Dim, l.strip_prefix(prefix.as_str()).unwrap_or(l)))
                .collect();
            if n > 3 {
                out.push(paint(
                    Style::Dim,
                    &format!("… {} in all", plural(n, "result")),
                ));
            }
            out
        }
        // The count, then the first pages found.
        "WebSearch" => {
            let mut out: Vec<String> = text
                .lines()
                .take(4)
                .map(|l| paint(Style::Dim, &clip(l, 160)))
                .collect();
            if count(text) > 4 {
                out.push(paint(Style::Dim, "… Ctrl-O shows all"));
            }
            out
        }
        _ => {
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            if lines.is_empty() {
                return vec![paint(Style::Dim, "(no output)")];
            }
            let start = lines.len().saturating_sub(4);
            let mut out = Vec::new();
            if start > 0 {
                out.push(paint(
                    Style::Dim,
                    &format!("… {} above · Ctrl-O shows all", plural(start, "line")),
                ));
            }
            out.extend(
                lines[start..]
                    .iter()
                    .map(|l| paint(Style::Dim, &clip(l, 160))),
            );
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_call_is_marked_by_its_kind_in_one_column() {
        let names = [
            "Bash",
            "Read",
            "Write",
            "Edit",
            "Grep",
            "Glob",
            "WebFetch",
            "WebSearch",
            "Agent",
            "TodoWrite",
            "TaskStop",
            "mcp__docs__search",
            "Other",
        ];
        let marks: Vec<&str> = names.iter().map(|n| tool_mark(n)).collect();
        assert_eq!(
            marks,
            [
                "$", "≡", "+", "✎", "⌕", "⌕", "↗", "⌕", "◆", "☰", "■", "◇", "●"
            ]
        );
        for mark in marks {
            let c = mark.chars().next().unwrap();
            assert_eq!(mark.chars().count(), 1, "{mark}");
            assert_eq!(super::super::char_width(c), 1, "{mark} takes one column");
        }
    }

    #[test]
    fn line_diff_keeps_unchanged_lines_out_of_the_change() {
        use Op::*;
        assert_eq!(
            line_diff(&["a", "b", "c"], &["a", "B", "c", "d"]),
            [Same(0), Del(1), Add(1), Same(2), Add(3)]
        );
    }
}

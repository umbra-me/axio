#[derive(Debug, PartialEq, Eq)]
pub enum Block<'a> {
    Paragraph(&'a str),
    Heading(usize, &'a str),
    Quote(&'a str),
    List(usize, &'a str, &'a str),
    Code(&'a str),
}

pub fn blocks(mut text: &str) -> Vec<Block<'_>> {
    let mut out = Vec::new();
    while !text.is_empty() {
        let (line, rest) = line_and_rest(text);
        if let Some((mark, width)) = fence(line) {
            let mut remaining = rest;
            while !remaining.is_empty() {
                let (line, rest) = line_and_rest(remaining);
                let trimmed = line.trim();
                if trimmed.len() >= width && trimmed.bytes().all(|byte| byte == mark) {
                    break;
                }
                remaining = rest;
            }
            out.push(Block::Code(&rest[..rest.len() - remaining.len()]));
            text = line_and_rest(remaining).1;
        } else if let Some(Block::List(indent, marker, item)) = special(line) {
            let mut remaining = rest;
            while !remaining.is_empty() {
                let (line, rest) = line_and_rest(remaining);
                if line.trim().is_empty()
                    || indentation(line) <= indent
                    || special(line).is_some()
                    || fence(line).is_some()
                {
                    break;
                }
                remaining = rest;
            }
            let item = &text[line.len() - item.len()..text.len() - remaining.len()];
            out.push(Block::List(
                indent,
                marker,
                item.trim_end_matches(['\r', '\n']),
            ));
            text = remaining;
        } else if let Some(block) = special(line) {
            out.push(block);
            text = rest;
        } else if line.trim().is_empty() {
            text = rest;
        } else {
            let mut remaining = rest;
            while !remaining.is_empty() {
                let (line, rest) = line_and_rest(remaining);
                if line.trim().is_empty() || fence(line).is_some() || special(line).is_some() {
                    break;
                }
                remaining = rest;
            }
            out.push(Block::Paragraph(
                text[..text.len() - remaining.len()].trim_end_matches('\n'),
            ));
            text = remaining;
        }
    }
    out
}

fn line_and_rest(text: &str) -> (&str, &str) {
    let (line, rest) = text.split_once('\n').unwrap_or((text, ""));
    (line.trim_end_matches('\r'), rest)
}

fn fence(line: &str) -> Option<(u8, usize)> {
    let line = line.trim_start();
    let mark = *line.as_bytes().first()?;
    if !matches!(mark, b'`' | b'~') {
        return None;
    }
    let width = line.bytes().take_while(|byte| *byte == mark).count();
    (width >= 3).then_some((mark, width))
}

fn special(line: &str) -> Option<Block<'_>> {
    let indent = indentation(line);
    let line = line.trim_start();
    let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&hashes)
        && let Some(heading) = line[hashes..].strip_prefix(' ')
    {
        return Some(Block::Heading(hashes, heading));
    }
    if let Some(quote) = line.strip_prefix('>') {
        return Some(Block::Quote(quote.strip_prefix(' ').unwrap_or(quote)));
    }
    let (marker, item) = line.split_once(' ')?;
    if matches!(marker, "-" | "*" | "+") {
        return Some(Block::List(indent, "•", item));
    }
    let number = marker
        .strip_suffix('.')
        .or_else(|| marker.strip_suffix(')'))?;
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .then_some(Block::List(indent, marker, item))
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Plain,
    Strong,
    Emphasis,
    Code,
    Link,
}

fn balanced_end(text: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0;
    let mut escaped = false;
    for (at, ch) in text.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(at);
            }
        }
    }
    None
}

fn escaped_before(text: &str) -> bool {
    text.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
}

/// Incomplete spans are shown as text until their closing delimiter arrives.
pub fn spans(text: &str) -> Vec<(&str, Style)> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut at = 0;
    while let Some(next) = text[at..].find(['`', '*', '_', '[', '\\']) {
        let start = at + next;
        let tail = &text[start..];
        if let Some(escaped) = tail.strip_prefix('\\') {
            at = start + 1;
            if let Some(ch) = escaped.chars().next().filter(char::is_ascii_punctuation) {
                if from < start {
                    out.push((&text[from..start], Style::Plain));
                }
                from = at;
                at += ch.len_utf8();
            }
            continue;
        }
        let matched = if tail.starts_with('[') {
            balanced_end(tail, '[', ']').and_then(|label_end| {
                let destination = &tail[label_end + 1..];
                if !destination.starts_with('(') {
                    return None;
                }
                let end = balanced_end(destination, '(', ')')?;
                Some((&tail[1..label_end], Style::Link, label_end + end + 2))
            })
        } else {
            let marker = tail.as_bytes()[0];
            let width = tail.bytes().take_while(|b| *b == marker).count();
            let delimiter = &tail[..width];
            let intraword = marker == b'_'
                && text[..start]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
            tail[width..]
                .match_indices(delimiter)
                .map(|(end, _)| end)
                .find(|&end| {
                    let after = width + end + width;
                    let inside_word = marker == b'_'
                        && tail[after..]
                            .chars()
                            .next()
                            .is_some_and(char::is_alphanumeric);
                    !intraword
                        && !inside_word
                        && (marker == b'`' || !escaped_before(&tail[..width + end]))
                })
                .and_then(|end| {
                    let body = &tail[width..width + end];
                    let style = match (marker, width) {
                        (b'`', _) => Style::Code,
                        (_, 2) => Style::Strong,
                        _ => Style::Emphasis,
                    };
                    (!body.is_empty() && !body.starts_with(char::is_whitespace)).then_some((
                        body,
                        style,
                        end + 2 * width,
                    ))
                })
        };
        match matched {
            Some((body, style, used)) => {
                if from < start {
                    out.push((&text[from..start], Style::Plain));
                }
                out.push((body, style));
                if style == Style::Link {
                    // Render the destination as text. Parsing a reply has no side effects.
                    out.push((" ", Style::Plain));
                    out.push((&tail[body.len() + 2..used], Style::Plain));
                }
                at = start + used;
                from = at;
            }
            None => {
                let marker = tail.as_bytes()[0];
                at = start + tail.bytes().take_while(|b| *b == marker).count();
            }
        }
    }
    if from < text.len() {
        out.push((&text[from..], Style::Plain));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_lists_preserve_indentation() {
        assert_eq!(
            blocks("- outer\n  - inner\n    continued"),
            [
                Block::List(0, "•", "outer"),
                Block::List(2, "•", "inner\n    continued"),
            ]
        );
    }

    #[test]
    fn inline_escapes_identifiers_and_balanced_links() {
        assert_eq!(spans("foo_bar_baz"), [("foo_bar_baz", Style::Plain)]);
        assert_eq!(
            spans(r"\*literal\*")
                .into_iter()
                .map(|(part, _)| part)
                .collect::<String>(),
            "*literal*"
        );
        assert_eq!(
            spans("see [1] and [docs](example/Rust_(language))"),
            [
                ("see [1] and ", Style::Plain),
                ("docs", Style::Link),
                (" ", Style::Plain),
                ("(example/Rust_(language))", Style::Plain),
            ]
        );
    }

    #[test]
    fn markdown_blocks_keep_code_literal_and_render_incomplete_fences() {
        assert_eq!(
            blocks("# Heading\n\n> Quoted\n- Item\n2. Next\n\n```rust\n*x*\n"),
            [
                Block::Heading(1, "Heading"),
                Block::Quote("Quoted"),
                Block::List(0, "•", "Item"),
                Block::List(0, "2.", "Next"),
                Block::Code("*x*\n"),
            ]
        );
    }

    #[test]
    fn inline_spans_handle_unicode_and_stream_boundaries() {
        assert_eq!(
            spans("A **café** with *tea*, `x_y`, and **more"),
            [
                ("A ", Style::Plain),
                ("café", Style::Strong),
                (" with ", Style::Plain),
                ("tea", Style::Emphasis),
                (", ", Style::Plain),
                ("x_y", Style::Code),
                (", and **more", Style::Plain),
            ]
        );
    }
}

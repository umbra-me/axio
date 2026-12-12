use std::ops::Range;

use super::{Kind, View};

const PROVIDERS: &[(&[u8], usize)] = &[
    (b"sk-ant-", 16),
    (b"sk-proj-", 16),
    (b"sk-", 16),
    (b"ghp_", 20),
    (b"gho_", 20),
    (b"ghu_", 20),
    (b"ghs_", 20),
    (b"ghr_", 20),
    (b"github_pat_", 20),
    (b"glpat-", 20),
    (b"xoxa-", 10),
    (b"xoxb-", 10),
    (b"xoxc-", 10),
    (b"xoxp-", 10),
    (b"xoxr-", 10),
    (b"xoxs-", 10),
    (b"AIza", 20),
    (b"hf_", 20),
    (b"sk_live_", 16),
    (b"rk_live_", 16),
    (b"npm_", 20),
];

pub(super) fn credential_at(view: &View<'_>, at: usize) -> Option<(Range<usize>, Kind)> {
    let bytes = view.text.as_bytes();
    let rest = &bytes[at..];
    if !word_byte(rest[0]) || at > 0 && word_byte(bytes[at - 1]) {
        return None;
    }
    if let Some(found) = assignment(view, at) {
        return Some(found);
    }
    if let Some(range) = url_userinfo(rest) {
        return Some((at + range.start..at + range.end, Kind::UrlCredentials));
    }
    if let Some(end) = provider(rest) {
        return Some((at..at + end, Kind::ApiKey));
    }
    if at >= 2 && bytes[at - 1] == b'.' && word_byte(bytes[at - 2]) {
        return None;
    }
    if let Some(end) = jwt(rest) {
        return Some((at..at + end, Kind::Jwt));
    }
    dotted_key(rest).map(|end| (at..at + end, Kind::ApiKey))
}

fn dotted_key(bytes: &[u8]) -> Option<usize> {
    let end = 65;
    let key = bytes.get(..end)?;
    (key[32] == b'.'
        && key[..32].iter().all(u8::is_ascii_hexdigit)
        && key[33..].iter().all(u8::is_ascii_hexdigit)
        && !bytes.get(end).is_some_and(|&b| word_byte(b)))
    .then_some(end)
}

fn shaped_secret(bytes: &[u8]) -> Option<usize> {
    provider(bytes)
        .or_else(|| jwt(bytes))
        .or_else(|| dotted_key(bytes))
}

fn word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn run(bytes: &[u8], allowed: fn(u8) -> bool) -> usize {
    bytes.iter().take_while(|&&b| allowed(b)).count()
}

fn horizontal(bytes: &[u8]) -> usize {
    run(bytes, |b| matches!(b, b' ' | b'\t'))
}

fn after_break(bytes: &[u8]) -> Option<usize> {
    let before = horizontal(bytes);
    let width = line_break(&bytes[before..]);
    if width == 0 {
        return None;
    }
    let at = before + width;
    Some(at + horizontal(&bytes[at..]))
}

fn wrapped_prefix(bytes: &[u8], prefix: &[u8]) -> Option<usize> {
    let mut at = 0;
    for &expected in prefix {
        if at != 0 && bytes.get(at) != Some(&expected) {
            at += after_break(&bytes[at..])?;
        }
        if bytes.get(at) != Some(&expected) {
            return None;
        }
        at += 1;
    }
    Some(at)
}

/// Join a single line break at a time only when the following word looks like
/// another fragment. A complete key followed by a prose line stays separate.
fn wrapped_run(bytes: &[u8], allowed: fn(u8) -> bool) -> (usize, usize) {
    let mut end = run(bytes, allowed);
    let mut count = end;
    while let Some(gap) = after_break(&bytes[end..]) {
        let start = end + gap;
        let width = run(&bytes[start..], allowed);
        if width == 0 {
            break;
        }
        let fragment = &bytes[start..start + width];
        let indented = matches!(bytes[start - 1], b' ' | b'\t');
        let token_like = fragment
            .iter()
            .any(|&b| b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'+' | b'/'))
            || fragment.iter().all(|&b| b == fragment[0])
            || fragment.iter().all(u8::is_ascii_uppercase);
        if !(indented || width >= 6 && token_like)
            || matches!(bytes.get(start + width), Some(b'=' | b':'))
            || PROVIDERS
                .iter()
                .any(|&(prefix, min)| width >= prefix.len() + min && fragment.starts_with(prefix))
        {
            break;
        }
        end = start + width;
        count += width;
    }
    (end, count)
}

fn provider(bytes: &[u8]) -> Option<usize> {
    for &(prefix, min) in PROVIDERS {
        if bytes.first() != prefix.first() {
            continue;
        }
        if let Some(mut start) = wrapped_prefix(bytes, prefix) {
            if let Some(gap) = after_break(&bytes[start..]) {
                start += gap;
            }
            let (end, count) = wrapped_run(&bytes[start..], word_byte);
            return (count >= min).then_some(start + end);
        }
    }
    for prefix in [b"AKIA", b"ASIA"] {
        if bytes.first() != prefix.first() {
            continue;
        }
        if let Some(mut start) = wrapped_prefix(bytes, prefix) {
            if let Some(gap) = after_break(&bytes[start..]) {
                start += gap;
            }
            if let Some(end) = aws_id_end(&bytes[start..]) {
                return Some(start + end);
            }
        }
    }
    None
}

fn aws_id_end(bytes: &[u8]) -> Option<usize> {
    let (mut at, mut remaining) = (0, 16);
    while remaining > 0 {
        let end = bytes.len().min(at + remaining);
        let width = run(&bytes[at..end], |b| {
            b.is_ascii_digit() || b.is_ascii_uppercase()
        });
        if width == 0 {
            return None;
        }
        at += width;
        remaining -= width;
        if remaining > 0 {
            at += after_break(&bytes[at..])?;
            if bytes[at..].starts_with(b"AKIA") || bytes[at..].starts_with(b"ASIA") {
                return None;
            }
        }
    }
    (!bytes.get(at).is_some_and(|&b| word_byte(b))).then_some(at)
}

fn dot(bytes: &[u8], end: usize) -> Option<usize> {
    let mut at = end;
    if bytes.get(at) != Some(&b'.') {
        at += after_break(&bytes[at..])?;
    }
    if bytes.get(at) != Some(&b'.') {
        return None;
    }
    at += 1;
    Some(at)
}

fn jwt(bytes: &[u8]) -> Option<usize> {
    // Decode the bounded header before looking through a potentially large payload.
    let header_end = run(&bytes[..bytes.len().min(1025)], word_byte);
    if !(8..=1024).contains(&header_end) {
        return None;
    }
    dot(bytes, header_end)?;
    let header: serde_json::Value =
        serde_json::from_slice(&decode64(&bytes[..header_end], true)?).ok()?;
    let alg = header.get("alg")?.as_str()?;
    if alg.is_empty() {
        return None;
    }

    let mut end = header_end;
    if header
        .get("enc")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|enc| !enc.is_empty())
    {
        // Encrypted key, IV, ciphertext, tag. Direct modes omit the key.
        let direct = matches!(alg, "dir" | "ECDH-ES");
        for allow_empty in [direct, false, true, false] {
            end = compact_part(bytes, end, allow_empty)?;
        }
    } else {
        end = compact_part(bytes, end, false)?;
        end = compact_part(bytes, end, alg == "none")?;
    }
    if bytes.get(end) == Some(&b'.')
        && bytes
            .get(end + 1)
            .is_some_and(|&b| word_byte(b) || b == b'.')
    {
        return None;
    }
    Some(end)
}

fn compact_part(bytes: &[u8], end: usize, allow_empty: bool) -> Option<usize> {
    let mut start = dot(bytes, end)?;
    if !allow_empty {
        start += after_break(&bytes[start..]).unwrap_or_default();
    }
    if allow_empty && !bytes.get(start).is_some_and(|&b| word_byte(b)) {
        return Some(start);
    }
    let (width, count) = wrapped_run(&bytes[start..], word_byte);
    (count % 4 != 1 && (count != 0 || allow_empty)).then_some(start + width)
}

fn decode64(bytes: &[u8], url: bool) -> Option<Vec<u8>> {
    let mut data = bytes;
    if !url {
        let padding = bytes.iter().rev().take_while(|&&b| b == b'=').count();
        if padding > 2 || padding > 0 && !bytes.len().is_multiple_of(4) {
            return None;
        }
        data = &bytes[..bytes.len() - padding];
    }
    if data.len() % 4 == 1 {
        return None;
    }

    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    let (mut bits, mut buffer) = (0, 0u32);
    for &b in data {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' if url => 62,
            b'_' if url => 63,
            b'+' if !url => 62,
            b'/' if !url => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    (buffer & ((1 << bits) - 1) == 0).then_some(out)
}

fn assignment(view: &View<'_>, start: usize) -> Option<(Range<usize>, Kind)> {
    let bytes = view.text.as_bytes();
    let width = run(&bytes[start..bytes.len().min(start + 129)], word_byte);
    if !(3..=128).contains(&width) {
        return None;
    }
    let mut at = start + width;
    let key = &bytes[start..at];
    let name_start = if start > 0
        && matches!(bytes[start - 1], b'"' | b'\'')
        && bytes.get(at) == Some(&bytes[start - 1])
    {
        at += 1;
        start - 1
    } else {
        start
    };
    at += horizontal(&bytes[at..]);

    let colon = bytes.get(at) == Some(&b':');
    if matches!(bytes.get(at), Some(b':' | b'=')) && key.eq_ignore_ascii_case(b"authorization") {
        at += 1;
        at += if colon {
            header_gap(&bytes[at..])?
        } else {
            horizontal(&bytes[at..])
        };
        return authorization(&bytes[at..])
            .map(|(range, kind)| (at + range.start..at + range.end, kind));
    }
    if !assignment_key(key) {
        return None;
    }

    let prefix = &bytes[..name_start];
    let mut yaml = None;
    let mut typed = false;
    if bytes[at..].starts_with(b":=") {
        at += 2;
    } else if colon {
        at += 1;
        at += horizontal(&bytes[at..]);
        yaml = yaml_indent(prefix);
        if yaml.is_none() {
            if name_start == start
                && let Some(width) = type_assignment(&bytes[at..])
            {
                at += width;
                typed = true;
            } else if !matches!(bytes.get(at), Some(b'"' | b'\'' | b'`')) || declaration(prefix) {
                return None;
            }
        }
    } else if bytes.get(at) == Some(&b'=') {
        at += 1;
    } else {
        return None;
    }
    at += horizontal(&bytes[at..]);
    if typed {
        at += after_break(&bytes[at..]).unwrap_or_default();
    }

    if let Some(indent) = yaml
        && matches!(bytes.get(at), Some(b'|' | b'>'))
    {
        let range = yaml_block(&bytes[at..], indent)?;
        return Some((at + range.start..at + range.end, Kind::Assignment));
    }
    let (mut range, quoted) = match bytes.get(at)? {
        &quote @ (b'\'' | b'"' | b'`') => (quoted_value(view, at, quote, yaml), true),
        _ => {
            let end = unquoted_value(&view.text[at..], yaml.is_some());
            (at..at + end, false)
        }
    };
    if let Some(end) = shaped_secret(&bytes[range.start..]) {
        range.end = range.end.max(range.start + end);
    } else if !quoted
        && yaml.is_none()
        && (typed || !config_field(prefix) || expression_tail(&bytes[range.end..]))
    {
        return None;
    }
    let value = &bytes[range.clone()];
    if value.is_empty()
        || value.iter().all(u8::is_ascii_whitespace)
        || !quoted
            && [b"null".as_slice(), b"none", b"true", b"false"]
                .iter()
                .any(|placeholder| value.eq_ignore_ascii_case(placeholder))
    {
        return None;
    }
    Some((range, Kind::Assignment))
}

/// Look for an initializer on the type's line. An annotation can contain
/// nested generic arguments and their own equals signs.
fn type_assignment(bytes: &[u8]) -> Option<usize> {
    const MAX_TYPE: usize = 512;
    let mut depth = 0usize;
    let mut quote = false;
    let mut escaped = false;
    for (at, &b) in bytes.iter().take(MAX_TYPE).enumerate() {
        if matches!(b, b'\r' | b'\n') {
            break;
        }
        if quote {
            if b == b'"' && !escaped {
                quote = false;
            }
            escaped = b == b'\\' && !escaped;
            continue;
        }
        match b {
            b';' | b'#' => break,
            b'/' if bytes.get(at + 1) == Some(&b'/') => break,
            b'"' => quote = true,
            b'<' | b'[' | b'(' | b'{' => depth += 1,
            b'>' | b']' | b')' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => break,
            b':' if depth == 0 && bytes.get(at + 1) == Some(&b'=') => return Some(at + 2),
            b'=' if depth == 0 => match bytes.get(at + 1) {
                Some(b'>') => {}
                Some(b'=') => break,
                _ => return Some(at + 1),
            },
            _ => {}
        }
    }
    None
}

fn declaration(prefix: &[u8]) -> bool {
    let word = prefix
        .iter()
        .rev()
        .skip_while(|&&b| matches!(b, b' ' | b'\t'))
        .take_while(|&&b| word_byte(b));
    [
        b"let".as_slice(),
        b"const",
        b"var",
        b"static",
        b"mut",
        b"final",
    ]
    .iter()
    .any(|candidate| word.clone().eq(candidate.iter().rev()))
}

fn assignment_key(key: &[u8]) -> bool {
    let mut words = [b"".as_slice(); 3];
    let mut start = 0;
    for at in 0..=key.len() {
        let separator = at == key.len() || matches!(key[at], b'_' | b'-');
        let case_boundary = !separator
            && at > start
            && key[at].is_ascii_uppercase()
            && (key[at - 1].is_ascii_lowercase()
                || key[at - 1].is_ascii_digit()
                || key.get(at + 1).is_some_and(u8::is_ascii_lowercase));
        if separator || case_boundary {
            if start < at {
                words.rotate_left(1);
                words[2] = &key[start..at];
            }
            start = at + usize::from(separator);
        }
    }
    let [third, previous, last] = words;
    [
        b"password".as_slice(),
        b"passwd",
        b"pwd",
        b"secret",
        b"token",
        b"apikey",
    ]
    .iter()
    .any(|name| last.eq_ignore_ascii_case(name))
        || last.eq_ignore_ascii_case(b"key")
            && [b"api".as_slice(), b"access", b"private"]
                .iter()
                .any(|name| previous.eq_ignore_ascii_case(name))
        || last.eq_ignore_ascii_case(b"id")
            && previous.eq_ignore_ascii_case(b"key")
            && third.eq_ignore_ascii_case(b"access")
}

fn quoted_value(view: &View<'_>, open: usize, quote: u8, yaml: Option<usize>) -> Range<usize> {
    let bytes = view.text.as_bytes();
    let count = if yaml.is_none() && quote != b'`' && bytes[open..].starts_with(&[quote; 3]) {
        3
    } else {
        1
    };
    let start = open + count;
    let escaped_open = view.escaped(open);
    let mut at = start;
    while at < bytes.len() {
        if count == 1 && matches!(bytes[at], b'\r' | b'\n') && !view.escaped(at) {
            let Some(indent) = yaml else { break };
            let next = at + line_break(&bytes[at..]);
            let width = horizontal(&bytes[next..]);
            if width <= indent && !matches!(bytes.get(next + width), Some(b'\r' | b'\n')) {
                break;
            }
            at = next + width;
            continue;
        }
        if yaml.is_some() && quote == b'\'' && bytes[at..].starts_with(b"''") {
            at += 2;
            continue;
        }
        if bytes[at..].starts_with(&[quote; 3][..count])
            && (quote != b'"' || view.escaped(at) == escaped_open)
        {
            break;
        }
        if bytes[at] == b'\\'
            && bytes.get(at + 1) == Some(&quote)
            && (quote != b'"' || escaped_open)
        {
            at += 1;
        }
        at += 1;
    }
    start..at
}

fn line_break(bytes: &[u8]) -> usize {
    match bytes {
        [b'\r', b'\n', ..] => 2,
        [b'\n' | b'\r', ..] => 1,
        _ => 0,
    }
}

fn yaml_indent(prefix: &[u8]) -> Option<usize> {
    let spaces = prefix
        .iter()
        .rev()
        .take_while(|&&b| matches!(b, b' ' | b'\t'))
        .count();
    let mut before = &prefix[..prefix.len() - spaces];
    if let [rest @ .., b'-'] = before
        && spaces != 0
    {
        let leading = rest
            .iter()
            .rev()
            .take_while(|&&b| matches!(b, b' ' | b'\t'))
            .count();
        before = &rest[..rest.len() - leading];
    }
    (before.is_empty() || matches!(before.last(), Some(b'\n' | b'\r')))
        .then_some(prefix.len() - before.len())
}

fn yaml_block(bytes: &[u8], parent: usize) -> Option<Range<usize>> {
    let mut at = 1;
    let mut indent = None;
    let mut chomping = false;
    while let Some(&b) = bytes.get(at) {
        match b {
            b'1'..=b'9' if indent.is_none() => indent = Some(parent + usize::from(b - b'0')),
            b'+' | b'-' if !chomping => chomping = true,
            _ => break,
        }
        at += 1;
    }
    at += horizontal(&bytes[at..]);
    if bytes.get(at) == Some(&b'#') {
        at += run(&bytes[at..], |b| !matches!(b, b'\n' | b'\r'));
    }
    let width = line_break(&bytes[at..]);
    if width == 0 {
        return None;
    }
    at += width;
    let mut start = None;
    let mut end = at;
    while at < bytes.len() {
        let line = &bytes[at..];
        let width = run(line, |b| !matches!(b, b'\n' | b'\r'));
        let padding = horizontal(&line[..width]);
        if padding < width {
            let required = *indent.get_or_insert(padding);
            if padding <= parent || padding < required {
                break;
            }
            start.get_or_insert(at + padding);
            end = at + width;
        }
        at += width + line_break(&line[width..]);
    }
    Some(start?..end)
}

fn config_field(prefix: &[u8]) -> bool {
    let spaces = prefix
        .iter()
        .rev()
        .take_while(|&&b| matches!(b, b' ' | b'\t'))
        .count();
    yaml_indent(prefix).is_some()
        || spaces != 0
            && prefix[..prefix.len() - spaces]
                .strip_suffix(b"export")
                .is_some_and(|before| yaml_indent(before).is_some())
}

fn expression_tail(bytes: &[u8]) -> bool {
    matches!(bytes.get(horizontal(bytes)), Some(b'(' | b';'))
}

fn unquoted_value(text: &str, yaml: bool) -> usize {
    if text.starts_with(['=', '&', '|', '$', '<', '>', '{', '[', '(', '\\', '#']) {
        return 0;
    }
    let mut previous = ' ';
    let end = text
        .char_indices()
        .find_map(|(at, ch)| {
            let stop = if yaml {
                matches!(ch, '\r' | '\n') || ch == '#' && previous.is_whitespace()
            } else {
                ch.is_whitespace()
                    || matches!(ch, ',' | ';' | ']' | '}' | '(' | ')' | '"' | '\'' | '`')
            };
            previous = ch;
            stop.then_some(at)
        })
        .unwrap_or(text.len());
    text[..end].trim_end().len()
}

/// One optional continuation line with required leading whitespace.
fn header_gap(bytes: &[u8]) -> Option<usize> {
    const MAX_GAP: usize = 128;
    let sample = &bytes[..bytes.len().min(MAX_GAP + 1)];
    let before = horizontal(sample);
    let gap = if let Some(gap) = after_break(sample) {
        if !matches!(sample[gap - 1], b' ' | b'\t') {
            return None;
        }
        gap
    } else {
        before
    };
    (gap <= MAX_GAP).then_some(gap)
}

fn authorization(bytes: &[u8]) -> Option<(Range<usize>, Kind)> {
    let open = usize::from(matches!(bytes.first(), Some(b'"' | b'\'' | b'`')));
    let split = open + run(&bytes[open..], |b| b.is_ascii_alphabetic());
    let scheme = &bytes[open..split];
    let gap = header_gap(&bytes[split..])?;
    if gap == 0 {
        return None;
    }
    let start = split + gap;
    let rest = &bytes[start..];
    if scheme.eq_ignore_ascii_case(b"Bearer") || scheme.eq_ignore_ascii_case(b"Token") {
        if let Some(end) = jwt(rest) {
            return Some((start..start + end, Kind::Jwt));
        }
        if let Some(end) = provider(rest) {
            return Some((start..start + end, Kind::ApiKey));
        }
        let end = run(rest, |b| {
            word_byte(b) || matches!(b, b'.' | b'~' | b'+' | b'/' | b'=')
        });
        let token = &rest[..end];
        if token.len() >= 16
            && token.iter().any(|&b| !b.is_ascii_lowercase())
            && entropy(token) >= 3.5
        {
            return Some((start..start + end, Kind::Authorization));
        }
    } else if scheme.eq_ignore_ascii_case(b"Basic") {
        let end = run(rest, |b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')
        });
        let token = &rest[..end];
        if token.len() >= 8
            && entropy(token) >= 2.5
            && let Some(clear) = decode64(token, false)
            && let Some(colon) = clear.iter().position(|&b| b == b':')
            && colon + 1 < clear.len()
            && !clear.iter().any(u8::is_ascii_control)
        {
            return Some((start..start + end, Kind::Authorization));
        }
    }
    None
}

fn entropy(bytes: &[u8]) -> f64 {
    let mut counts = [0usize; 128];
    for &b in bytes {
        counts[b as usize] += 1;
    }
    counts
        .into_iter()
        .filter(|&count| count != 0)
        .map(|count| {
            let p = count as f64 / bytes.len() as f64;
            -p * p.log2()
        })
        .sum()
}

fn url_userinfo(bytes: &[u8]) -> Option<Range<usize>> {
    if !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let scheme = run(&bytes[..bytes.len().min(33)], |b| {
        b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
    });
    let start = scheme + 3;
    let authority = bytes.get(scheme..)?.strip_prefix(b"://")?;
    let width = run(authority, |b| {
        !b.is_ascii_whitespace()
            && !matches!(
                b,
                b'/' | b'?' | b'#' | b'"' | b'\'' | b'`' | b'<' | b'>' | b'\\'
            )
    });
    let at = authority[..width].iter().rposition(|&b| b == b'@')?;
    if !authority
        .get(at + 1)
        .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'[')
    {
        return None;
    }
    let userinfo = &authority[..at];
    let password = userinfo
        .iter()
        .position(|&b| b == b':')
        .is_some_and(|colon| colon + 1 < at)
        || userinfo
            .windows(4)
            .any(|part| part[..3].eq_ignore_ascii_case(b"%3A"));
    (password || shaped_secret(userinfo) == Some(at)).then_some(start..start + at)
}

pub(super) fn pem_marker<'a>(bytes: &'a [u8], prefix: &[u8]) -> Option<(&'a [u8], usize)> {
    if !bytes.get(..prefix.len())?.eq_ignore_ascii_case(prefix) {
        return None;
    }
    let tail = &bytes[prefix.len()..];
    let width = run(&tail[..tail.len().min(49)], |b| {
        b.is_ascii_alphanumeric() || b == b' '
    });
    if width == 0 || width > 48 || !tail[width..].starts_with(b"-----") {
        return None;
    }
    Some((&tail[..width], prefix.len() + width + 5))
}

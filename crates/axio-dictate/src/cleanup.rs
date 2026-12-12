use crate::{Style, TakeMode};

/// A whole-word phrase and the text it inserts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextRule<'a> {
    pub spoken: &'a str,
    pub text: &'a str,
}

/// Clean a final transcript before passing it to `join_spoken`.
///
/// The dictionary runs before snippets. Each pass uses the longest matching
/// phrase and resolves ties in input order. Snippets keep their saved casing
/// and internal whitespace. Casual takes of up to ten spoken words omit an
/// automatic period. Explicit punctuation applies in every style.
pub fn cleanup(
    transcript: &str,
    draft: &str,
    mode: TakeMode,
    style: Style,
    dictionary: &[TextRule<'_>],
    snippets: &[TextRule<'_>],
) -> String {
    let mut tokens = Vec::new();
    tokenize(transcript, false, &mut tokens);
    let mut tokens = clean_speech(&tokens);
    let long_casual_take = style == Style::Casual
        && tokens
            .iter()
            .filter(|token| token.word().is_some())
            .nth(10)
            .is_some();

    if !dictionary.is_empty() {
        tokens = replace(&tokens, dictionary, |out, text| tokenize(text, true, out));
    }
    if !snippets.is_empty() {
        tokens = replace(&tokens, snippets, |out, text| {
            if !text.is_empty() {
                out.push(Token::Literal(text));
            }
        });
    }

    let fresh_sentence = draft
        .trim_end_matches(|ch: char| {
            matches!(ch, '"' | '\'' | '”' | '’' | ')' | ']')
                || (ch.is_whitespace() && !matches!(ch, '\r' | '\n'))
        })
        .chars()
        .next_back()
        .is_none_or(ends_sentence);
    let mut cleaned = render(
        &tokens,
        transcript.len(),
        style != Style::Code,
        fresh_sentence,
    );
    let end = cleaned.trim_end().len();
    let needs_period = fresh_sentence
        && mode == TakeMode::Hold
        && match style {
            Style::Plain => true,
            Style::Casual => long_casual_take,
            Style::Code => false,
        };
    if needs_period
        && cleaned[..end]
            .chars()
            .next_back()
            .is_some_and(|ch| !is_punctuation(ch))
    {
        cleaned.insert(end, '.');
    }
    cleaned
}

#[derive(Clone, Copy)]
enum Token<'a> {
    Word { text: &'a str, keep_case: bool },
    Punctuation(char),
    Literal(&'a str),
}

impl<'a> Token<'a> {
    fn word(self) -> Option<&'a str> {
        match self {
            Self::Word { text, .. } => Some(text),
            _ => None,
        }
    }
}

fn is_punctuation(ch: char) -> bool {
    matches!(ch, '.' | ',' | '?' | '!' | ':' | ';')
}

fn ends_sentence(ch: char) -> bool {
    matches!(ch, '.' | '?' | '!' | '\n' | '\r')
}

fn tokenize<'a>(text: &'a str, keep_case: bool, out: &mut Vec<Token<'a>>) {
    let mut chars = text.char_indices().peekable();
    let mut start = 0;
    let mut previous = ' ';
    while let Some((index, ch)) = chars.next() {
        let punctuation = is_punctuation(ch)
            && !chars.peek().is_some_and(|&(_, next)| match ch {
                '.' => previous.is_alphanumeric() && next.is_alphanumeric(),
                ',' => previous.is_ascii_digit() && next.is_ascii_digit(),
                ':' => matches!(next, '/' | '\\') || next.is_ascii_digit(),
                _ => false,
            });
        if punctuation || ch.is_whitespace() {
            if start < index {
                out.push(Token::Word {
                    text: &text[start..index],
                    keep_case,
                });
            }
            if punctuation || ch == '\n' {
                out.push(Token::Punctuation(ch));
            }
            start = index + ch.len_utf8();
        }
        previous = ch;
    }
    if start < text.len() {
        out.push(Token::Word {
            text: &text[start..],
            keep_case,
        });
    }
}

fn same_word(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        left.eq_ignore_ascii_case(right)
    } else {
        folded_latin(left).eq(folded_latin(right))
    }
}

fn folded_latin(word: &str) -> impl Iterator<Item = char> + '_ {
    // This small decomposition table covers common Latin accents in phrase matching.
    word.chars().flat_map(char::to_lowercase).flat_map(|ch| {
        let (base, mark) = match ch {
            'à' => ('a', '\u{300}'),
            'á' => ('a', '\u{301}'),
            'â' => ('a', '\u{302}'),
            'ã' => ('a', '\u{303}'),
            'ä' => ('a', '\u{308}'),
            'å' => ('a', '\u{30a}'),
            'ç' => ('c', '\u{327}'),
            'è' => ('e', '\u{300}'),
            'é' => ('e', '\u{301}'),
            'ê' => ('e', '\u{302}'),
            'ë' => ('e', '\u{308}'),
            'ì' => ('i', '\u{300}'),
            'í' => ('i', '\u{301}'),
            'î' => ('i', '\u{302}'),
            'ï' => ('i', '\u{308}'),
            'ñ' => ('n', '\u{303}'),
            'ò' => ('o', '\u{300}'),
            'ó' => ('o', '\u{301}'),
            'ô' => ('o', '\u{302}'),
            'õ' => ('o', '\u{303}'),
            'ö' => ('o', '\u{308}'),
            'ù' => ('u', '\u{300}'),
            'ú' => ('u', '\u{301}'),
            'û' => ('u', '\u{302}'),
            'ü' => ('u', '\u{308}'),
            'ý' => ('y', '\u{301}'),
            'ÿ' => ('y', '\u{308}'),
            _ => return [Some(ch), None].into_iter().flatten(),
        };
        [Some(base), Some(mark)].into_iter().flatten()
    })
}

fn leading_punctuation(tokens: &[Token<'_>]) -> usize {
    tokens
        .iter()
        .take_while(|token| matches!(token, Token::Punctuation(_)))
        .count()
}

fn scratch_cue_tail(tokens: &[Token<'_>]) -> Option<usize> {
    let that = leading_punctuation(tokens);
    let next = tokens.get(that)?.word()?;
    let end = that + 1;
    (same_word(next, "that")
        && tokens
            .get(end)
            .is_none_or(|token| matches!(token, Token::Punctuation(_))))
    .then_some(end)
}

fn clean_speech<'a>(mut tokens: &[Token<'a>]) -> Vec<Token<'a>> {
    let mut cleaned = Vec::with_capacity(tokens.len());
    let mut scratched = false;
    let mut removed_filler = false;
    while let Some((&token, rest)) = tokens.split_first() {
        tokens = rest;
        if let Some(word) = token.word() {
            if (same_word(word, "scratch") || same_word(word, "strike"))
                && let Some(end) = scratch_cue_tail(tokens)
            {
                // A pause immediately before the cue still belongs to the clause being removed.
                let clause_end = cleaned
                    .iter()
                    .rposition(|token: &Token<'_>| token.word().is_some())
                    .unwrap_or(0);
                let keep = cleaned[..clause_end]
                    .iter()
                    .rposition(|token| matches!(token, Token::Punctuation(_)))
                    .map_or(0, |pause| pause + 1);
                cleaned.truncate(keep);
                scratched = true;
                tokens = &tokens[end..];
                tokens = &tokens[leading_punctuation(tokens)..];
                removed_filler = false;
                continue;
            }
            if ["um", "uh", "hmm"]
                .iter()
                .any(|filler| same_word(word, filler))
            {
                if cleaned.is_empty() {
                    tokens = &tokens[leading_punctuation(tokens)..];
                } else if let Some(Token::Punctuation(ch)) = cleaned.last()
                    && is_punctuation(*ch)
                    && matches!(tokens.first(), Some(Token::Punctuation(next)) if next == ch)
                {
                    tokens = &tokens[1..];
                }
                removed_filler = true;
                continue;
            }
            if removed_filler
                && cleaned
                    .last()
                    .and_then(|token| token.word())
                    .is_some_and(|last| same_word(word, last))
            {
                removed_filler = false;
                continue;
            }
        }
        cleaned.push(token);
        scratched = false;
        removed_filler = false;
    }
    if scratched && matches!(cleaned.last(), Some(Token::Punctuation(',' | ':' | ';'))) {
        cleaned.pop();
    }
    cleaned
}

fn replace<'a>(
    mut tokens: &[Token<'a>],
    rules: &[TextRule<'a>],
    mut emit: impl FnMut(&mut Vec<Token<'a>>, &'a str),
) -> Vec<Token<'a>> {
    let mut out = Vec::with_capacity(tokens.len());
    while let Some(&first) = tokens.first() {
        if first.word().is_some()
            && let Some((length, text)) = longest_match(tokens, rules)
        {
            emit(&mut out, text);
            tokens = &tokens[length..];
        } else {
            out.push(first);
            tokens = &tokens[1..];
        }
    }
    out
}

fn longest_match<'a>(tokens: &[Token<'a>], rules: &[TextRule<'a>]) -> Option<(usize, &'a str)> {
    let mut best = None;
    let mut longest = 0;
    for rule in rules {
        if let Some(length) = match_phrase(tokens, rule.spoken)
            && length > longest
        {
            longest = length;
            best = Some((length, rule.text));
        }
    }
    best
}

fn match_phrase(tokens: &[Token<'_>], phrase: &str) -> Option<usize> {
    let mut length = 0;
    for (index, expected) in phrase.split_whitespace().enumerate() {
        let actual = tokens.get(index)?.word()?;
        if !same_word(actual, expected) {
            return None;
        }
        length += 1;
    }
    Some(length)
}

fn render(
    mut tokens: &[Token<'_>],
    capacity: usize,
    use_caps: bool,
    mut capitalize: bool,
) -> String {
    let mut text = String::with_capacity(capacity);
    let mut previous_word: Option<&str> = None;
    while let Some(&first) = tokens.first() {
        let punctuation = match first {
            Token::Punctuation(ch) => Some((ch, 1)),
            Token::Word {
                keep_case: false, ..
            } => spoken_punctuation(tokens, previous_word),
            _ => None,
        };
        if let Some((ch, count)) = punctuation {
            text.push(ch);
            capitalize = ends_sentence(ch);
            previous_word = None;
            tokens = &tokens[count..];
            if first.word().is_some()
                && matches!(tokens.first(), Some(Token::Punctuation(raw)) if *raw == ch)
            {
                tokens = &tokens[1..];
            }
            continue;
        }

        if text
            .chars()
            .next_back()
            .is_some_and(|ch| !ch.is_whitespace())
        {
            text.push(' ');
        }
        match first {
            Token::Word {
                text: word,
                keep_case,
            } => {
                if use_caps
                    && capitalize
                    && !keep_case
                    && let Some((index, ch)) = word
                        .char_indices()
                        .find(|&(_, ch)| !matches!(ch, '"' | '\'' | '“' | '‘' | '(' | '[' | '{'))
                        .filter(|&(_, ch)| ch.is_alphabetic())
                {
                    text.push_str(&word[..index]);
                    text.extend(ch.to_uppercase());
                    text.push_str(&word[index + ch.len_utf8()..]);
                } else {
                    text.push_str(word);
                }
                capitalize = false;
                previous_word = Some(word);
            }
            Token::Literal(literal) => {
                text.push_str(literal);
                previous_word = None;
                capitalize = literal
                    .trim_end()
                    .chars()
                    .next_back()
                    .is_some_and(ends_sentence);
            }
            Token::Punctuation(_) => unreachable!(),
        }
        tokens = &tokens[1..];
    }
    text
}

fn spoken_punctuation(tokens: &[Token<'_>], previous_word: Option<&str>) -> Option<(char, usize)> {
    if previous_word.is_some_and(|word| {
        ["a", "an", "the"]
            .iter()
            .any(|article| word.eq_ignore_ascii_case(article))
    }) {
        return None;
    }
    let word = tokens.first()?.word()?;
    for (name, ch) in [
        ("period", '.'),
        ("comma", ','),
        ("colon", ':'),
        ("semicolon", ';'),
    ] {
        if same_word(word, name) {
            return Some((ch, 1));
        }
    }
    let Token::Word {
        text: next,
        keep_case: false,
    } = *tokens.get(1)?
    else {
        return None;
    };
    for (first, second, ch) in [
        ("full", "stop", '.'),
        ("question", "mark", '?'),
        ("exclamation", "mark", '!'),
        ("exclamation", "point", '!'),
    ] {
        if same_word(word, first) && same_word(next, second) {
            return Some((ch, 2));
        }
    }
    None
}

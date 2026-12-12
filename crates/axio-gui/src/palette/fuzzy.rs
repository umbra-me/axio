//! A fuzzy matcher for short names: the query's letters in order, anywhere
//! in the text, scored so the match a person meant comes first. A prefix
//! beats a word start, a word start beats the middle of a word, letters
//! that follow each other beat scattered ones, and fewer letters skipped
//! beats more.
//!
//! Text left over after the last matched letter costs a little, so of two
//! otherwise equal matches the shorter, tighter one wins ("q" finds "quit"
//! before "quick-open").
//!
//! Word starts are after a space or punctuation (`-`, `_`, `.`, `:`, `/`)
//! and at a lower-to-upper case change, so `tt` finds "toggle-theme" and
//! "ToggleTheme" alike.

/// A match: higher scores are better; `positions` are the matched
/// characters' indices (in `char`s) in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    pub positions: Vec<usize>,
}

const MATCH: i32 = 16;
const PREFIX: i32 = 48;
const WORD_START: i32 = 32;
const CONSECUTIVE: i32 = 24;
const CASE: i32 = 1;
/// Per character skipped between two matched letters.
const GAP: i32 = 3;
/// Per character before the first matched letter.
const LEADING: i32 = 1;
/// Per character after the last matched letter.
const TRAILING: i32 = 1;
const NONE: i32 = i32::MIN / 2;

fn word_start(text: &[char], at: usize) -> bool {
    let Some(prev) = at.checked_sub(1).map(|p| text[p]) else {
        return true;
    };
    let ch = text[at];
    matches!(prev, ' ' | '-' | '_' | '.' | ':' | '/' | '(' | '“')
        || (prev.is_lowercase() && ch.is_uppercase())
        || (prev.is_alphabetic() && ch.is_ascii_digit())
}

fn same(q: char, t: char) -> bool {
    q == t || q.to_lowercase().eq(t.to_lowercase())
}

/// Scores `text` against `query`, ignoring case; `None` when the query's
/// letters are not all in it, in order. Spaces in the query are ignored.
pub fn score(query: &str, text: &str) -> Option<Match> {
    let query: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).collect();
    if query.is_empty() {
        return Some(Match {
            score: 0,
            positions: Vec::new(),
        });
    }
    let text: Vec<char> = text.chars().collect();
    let (n, m) = (query.len(), text.len());
    if n > m {
        return None;
    }
    // best[i][j]: the best score with query[..=i] matched and query[i] at
    // text[j]; from[i][j]: where query[i - 1] was then.
    let mut best = vec![vec![NONE; m]; n];
    let mut from = vec![vec![usize::MAX; m]; n];
    for i in 0..n {
        // The best earlier cell to come from, with its gap penalty so far.
        let mut carried = (NONE, usize::MAX);
        for j in i..m {
            if i > 0 && j >= 2 {
                let (score, at) = carried;
                let fresh = best[i - 1][j - 2];
                carried = if fresh - GAP >= score - GAP {
                    (fresh - GAP, j - 2)
                } else {
                    (score - GAP, at)
                };
            }
            if !same(query[i], text[j]) {
                continue;
            }
            let mut here = MATCH;
            if j == 0 {
                here += PREFIX;
            } else if word_start(&text, j) {
                here += WORD_START;
            }
            if query[i] == text[j] {
                here += CASE;
            }
            if i == 0 {
                best[i][j] = here - LEADING * j as i32;
                continue;
            }
            let consecutive = if j >= 1 && best[i - 1][j - 1] > NONE {
                best[i - 1][j - 1] + CONSECUTIVE
            } else {
                NONE
            };
            let (gapped, at) = carried;
            if consecutive == NONE && gapped <= NONE / 2 {
                continue;
            }
            if consecutive >= gapped {
                best[i][j] = consecutive + here;
                from[i][j] = j - 1;
            } else {
                best[i][j] = gapped + here;
                from[i][j] = at;
            }
        }
    }
    let (end, score) = best[n - 1]
        .iter()
        .enumerate()
        .filter(|(_, s)| **s > NONE / 2)
        .map(|(j, s)| (j, s - TRAILING * (m - 1 - j) as i32))
        .max_by_key(|(j, s)| (*s, std::cmp::Reverse(*j)))?;
    let mut positions = vec![0; n];
    let mut j = end;
    for (i, slot) in positions.iter_mut().enumerate().rev() {
        *slot = j;
        j = from[i][j];
    }
    Some(Match { score, positions })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order<'a>(query: &str, texts: &[&'a str]) -> Vec<&'a str> {
        let mut scored: Vec<(i32, &str)> = texts
            .iter()
            .filter_map(|t| score(query, t).map(|m| (m.score, *t)))
            .collect();
        scored.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
        scored.into_iter().map(|(_, t)| t).collect()
    }

    #[test]
    fn letters_must_all_be_there_in_order() {
        assert!(score("qt", "Quit axio").is_some());
        assert!(score("tq", "Quit axio").is_none());
        assert!(score("quitx", "Quit").is_none());
        assert_eq!(score("", "anything").unwrap().score, 0);
        assert_eq!(score("QUIT", "quit").unwrap().positions, [0, 1, 2, 3]);
    }

    #[test]
    fn a_prefix_beats_a_later_word_start() {
        assert_eq!(
            order("re", &["Search threads", "Review changes"]),
            ["Review changes", "Search threads"]
        );
        assert_eq!(
            order("cl", &["Recall", "Close the window"]),
            ["Close the window", "Recall"]
        );
    }

    #[test]
    fn word_starts_beat_the_middle_of_words() {
        assert_eq!(
            order("st", &["Last turn", "Stop the turn"]),
            ["Stop the turn", "Last turn"]
        );
        // Initials across words.
        assert_eq!(
            order("sbld", &["Subtle sandbox", "Switch between light and dark"]),
            ["Switch between light and dark", "Subtle sandbox"]
        );
        assert_eq!(
            score("sbld", "Switch between light and dark")
                .unwrap()
                .positions,
            [0, 7, 15, 25]
        );
    }

    #[test]
    fn camel_and_kebab_boundaries_are_word_starts() {
        let kebab = score("tt", "toggle-theme").unwrap();
        let camel = score("tt", "ToggleTheme").unwrap();
        let middle = score("tt", "settle").unwrap();
        assert_eq!(kebab.positions, [0, 7]);
        assert_eq!(camel.positions, [0, 6]);
        assert!(kebab.score > middle.score && camel.score > middle.score);
        assert_eq!(
            score("ot", "axio::OpenTerminal").unwrap().positions,
            [6, 10]
        );
    }

    #[test]
    fn letters_together_beat_letters_apart() {
        assert_eq!(
            order("ter", &["Toggle the remote", "Show the terminal"]),
            ["Show the terminal", "Toggle the remote"]
        );
        // The best alignment is found, not the first letters that fit.
        assert_eq!(
            score("te", "Go to the terminal").unwrap().positions,
            [10, 11]
        );
    }

    #[test]
    fn of_equal_matches_the_shorter_text_wins() {
        assert_eq!(order("q", &["quick-open", "quit"]), ["quit", "quick-open"]);
    }

    #[test]
    fn spaces_in_the_query_are_ignored() {
        assert_eq!(
            score("clo win", "Close the window").unwrap().positions,
            score("clowin", "Close the window").unwrap().positions
        );
    }

    #[test]
    fn non_ascii_is_matched_by_character() {
        let m = score("ü", "Menü öffnen").unwrap();
        assert_eq!(m.positions, [3]);
        assert!(score("Ö", "Menü öffnen").is_some());
    }
}

//! Session folders and thread titles for the side bar. Core owns discovery,
//! paging and the bounded transcript reader.

use super::model::{Folder, TITLE_CAP, Thread};
use axio_core::session;
use std::path::{Path, PathBuf};

/// Sessions read per folder at first. “Show older” reads this many more.
pub const PAGE: usize = 500;

pub fn folders(home: &Path) -> Result<Vec<PathBuf>, String> {
    session::try_folders(home).map_err(|e| format!("{}: {e}", home.join("sessions").display()))
}

pub fn folder(dir: &Path, limit: usize) -> Result<Folder, String> {
    let (rows, older) = session::recent_page(dir, limit, partial_title)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let threads = rows
        .into_iter()
        .map(|row| {
            let cwd = row.cwd.map(PathBuf::from).filter(|p| p.has_root());
            let label = title(row.title.as_deref().unwrap_or(&row.first_prompt));
            Thread::new(row.path, cwd, label, row.modified)
        })
        .collect();
    Ok(Folder {
        dir: dir.to_path_buf(),
        threads,
        older,
    })
}

fn partial_title(line: &[u8]) -> Option<String> {
    if contains(line, br#""role":"assistant""#) || !contains(line, br#""message""#) {
        return None;
    }
    texts_in_part(line)
}

/// A prompt's first line, trimmed and cut to [`TITLE_CAP`] bytes.
fn title(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let mut end = line.len().min(TITLE_CAP);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_string()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// The first `"text"` value in a cut JSON line that is not added context,
/// as a title: decoded only as far as its first line or [`TITLE_CAP`]. A
/// key cannot occur inside a JSON string, where quotes are escaped.
fn texts_in_part(line: &[u8]) -> Option<String> {
    let line = match std::str::from_utf8(line) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&line[..e.valid_up_to()]).ok()?,
    };
    let mut rest = line;
    while let Some(at) = rest.find(r#""text""#) {
        rest = &rest[at + 6..];
        // `"text"` is also the value of a text block's `type`.
        let Some(value) = rest.trim_start().strip_prefix(':') else {
            continue;
        };
        let Some(value) = value.trim_start().strip_prefix('"') else {
            continue;
        };
        let text = decode_start(value);
        if !text.starts_with('[') {
            return Some(title(&text));
        }
        rest = value;
    }
    None
}

/// Decodes the start of a JSON string's body, up to its closing quote, its
/// first line break, a little past [`TITLE_CAP`] or the end of what is here.
fn decode_start(body: &str) -> String {
    let mut out = String::new();
    let mut chars = body.chars();
    while out.len() <= TITLE_CAP {
        let c = match chars.next() {
            None | Some('"') => break,
            Some('\\') => match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some('b') => '\u{8}',
                Some('f') => '\u{c}',
                Some('u') => {
                    let hex = chars.as_str().get(..4);
                    let Some(hi) = hex.and_then(|h| u32::from_str_radix(h, 16).ok()) else {
                        break;
                    };
                    chars.nth(3);
                    let code = if (0xd800..0xdc00).contains(&hi) {
                        let pair = chars
                            .as_str()
                            .strip_prefix("\\u")
                            .and_then(|s| u32::from_str_radix(s.get(..4)?, 16).ok());
                        match pair {
                            Some(lo) if (0xdc00..0xe000).contains(&lo) => {
                                chars.nth(5);
                                0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00)
                            }
                            _ => 0xfffd,
                        }
                    } else {
                        hi
                    };
                    char::from_u32(code).unwrap_or('\u{fffd}')
                }
                Some(other) => other,
                None => break,
            },
            Some(c) => c,
        };
        if c == '\n' {
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidebar::fixtures::Home;
    use std::time::{Duration, Instant};

    fn summary(bytes: &[u8]) -> Option<Thread> {
        let home = Home::new(&format!("scan-summary-{:?}", std::thread::current().id()));
        let dir = home.0.join("sessions/test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("test.jsonl"), bytes).unwrap();
        folder(&dir, 1).unwrap().threads.pop()
    }

    const MIN: Duration = Duration::from_secs(60);

    fn dir(home: &Home, cwd: &str) -> PathBuf {
        axio_core::session::dir_for(&home.0, Path::new(cwd))
    }

    #[test]
    fn a_saved_session_name_takes_precedence_over_the_first_prompt() {
        let home = Home::new("scan-name");
        let path = home.session("/w/app", "1", &["First prompt"], MIN);
        axio_core::session::Session::open(path)
            .unwrap()
            .set_title("Saved name")
            .unwrap();
        let got = folder(&dir(&home, "/w/app"), PAGE).unwrap();
        assert_eq!(got.threads[0].title, "Saved name");
    }

    #[test]
    fn a_folder_reads_as_threads_newest_first() {
        let home = Home::new("scan-folder");
        let old = home.session("/w/app", "1", &["Fix the parser\nwith care"], 9 * MIN);
        let new = home.session("/w/app", "2", &["Add a test", "And another"], MIN);
        home.session("/w/app", "3", &[], Duration::ZERO); // nothing said yet
        let got = folder(&dir(&home, "/w/app"), PAGE).unwrap();
        let rows: Vec<_> = got
            .threads
            .iter()
            .map(|t| (t.path.clone(), t.title.as_str()))
            .collect();
        assert_eq!(
            rows,
            [(new, "Add a test"), (old, "Fix the parser")],
            "the title is the first prompt's first line"
        );
        assert_eq!(got.threads[0].cwd, Some(PathBuf::from("/w/app")));
        assert_eq!(got.older, 0);
        assert!(folder(&home.0.join("sessions/none"), PAGE).is_err());
    }

    #[test]
    fn context_the_harness_added_is_not_the_title() {
        let text = r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"[Context]\nbranch"},{"type":"text","text":"The ask"}]}}"#;
        let got = summary(format!("{text}\n").as_bytes()).unwrap();
        assert_eq!(got.title, "The ask");
        assert_eq!(got.cwd, None, "no first line, no folder");
        // An image-only prompt is said, but has no title.
        let image = r#"{"type":"message","message":{"role":"user","content":[{"type":"image","media_type":"image/png","data":"AAAA"}]}}"#;
        assert_eq!(summary(format!("{image}\n").as_bytes()).unwrap().title, "");
    }

    #[test]
    fn only_an_absolute_folder_counts_as_where_a_session_ran() {
        let prompt = r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#;
        for (cwd, want) in [
            (r#""/w/app""#, Some(PathBuf::from("/w/app"))),
            (r#""""#, None),
            (r#""relative/dir""#, None),
            (r#""./here""#, None),
            ("7", None),
        ] {
            let header = format!(r#"{{"type":"session","version":1,"cwd":{cwd}}}"#);
            let got = summary(format!("{header}\n{prompt}\n").as_bytes()).unwrap();
            assert_eq!(got.cwd, want, "{cwd}");
        }
    }

    #[test]
    fn a_first_prompt_past_the_cap_is_read_only_as_far_as_its_title() {
        let home = Home::new("scan-huge");
        let huge = format!("Look at this log \u{e9}\u{1F600}\n{}", "x".repeat(3 << 20));
        let path = home.session("/w/app", "1", &[&huge], MIN);
        let got = folder(&dir(&home, "/w/app"), PAGE).unwrap();
        assert_eq!(got.threads.len(), 1);
        assert_eq!(got.threads[0].path, path);
        assert_eq!(got.threads[0].title, "Look at this log \u{e9}\u{1F600}");
        // A single line longer than the title's cap is cut at a character.
        let long = format!("{}\u{e9}", "y".repeat(TITLE_CAP - 1));
        home.session(
            "/w/app",
            "2",
            &[&format!("{long}{}", "z".repeat(1 << 20))],
            Duration::ZERO,
        );
        let got = folder(&dir(&home, "/w/app"), PAGE).unwrap();
        assert_eq!(got.threads[0].title, "y".repeat(TITLE_CAP - 1));
    }

    #[test]
    fn escapes_in_a_cut_line_decode() {
        assert_eq!(decode_start(r#"a\"b\\cé😀 d"tail"#), "a\"b\\cé😀 d");
        assert_eq!(decode_start(r#"one\ntwo"#), "one");
        assert_eq!(decode_start(r#"cut \u00"#), "cut ");
        assert_eq!(decode_start(r#"lone \ud83d x"#), "lone \u{fffd} x");
        assert_eq!(
            texts_in_part(br#"{"message":{"content":[{"text":"[ctx]","type":"text"},{"text" : "Real one\nmore"#),
            Some("Real one".to_string())
        );
    }

    #[test]
    fn what_is_kept_stays_small_however_long_the_first_prompts() {
        // A folder of many sessions, some with first prompts of 4 MiB on
        // one line: only a page of them is read, and of each only a title.
        let home = Home::new("scan-memory");
        let huge = "a".repeat(4 << 20);
        for n in 0..8 {
            home.session(
                "/w/app",
                &format!("big-{n}"),
                &[&huge],
                Duration::from_secs(n),
            );
        }
        for n in 0..(PAGE as u64 + 100) {
            home.session(
                "/w/app",
                &format!("{n}"),
                &["Small one"],
                Duration::from_secs(100 + n),
            );
        }
        let read = folder(&dir(&home, "/w/app"), PAGE).unwrap();
        assert_eq!((read.threads.len(), read.older), (PAGE, 108));
        assert!(read.threads[..8].iter().all(|t| t.title.len() == TITLE_CAP));
        let catalog = crate::sidebar::model::Catalog::build([&read]);
        let kept = catalog.retained_bytes();
        // 32 MiB of prompts on disk; a page's titles and paths in memory.
        assert!(kept < 1 << 20, "{kept} bytes kept");
    }

    #[test]
    fn a_folder_reads_its_newest_page_and_counts_the_rest() {
        let home = Home::new("scan-page");
        for n in 0..7 {
            home.session(
                "/w/app",
                &format!("{n}"),
                &[&format!("Task {n}")],
                (n + 1) * MIN,
            );
        }
        let got = folder(&dir(&home, "/w/app"), 5).unwrap();
        let titles: Vec<_> = got.threads.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["Task 0", "Task 1", "Task 2", "Task 3", "Task 4"]);
        assert_eq!(got.older, 2);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let home = Home::new("scan-links");
        let real = home.session("/w/app", "1", &["Real"], MIN);
        let outside = home.0.join("outside.jsonl");
        std::fs::copy(&real, &outside).unwrap();
        let app = dir(&home, "/w/app");
        std::os::unix::fs::symlink(&outside, app.join("2.jsonl")).unwrap();
        std::os::unix::fs::symlink(&app, home.0.join("sessions/-linked-")).unwrap();
        let got = folder(&app, PAGE).unwrap();
        assert_eq!(got.threads.len(), 1);
        assert_eq!(got.threads[0].path, real);
        assert_eq!(folders(&home.0).unwrap(), [app]);
    }

    #[test]
    fn a_session_without_its_first_line_still_lists() {
        let home = Home::new("scan-headless");
        let dir = home.0.join("sessions/-old-");
        home.write(&dir, None, "1", &["From before"], MIN);
        let got = folder(&dir, PAGE).unwrap();
        assert_eq!(got.threads.len(), 1);
        assert_eq!(got.threads[0].cwd, None);
        assert_eq!(got.threads[0].title, "From before");
    }

    #[test]
    fn the_folders_are_those_under_sessions() {
        let home = Home::new("scan-folders");
        assert_eq!(folders(&home.0), Ok(Vec::new()), "no sessions folder yet");
        home.session("/w/a", "1", &["a"], MIN);
        home.session("/w/b", "1", &["b"], MIN);
        std::fs::write(home.0.join("sessions/stray.jsonl"), "").unwrap();
        let mut got = folders(&home.0).unwrap();
        got.sort();
        assert_eq!(got, [dir(&home, "/w/a"), dir(&home, "/w/b")]);
        // A sessions "folder" that cannot be listed is an error, not empty.
        let broken = Home::new("scan-folders-broken");
        std::fs::write(broken.0.join("sessions"), "").unwrap();
        assert!(folders(&broken.0).is_err());
    }

    #[test]
    fn five_thousand_sessions_read_in_bounded_time() {
        let home = Home::new("scan-5000");
        for p in 0..50 {
            for t in 0..100 {
                home.session(
                    &format!("/w/project-{p}"),
                    &format!("{t}"),
                    &[&format!("Task {t} of project {p}")],
                    Duration::from_secs(p * 100 + t),
                );
            }
        }
        let start = Instant::now();
        let found: usize = folders(&home.0)
            .unwrap()
            .iter()
            .map(|d| folder(d, PAGE).unwrap().threads.len())
            .sum();
        let took = start.elapsed();
        assert_eq!(found, 5_000);
        // About 0.3 s here, on one thread in a debug build; the app reads
        // four folders at once. The bound leaves room for slow runners.
        assert!(took < Duration::from_secs(5), "{took:?}");
        eprintln!("5,000 sessions read in {took:?}");
    }
}

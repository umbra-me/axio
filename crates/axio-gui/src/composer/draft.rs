//! Drafts, one per thread in each window, so two windows on one thread
//! never type into each other; a stash per thread, shared by its windows;
//! and saved prompts by name. The stash and saved prompts persist through
//! [`super::store`]; open drafts last as long as their window.

use super::Outgoing;
use super::attach::{Attachment, Kind};
use super::mention::Mention;
use super::store::{self, Read};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};

pub const ATTACHMENTS: usize = 20;
/// Inline bytes one prompt carries; past it, files go by reference.
pub const INLINE_TOTAL: u64 = 8 * 1024 * 1024;
/// Drafts kept stashed per thread; past it the oldest goes.
pub const STASH: usize = 100;
pub const SAVED: usize = 200;
pub const NAME: usize = 80;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    text: String,
    /// A byte offset on a character boundary.
    cursor: usize,
    attachments: Vec<Attachment>,
    quote: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    TooMany,
    Already,
}

impl Draft {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    pub fn quote(&self) -> Option<&str> {
        self.quote.as_deref()
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty() && self.quote.is_none()
    }

    pub fn set_text(&mut self, text: impl Into<String>, cursor: usize) {
        self.text = text.into();
        self.set_cursor(cursor);
    }

    pub fn set_cursor(&mut self, at: usize) {
        let mut at = at.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        self.cursor = at;
    }

    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    /// The mention at the cursor, spaced from the words around it.
    pub fn insert_mention(&mut self, mention: &Mention) {
        let before = self.text[..self.cursor].chars().next_back();
        let after = self.text[self.cursor..].chars().next();
        let mut token = String::new();
        if before.is_some_and(|c| !c.is_whitespace()) {
            token.push(' ');
        }
        token.push_str(&mention.to_text());
        if !after.is_some_and(char::is_whitespace) {
            token.push(' ');
        }
        self.insert(&token);
    }

    /// Adds `attachment`. When the inline total would pass
    /// [`INLINE_TOTAL`], it goes by reference instead.
    pub fn attach(&mut self, attachment: Attachment) -> Result<(), Refusal> {
        if self
            .attachments
            .iter()
            .any(|a| a.path() == attachment.path())
        {
            return Err(Refusal::Already);
        }
        if self.attachments.len() >= ATTACHMENTS {
            return Err(Refusal::TooMany);
        }
        let inline: u64 = self.attachments.iter().map(Attachment::inline_bytes).sum();
        let attachment = match attachment {
            Attachment::Inline { path, kind, bytes } if inline + bytes > INLINE_TOTAL => {
                Attachment::Reference { path, kind, bytes }
            }
            other => other,
        };
        self.attachments.push(attachment);
        Ok(())
    }

    pub fn detach(&mut self, path: &str) {
        self.attachments.retain(|a| a.path() != path);
    }

    pub fn set_quote(&mut self, quote: Option<String>) {
        self.quote = quote.filter(|q| !q.trim().is_empty());
    }

    /// What a send carries: the quote as `> ` lines above the text.
    pub fn outgoing(&self) -> Outgoing {
        let mut text = String::new();
        if let Some(quote) = &self.quote {
            for line in quote.trim_end().lines() {
                text.push('>');
                if !line.is_empty() {
                    text.push(' ');
                    text.push_str(line);
                }
                text.push('\n');
            }
            if !self.text.is_empty() {
                text.push('\n');
            }
        }
        text.push_str(&self.text);
        Outgoing {
            text: text.trim_end_matches('\n').to_string(),
            attachments: self.attachments.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stashed {
    pub draft: Draft,
    /// When it was stashed, from the caller's clock.
    pub at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveRefusal {
    Name,
    Full,
}

/// A window, as the app numbers them while it runs.
pub type Window = u64;

/// A file [`Drafts::load`] could not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    /// Moved here, as it was.
    Aside(PathBuf),
    /// Left in place; [`Drafts::save`] will not write over it.
    Stuck,
}

#[derive(Debug, Default)]
pub struct Drafts {
    open: HashMap<(String, Window), Draft>,
    stashes: BTreeMap<String, Vec<Stashed>>,
    saved: Vec<Saved>,
    stuck: bool,
}

const VERSION: u64 = 1;

impl Drafts {
    pub fn draft(&self, thread: &str, window: Window) -> Option<&Draft> {
        self.open.get(&(thread.to_string(), window))
    }

    pub fn draft_mut(&mut self, thread: &str, window: Window) -> &mut Draft {
        self.open.entry((thread.to_string(), window)).or_default()
    }

    pub fn close_window(&mut self, window: Window) {
        self.open.retain(|(_, w), _| *w != window);
    }

    /// The thread's stash, oldest first; the last is the top.
    pub fn stashed(&self, thread: &str) -> &[Stashed] {
        self.stashes.get(thread).map_or(&[], Vec::as_slice)
    }

    /// Puts the window's draft on the thread's stash and clears it.
    pub fn stash(&mut self, thread: &str, window: Window, at: u64) -> bool {
        let Some(draft) = self.open.get_mut(&(thread.to_string(), window)) else {
            return false;
        };
        if draft.is_empty() {
            return false;
        }
        let draft = std::mem::take(draft);
        self.push(thread, Stashed { draft, at });
        true
    }

    /// Takes the top of the stash into the window's draft. A draft already
    /// there takes its place on the stash, so nothing is lost.
    pub fn unstash(&mut self, thread: &str, window: Window, at: u64) -> bool {
        let Some(top) = self.stashes.get_mut(thread).and_then(Vec::pop) else {
            return false;
        };
        let draft = std::mem::replace(self.draft_mut(thread, window), top.draft);
        if !draft.is_empty() {
            self.push(thread, Stashed { draft, at });
        }
        true
    }

    fn push(&mut self, thread: &str, stashed: Stashed) {
        let stack = self.stashes.entry(thread.to_string()).or_default();
        stack.push(stashed);
        if stack.len() > STASH {
            stack.remove(0);
        }
    }

    pub fn saved(&self) -> &[Saved] {
        &self.saved
    }

    /// Saves `text` under `name`, replacing a prompt of that name in place.
    pub fn save_prompt(&mut self, name: &str, text: &str) -> Result<(), SaveRefusal> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > NAME {
            return Err(SaveRefusal::Name);
        }
        if let Some(saved) = self.saved.iter_mut().find(|s| s.name == name) {
            saved.text = text.into();
        } else if self.saved.len() >= SAVED {
            return Err(SaveRefusal::Full);
        } else {
            self.saved.push(Saved {
                name: name.into(),
                text: text.into(),
            });
        }
        Ok(())
    }

    pub fn remove_saved(&mut self, name: &str) {
        self.saved.retain(|s| s.name != name.trim());
    }

    /// Loads the stash and saved prompts from `path`. A file that cannot
    /// be read is moved aside when it can be, and never written over.
    pub fn load(path: &Path) -> (Self, Option<Unread>) {
        let mut drafts = Self::default();
        let value = match store::read(path) {
            Read::Missing => return (drafts, None),
            Read::Found(value) => value,
            Read::Corrupt { aside } => return (drafts, Some(Unread::Aside(aside))),
            Read::Stuck => {
                drafts.stuck = true;
                return (drafts, Some(Unread::Stuck));
            }
        };
        if value.get("version").and_then(Value::as_u64) != Some(VERSION) {
            return match store::aside(path) {
                Read::Corrupt { aside } => (drafts, Some(Unread::Aside(aside))),
                _ => {
                    drafts.stuck = true;
                    (drafts, Some(Unread::Stuck))
                }
            };
        }
        for saved in value["saved"].as_array().into_iter().flatten() {
            if let (Some(name), Some(text)) = (saved["name"].as_str(), saved["text"].as_str()) {
                let _ = drafts.save_prompt(name, text);
            }
        }
        for (thread, stack) in value["stashes"].as_object().into_iter().flatten() {
            for entry in stack.as_array().into_iter().flatten() {
                if let Some(stashed) = stashed_from(entry) {
                    drafts.push(thread, stashed);
                }
            }
        }
        (drafts, None)
    }

    /// Writes the stash and saved prompts. Past the file cap, the oldest
    /// stashed drafts are left out.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if self.stuck {
            return Err(io::Error::other(
                "the composer file could not be read or moved aside, so it is left as it is",
            ));
        }
        let saved: Vec<Value> = self
            .saved
            .iter()
            .map(|s| json!({"name": s.name, "text": s.text}))
            .collect();
        let mut entries: Vec<(u64, &str, Value, usize)> = Vec::new();
        for (thread, stack) in &self.stashes {
            for stashed in stack {
                let value = stashed_to(stashed);
                let size = serde_json::to_vec(&value).map_or(0, |v| v.len()) + 1;
                entries.push((stashed.at, thread, value, size));
            }
        }
        let whole = |entries: &[(u64, &str, Value, usize)]| {
            let mut stashes = serde_json::Map::new();
            for (_, thread, value, _) in entries {
                stashes
                    .entry(thread.to_string())
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .unwrap()
                    .push(value.clone());
            }
            json!({"version": VERSION, "saved": saved, "stashes": stashes})
        };
        let mut size = serde_json::to_vec(&whole(&entries))?.len();
        if size > store::MAX_BYTES {
            let mut oldest: Vec<usize> = (0..entries.len()).collect();
            oldest.sort_by_key(|&i| entries[i].0);
            let mut drop = vec![false; entries.len()];
            for i in oldest {
                if size <= store::MAX_BYTES {
                    break;
                }
                drop[i] = true;
                size -= entries[i].3;
            }
            let mut n = 0;
            entries.retain(|_| {
                n += 1;
                !drop[n - 1]
            });
        }
        store::write(path, &whole(&entries))
    }
}

fn stashed_to(stashed: &Stashed) -> Value {
    let draft = &stashed.draft;
    let attachments: Vec<Value> = draft.attachments.iter().map(attachment_to).collect();
    json!({
        "text": draft.text,
        "cursor": draft.cursor,
        "quote": draft.quote,
        "attachments": attachments,
        "at": stashed.at,
    })
}

fn stashed_from(value: &Value) -> Option<Stashed> {
    let mut draft = Draft::default();
    draft.set_text(
        value["text"].as_str()?,
        value["cursor"].as_u64().unwrap_or(0) as usize,
    );
    draft.set_quote(value["quote"].as_str().map(str::to_string));
    for attachment in value["attachments"].as_array().into_iter().flatten() {
        if let Some(attachment) = attachment_from(attachment) {
            let _ = draft.attach(attachment);
        }
    }
    Some(Stashed {
        draft,
        at: value["at"].as_u64()?,
    })
}

fn attachment_to(attachment: &Attachment) -> Value {
    let kind = |kind: &Kind| match kind {
        Kind::Text => "text",
        Kind::Image => "image",
    };
    match attachment {
        Attachment::Inline {
            path,
            kind: k,
            bytes,
        } => {
            json!({"kind": "inline", "path": path, "type": kind(k), "bytes": bytes})
        }
        Attachment::Reference {
            path,
            kind: k,
            bytes,
        } => {
            json!({"kind": "reference", "path": path, "type": kind(k), "bytes": bytes})
        }
        Attachment::Folder { path } => json!({"kind": "folder", "path": path}),
    }
}

fn attachment_from(value: &Value) -> Option<Attachment> {
    let path = value["path"].as_str()?.to_string();
    let kind = || match value["type"].as_str()? {
        "text" => Some(Kind::Text),
        "image" => Some(Kind::Image),
        _ => None,
    };
    let bytes = || value["bytes"].as_u64();
    Some(match value["kind"].as_str()? {
        "inline" => Attachment::Inline {
            path,
            kind: kind()?,
            bytes: bytes()?,
        },
        "reference" => Attachment::Reference {
            path,
            kind: kind()?,
            bytes: bytes()?,
        },
        "folder" => Attachment::Folder { path },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::attach::tests::Scratch;
    use std::fs;

    fn inline(path: &str, bytes: u64) -> Attachment {
        Attachment::Inline {
            path: path.into(),
            kind: Kind::Text,
            bytes,
        }
    }

    #[test]
    fn two_windows_on_one_thread_keep_their_own_drafts() {
        let mut drafts = Drafts::default();
        drafts.draft_mut("t1", 1).set_text("from window one", 4);
        drafts.draft_mut("t1", 2).set_text("two", 3);
        drafts.draft_mut("t1", 2).set_quote(Some("quoted".into()));
        drafts.draft_mut("t1", 1).attach(inline("a.rs", 3)).unwrap();
        let one = drafts.draft("t1", 1).unwrap();
        let two = drafts.draft("t1", 2).unwrap();
        assert_eq!(
            (one.text(), one.cursor(), one.quote()),
            ("from window one", 4, None)
        );
        assert_eq!(
            (two.text(), two.cursor(), two.quote()),
            ("two", 3, Some("quoted"))
        );
        assert!(two.attachments().is_empty());
        assert!(drafts.draft("t2", 1).is_none());
        drafts.close_window(1);
        assert!(drafts.draft("t1", 1).is_none());
        assert_eq!(drafts.draft("t1", 2).unwrap().text(), "two");
    }

    #[test]
    fn the_cursor_stays_on_a_character() {
        let mut draft = Draft::default();
        draft.set_text("héllo", 2);
        assert_eq!(draft.cursor(), 1);
        draft.set_cursor(99);
        assert_eq!(draft.cursor(), 6);
        draft.set_cursor(1);
        draft.insert("é");
        assert_eq!((draft.text(), draft.cursor()), ("hééllo", 3));
    }

    #[test]
    fn mentions_are_spaced_from_their_neighbours() {
        let mut draft = Draft::default();
        draft.set_text("see now", 3);
        draft.insert_mention(&Mention::File("a b.rs".into()));
        assert_eq!(draft.text(), "see @\"a b.rs\" now");
        assert_eq!(draft.cursor(), "see @\"a b.rs\"".len());
        let mut draft = Draft::default();
        draft.insert_mention(&Mention::Thread("T-1".into()));
        assert_eq!((draft.text(), draft.cursor()), ("@thread:T-1 ", 12));
    }

    #[test]
    fn attachments_cap_and_fall_back_to_references() {
        let mut draft = Draft::default();
        draft.attach(inline("big", INLINE_TOTAL - 10)).unwrap();
        assert_eq!(draft.attach(inline("big", 1)), Err(Refusal::Already));
        draft.attach(inline("more", 11)).unwrap();
        assert_eq!(
            draft.attachments()[1],
            Attachment::Reference {
                path: "more".into(),
                kind: Kind::Text,
                bytes: 11
            }
        );
        for n in 2..ATTACHMENTS {
            draft
                .attach(Attachment::Folder {
                    path: format!("d{n}"),
                })
                .unwrap();
        }
        assert_eq!(
            draft.attach(Attachment::Folder { path: "x".into() }),
            Err(Refusal::TooMany)
        );
        draft.detach("big");
        assert_eq!(draft.attachments().len(), ATTACHMENTS - 1);
    }

    #[test]
    fn a_quote_goes_above_the_text() {
        let mut draft = Draft::default();
        draft.set_text("why?", 0);
        draft.set_quote(Some("line one\n\nline three".into()));
        assert_eq!(draft.outgoing().text, "> line one\n>\n> line three\n\nwhy?");
        draft.set_quote(Some("   ".into()));
        assert_eq!(draft.outgoing().text, "why?");
        assert!(!draft.is_empty());
        assert!(Draft::default().is_empty());
    }

    #[test]
    fn the_stash_is_a_stack_per_thread() {
        let mut drafts = Drafts::default();
        assert!(!drafts.stash("t", 1, 1), "nothing to stash");
        drafts.draft_mut("t", 1).set_text("first", 5);
        assert!(drafts.stash("t", 1, 10));
        assert!(drafts.draft("t", 1).unwrap().is_empty());
        drafts.draft_mut("t", 1).set_text("second", 0);
        drafts.stash("t", 1, 11);
        assert!(drafts.stashed("other").is_empty());
        // The other window on the thread sees the same stash.
        assert!(drafts.unstash("t", 2, 12));
        assert_eq!(drafts.draft("t", 2).unwrap().text(), "second");
        // Unstashing over a draft swaps it onto the stash.
        assert!(drafts.unstash("t", 2, 13));
        assert_eq!(drafts.draft("t", 2).unwrap().text(), "first");
        let left: Vec<_> = drafts.stashed("t").iter().map(|s| s.draft.text()).collect();
        assert_eq!(left, ["second"]);
        for n in 0..STASH + 5 {
            drafts.draft_mut("t", 1).set_text(format!("d{n}"), 0);
            drafts.stash("t", 1, 100 + n as u64);
        }
        assert_eq!(drafts.stashed("t").len(), STASH);
        assert_eq!(drafts.stashed("t")[0].draft.text(), "d5");
    }

    #[test]
    fn saved_prompts_by_name() {
        let mut drafts = Drafts::default();
        drafts.save_prompt(" review ", "Review the diff").unwrap();
        drafts.save_prompt("tests", "Run the tests").unwrap();
        drafts.save_prompt("review", "Review it again").unwrap();
        let names: Vec<_> = drafts
            .saved()
            .iter()
            .map(|s| (&*s.name, &*s.text))
            .collect();
        assert_eq!(
            names,
            [("review", "Review it again"), ("tests", "Run the tests")]
        );
        assert_eq!(drafts.save_prompt("  ", "x"), Err(SaveRefusal::Name));
        assert_eq!(
            drafts.save_prompt(&"n".repeat(NAME + 1), "x"),
            Err(SaveRefusal::Name)
        );
        drafts.remove_saved("tests");
        for n in 1..SAVED {
            drafts.save_prompt(&format!("p{n}"), "x").unwrap();
        }
        assert_eq!(drafts.save_prompt("one more", "x"), Err(SaveRefusal::Full));
        drafts.save_prompt("p1", "replacing still works").unwrap();
    }

    #[test]
    fn the_stash_and_saved_prompts_persist() {
        let scratch = Scratch::new("drafts");
        let path = scratch.0.join("composer.json");
        let mut drafts = Drafts::default();
        let draft = drafts.draft_mut("t1", 1);
        draft.set_text("stashed text", 3);
        draft.set_quote(Some("q".into()));
        draft.attach(inline("src/a.rs", 3)).unwrap();
        draft
            .attach(Attachment::Folder { path: "src".into() })
            .unwrap();
        drafts.stash("t1", 1, 42);
        drafts.save_prompt("review", "Review the diff").unwrap();
        drafts
            .draft_mut("t1", 1)
            .set_text("open drafts are not saved", 0);
        drafts.save(&path).unwrap();

        let (back, unread) = Drafts::load(&path);
        assert_eq!(unread, None);
        assert_eq!(back.stashed("t1"), drafts.stashed("t1"));
        assert_eq!(back.saved(), drafts.saved());
        assert!(back.draft("t1", 1).is_none());
        let (empty, unread) = Drafts::load(&scratch.0.join("none.json"));
        assert_eq!((empty.saved().len(), unread), (0, None));
    }

    #[test]
    fn a_corrupt_file_is_preserved_and_the_app_starts_empty() {
        let scratch = Scratch::new("drafts");
        let path = scratch.file("composer.json", b"{\"version\":1,\"saved\":[");
        let (mut drafts, unread) = Drafts::load(&path);
        let Some(Unread::Aside(aside)) = unread else {
            panic!("not moved aside: {unread:?}");
        };
        assert!(drafts.saved().is_empty());
        drafts.save_prompt("new", "after").unwrap();
        drafts.save(&path).unwrap();
        assert_eq!(fs::read(&aside).unwrap(), b"{\"version\":1,\"saved\":[");
        assert_eq!(Drafts::load(&path).0.saved().len(), 1);
        // A file of another version is kept aside too, not misread.
        fs::write(&path, br#"{"version":9,"saved":[]}"#).unwrap();
        assert!(matches!(Drafts::load(&path).1, Some(Unread::Aside(_))));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_moved_is_never_written_over() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("drafts");
        let dir = scratch.0.join("locked");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("composer.json");
        fs::write(&path, b"garbage").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let (mut drafts, unread) = Drafts::load(&path);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(unread, Some(Unread::Stuck));
        drafts.save_prompt("p", "t").unwrap();
        assert!(drafts.save(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"garbage");
    }

    #[test]
    fn entries_of_the_wrong_shape_are_skipped() {
        let scratch = Scratch::new("drafts");
        let path = scratch.file(
            "composer.json",
            br#"{"version":1,
                "saved":[{"name":"ok","text":"t"},{"name":5},"x"],
                "stashes":{"t":[{"text":"kept","at":1},{"at":2},
                    {"text":"odd attachment","at":3,"attachments":[{"kind":"?"}]}]}}"#,
        );
        let (drafts, unread) = Drafts::load(&path);
        assert_eq!(unread, None);
        assert_eq!(drafts.saved().len(), 1);
        let texts: Vec<_> = drafts.stashed("t").iter().map(|s| s.draft.text()).collect();
        assert_eq!(texts, ["kept", "odd attachment"]);
        assert!(drafts.stashed("t")[1].draft.attachments().is_empty());
    }

    #[test]
    fn past_the_file_cap_the_oldest_stash_goes() {
        let scratch = Scratch::new("drafts");
        let path = scratch.0.join("composer.json");
        let mut drafts = Drafts::default();
        let chunk = "x".repeat(store::MAX_BYTES / 4);
        for (n, thread) in ["a", "b", "a", "b", "a"].iter().enumerate() {
            drafts
                .draft_mut(thread, 1)
                .set_text(format!("{n}{chunk}"), 0);
            drafts.stash(thread, 1, n as u64);
        }
        drafts.save(&path).unwrap();
        let (back, _) = Drafts::load(&path);
        let kept: Vec<u64> = ["a", "b"]
            .iter()
            .flat_map(|t| back.stashed(t).iter().map(|s| s.at))
            .collect();
        assert_eq!(kept, [2, 4, 3]);
    }
}

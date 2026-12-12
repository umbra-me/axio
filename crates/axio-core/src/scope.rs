//! What `axio work --read` and `--write` let the file tools touch. Read may
//! open anything in either list; Write and Edit only what is under
//! `--write`; Grep and Glob search only inside either. Paths are judged
//! where they really lead (`sandbox::resolve`: symlinks followed, a `..`
//! that cannot be resolved refused), and every refusal is kept for the
//! result. Bash is not judged here: `axio work` refuses to offer it with a
//! scope until its sandbox confines reads.

use crate::tool_status::tool_status_text;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One `--read` or `--write` path: as given, and where it really leads.
#[derive(Debug)]
struct Entry {
    real: PathBuf,
}

/// The lines of a `--read path:A-B` that the brief carries.
#[derive(Debug, PartialEq)]
pub struct Section {
    pub given: String,
    pub real: PathBuf,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Default)]
struct Log {
    refused: Vec<Value>,
    outside: Vec<Value>,
}

#[derive(Debug)]
pub struct Scope {
    read: Vec<Entry>,
    write: Vec<Entry>,
    sections: Vec<Section>,
    log: Mutex<Log>,
}

/// `path:A-B` split into the path and its 1-based line range. A colon not
/// followed by `A-B` is part of the path (`C:\x`, `a:b`).
pub fn split_range(arg: &str) -> (&str, Option<(usize, usize)>) {
    if let Some((path, range)) = arg.rsplit_once(':')
        && let Some((a, b)) = range.split_once('-')
        && let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>())
    {
        return (path, Some((a, b)));
    }
    (arg, None)
}

fn real(cwd: &Path, given: &str) -> Result<PathBuf, String> {
    crate::sandbox::resolve(&crate::path::resolve(cwd, given))
        .ok_or_else(|| format!("{given}: cannot tell where this path leads"))
}

impl Scope {
    /// The scope for these `--read` and `--write` arguments, relative to
    /// `cwd`. A `--read` must exist; a `--write` may be a file to create.
    pub fn new(cwd: &Path, reads: &[String], writes: &[String]) -> Result<Scope, String> {
        let mut read = Vec::new();
        let mut sections = Vec::new();
        for arg in reads {
            let (given, range) = split_range(arg);
            let path = real(cwd, given)?;
            let meta = std::fs::metadata(&path).map_err(|e| format!("--read {given}: {e}"))?;
            if let Some((start, end)) = range {
                if !meta.is_file() {
                    return Err(format!("--read {arg}: a line range needs a file"));
                }
                if start == 0 || end < start {
                    return Err(format!("--read {arg}: lines count from 1, A-B with A ≤ B"));
                }
                sections.push(Section {
                    given: given.to_string(),
                    real: path.clone(),
                    start,
                    end,
                });
            }
            read.push(Entry { real: path });
        }
        let mut write = Vec::new();
        for given in writes {
            write.push(Entry {
                real: real(cwd, given)?,
            });
        }
        Ok(Scope {
            read,
            write,
            sections,
            log: Mutex::default(),
        })
    }

    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    /// Whether a folder is in scope, so Grep and Glob are worth offering.
    pub fn has_folder(&self) -> bool {
        self.read.iter().chain(&self.write).any(|e| e.real.is_dir())
    }

    fn inside(entries: &[Entry], path: &Path) -> bool {
        entries.iter().any(|e| path.starts_with(&e.real))
    }

    fn readable(&self, path: &Path) -> bool {
        Self::inside(&self.read, path) || Self::inside(&self.write, path)
    }

    /// Why the tool call may not run, or `None` when it may. Refusals are
    /// kept for the result.
    pub fn refuse(&self, name: &str, input: &Value, cwd: &Path) -> Option<String> {
        let (given, why) = match name {
            "Read" | "Write" | "Edit" => {
                let given = input["file_path"].as_str()?.to_string();
                let why = match crate::sandbox::resolve(&crate::path::resolve(cwd, &given)) {
                    None => Some("cannot tell where this path leads".to_string()),
                    Some(p) if name == "Read" => {
                        if self.readable(&p) {
                            self.note_read(&p, &given, input);
                            None
                        } else {
                            Some("outside --read and --write".into())
                        }
                    }
                    Some(p) if !Self::inside(&self.write, &p) => Some("outside --write".into()),
                    Some(p) if linked_elsewhere(&p) => {
                        Some("the file has other hard links, which may lead outside --write".into())
                    }
                    Some(_) => None,
                };
                (given, why)
            }
            "Grep" | "Glob" => {
                // As search.rs finds its folder: joined to the working
                // directory, with no ~ expansion.
                let given = input["path"].as_str().unwrap_or(".").to_string();
                let why = match crate::sandbox::resolve(&cwd.join(&given)) {
                    Some(p) if self.readable(&p) => None,
                    Some(_) => Some("searches outside --read and --write".to_string()),
                    None => Some("cannot tell where this path leads".to_string()),
                };
                (given, why)
            }
            _ => return None,
        };
        let why = why?;
        if let Ok(mut log) = self.log.lock() {
            log.refused
                .push(json!({"tool": name, "path": given, "why": why}));
        }
        Some(format!(
            concat!(tool_status_text!(WORK_SCOPE_REFUSAL_PREFIX), "{}: {}."),
            given, why
        ))
    }

    /// Notes a Read of a file with inlined sections that reaches past them.
    fn note_read(&self, real: &Path, given: &str, input: &Value) {
        let sections: Vec<&Section> = self.sections.iter().filter(|s| s.real == real).collect();
        if sections.is_empty() {
            return;
        }
        let offset = input["offset"].as_u64().unwrap_or(1).max(1) as usize;
        let last = input["limit"]
            .as_u64()
            .map(|l| offset + (l as usize).max(1) - 1);
        let inside = sections
            .iter()
            .any(|s| offset >= s.start && last.is_some_and(|l| l <= s.end));
        if !inside && let Ok(mut log) = self.log.lock() {
            let ranges: Vec<String> = sections
                .iter()
                .map(|s| format!("{}-{}", s.start, s.end))
                .collect();
            log.outside.push(json!({
                "path": given,
                "offset": offset,
                "limit": input["limit"],
                "sections": ranges,
            }));
        }
    }

    /// The refusals so far, as the result lists them.
    pub fn refused(&self) -> Vec<Value> {
        self.log
            .lock()
            .map(|l| l.refused.clone())
            .unwrap_or_default()
    }

    /// Reads of an inlined file that went past its section.
    pub fn outside_sections(&self) -> Vec<Value> {
        self.log
            .lock()
            .map(|l| l.outside.clone())
            .unwrap_or_default()
    }
}

/// A file with more than one name: writing it through this one would
/// change it wherever else it is linked.
#[cfg(unix)]
fn linked_elsewhere(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.nlink() > 1)
}

#[cfg(not(unix))]
fn linked_elsewhere(_: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let p = std::env::temp_dir().join(format!("axio-scope-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(p.join("src")).unwrap();
            std::fs::create_dir_all(p.join("other")).unwrap();
            std::fs::write(p.join("src/a.rs"), "1\n2\n3\n4\n5\n").unwrap();
            std::fs::write(p.join("src/b.rs"), "b\n").unwrap();
            std::fs::write(p.join("other/secret.txt"), "s\n").unwrap();
            Dir(crate::sandbox::resolve(&p).unwrap())
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn read(path: &str) -> Value {
        json!({"file_path": path})
    }

    #[test]
    fn ranges_split_only_when_they_are_ranges() {
        assert_eq!(
            split_range("src/a.rs:40-120"),
            ("src/a.rs", Some((40, 120)))
        );
        assert_eq!(split_range("src/a.rs"), ("src/a.rs", None));
        assert_eq!(split_range(r"C:\x\a.rs"), (r"C:\x\a.rs", None));
        assert_eq!(split_range("a:b"), ("a:b", None));
    }

    #[test]
    fn read_covers_both_lists_and_write_only_its_own() {
        let d = Dir::new("lists");
        let scope = Scope::new(&d.0, &s(&["src/a.rs"]), &s(&["src/b.rs"])).unwrap();
        assert_eq!(scope.refuse("Read", &read("src/a.rs"), &d.0), None);
        assert_eq!(scope.refuse("Read", &read("src/b.rs"), &d.0), None);
        assert!(
            scope
                .refuse("Read", &read("other/secret.txt"), &d.0)
                .is_some()
        );
        assert!(scope.refuse("Edit", &read("src/a.rs"), &d.0).is_some());
        assert_eq!(scope.refuse("Edit", &read("src/b.rs"), &d.0), None);
        assert_eq!(scope.refused().len(), 2);
        assert_eq!(scope.refused()[0]["path"], "other/secret.txt");
    }

    #[test]
    fn a_folder_covers_what_is_inside_it_and_new_files() {
        let d = Dir::new("folder");
        let scope = Scope::new(&d.0, &[], &s(&["src"])).unwrap();
        assert_eq!(scope.refuse("Write", &read("src/new.rs"), &d.0), None);
        assert_eq!(scope.refuse("Write", &read("src/deep/new.rs"), &d.0), None);
        assert!(scope.has_folder());
    }

    #[test]
    fn dot_dot_and_absolute_paths_are_judged_where_they_lead() {
        let d = Dir::new("dots");
        let scope = Scope::new(&d.0, &[], &s(&["src"])).unwrap();
        assert!(
            scope
                .refuse("Read", &read("src/../other/secret.txt"), &d.0)
                .is_some()
        );
        let abs = d.0.join("other/secret.txt").display().to_string();
        assert!(scope.refuse("Read", &read(&abs), &d.0).is_some());
        // A `..` in a part that does not exist yet cannot be judged.
        assert!(
            scope
                .refuse("Write", &read("src/nope/../../other/x"), &d.0)
                .is_some()
        );
    }

    #[test]
    fn a_sibling_with_a_longer_name_is_not_inside() {
        let d = Dir::new("sibling");
        std::fs::create_dir_all(d.0.join("src2")).unwrap();
        let scope = Scope::new(&d.0, &[], &s(&["src"])).unwrap();
        assert!(scope.refuse("Write", &read("src2/x.rs"), &d.0).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_scope_is_refused() {
        let d = Dir::new("symlink");
        std::os::unix::fs::symlink(d.0.join("other"), d.0.join("src/link")).unwrap();
        let scope = Scope::new(&d.0, &[], &s(&["src"])).unwrap();
        assert!(
            scope
                .refuse("Read", &read("src/link/secret.txt"), &d.0)
                .is_some()
        );
        assert!(
            scope
                .refuse("Write", &read("src/link/new.txt"), &d.0)
                .is_some()
        );
        assert!(
            scope
                .refuse("Grep", &json!({"pattern": "s", "path": "src/link"}), &d.0)
                .is_some()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_file_is_not_written() {
        let d = Dir::new("hardlink");
        std::fs::hard_link(d.0.join("other/secret.txt"), d.0.join("src/linked.txt")).unwrap();
        let scope = Scope::new(&d.0, &[], &s(&["src"])).unwrap();
        assert!(
            scope
                .refuse("Edit", &read("src/linked.txt"), &d.0)
                .is_some()
        );
        assert_eq!(scope.refuse("Read", &read("src/linked.txt"), &d.0), None);
    }

    #[test]
    fn search_stays_inside() {
        let d = Dir::new("search");
        let scope = Scope::new(&d.0, &s(&["src"]), &[]).unwrap();
        let grep = |p: Option<&str>| {
            let mut v = json!({"pattern": "x"});
            if let Some(p) = p {
                v["path"] = json!(p);
            }
            scope.refuse("Grep", &v, &d.0)
        };
        assert_eq!(grep(Some("src")), None);
        assert!(grep(None).is_some(), "the working directory is outside");
        assert!(grep(Some("other")).is_some());
        assert!(
            scope
                .refuse("Glob", &json!({"pattern": "*"}), &d.0)
                .is_some()
        );
    }

    #[test]
    fn other_tools_are_not_judged() {
        let d = Dir::new("other-tools");
        let scope = Scope::new(&d.0, &[], &[]).unwrap();
        assert_eq!(scope.refuse("TodoWrite", &json!({}), &d.0), None);
    }

    #[test]
    fn sections_note_reads_past_them() {
        let d = Dir::new("sections");
        let scope = Scope::new(&d.0, &s(&["src/a.rs:2-4"]), &[]).unwrap();
        assert_eq!(scope.sections().len(), 1);
        let r = |o: u64, l: Option<u64>| {
            let mut v = json!({"file_path": "src/a.rs", "offset": o});
            if let Some(l) = l {
                v["limit"] = json!(l);
            }
            assert_eq!(scope.refuse("Read", &v, &d.0), None);
        };
        r(2, Some(3));
        assert!(scope.outside_sections().is_empty());
        r(1, Some(2));
        r(2, None);
        assert_eq!(scope.outside_sections().len(), 2);
    }

    #[test]
    fn bad_arguments_say_why() {
        let d = Dir::new("bad");
        for (reads, want) in [
            (s(&["missing.rs"]), "--read missing.rs"),
            (s(&["src:1-2"]), "a line range needs a file"),
            (s(&["src/a.rs:0-2"]), "lines count from 1"),
            (s(&["src/a.rs:5-2"]), "lines count from 1"),
        ] {
            let e = Scope::new(&d.0, &reads, &[]).unwrap_err();
            assert!(e.contains(want), "{reads:?}: {e}");
        }
    }
}

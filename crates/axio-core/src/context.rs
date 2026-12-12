use crate::message::Block;
#[cfg(test)]
use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::{Path, PathBuf};

/// axio's role, which `--system-prompt` replaces.
const ROLE: &str = "You are a coding agent running in axio, a minimal harness. You help the user by reading files, running commands, editing code and writing new files.

Tools:
- Read: read a file
- Bash: run a shell command (use it for ls, rg, find, git, builds and tests)
- Edit: replace exact text in a file
- Write: create or overwrite a file

Read a file before you edit it. Prefer Edit over Write for changes to existing files. Do not re-read a file after a successful edit. Prefer rg for searching. Only say something is done, fixed or tested when tool output shows it. Keep answers short, and show file paths when you mention files.";

/// How AGENTS.md files apply, kept whatever replaces [`ROLE`].
const RULES: &str = "Project instructions: AGENTS.md (or CLAUDE.md) files apply to the directory tree that contains them. The ones from the filesystem root down to the working directory are included below. When you work in another directory, check for AGENTS.md files there. Deeper files win over shallower ones, and the user's direct instructions win over all of them.";

/// The media type of an image file axio can attach, by its extension.
pub fn image_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// An image file as a block for the model, and its size in KB.
pub fn image_block(path: &Path) -> Result<(Block, usize), String> {
    image_block_polled(path, &mut || false)
}

pub(crate) fn image_block_polled(
    path: &Path,
    stop: &mut dyn FnMut() -> bool,
) -> Result<(Block, usize), String> {
    // Base64 grows a file by a third, and the API takes images up to 5 MB.
    const MAX_IMAGE_BYTES: usize = 3_750_000;
    let media_type = image_type(path).ok_or("not a PNG, JPEG, GIF or WebP image")?;
    let mut file = crate::path::open_regular(path)?.take((MAX_IMAGE_BYTES + 1) as u64);
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        if stop() {
            return Err(crate::tool_types::STOPPED.into());
        }
        let count = file.read(&mut chunk).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("the image is too large to show (up to 3.7 MB)".into());
    }
    let kb = bytes.len().div_ceil(1024);
    let data = crate::crypto::base64(&bytes);
    Ok((
        Block::Image {
            media_type: media_type.into(),
            data,
        },
        kb,
    ))
}

/// Words split on whitespace, where a backslash keeps the next character
/// (as terminals escape spaces in dropped file paths).
/// `path` as an `@` mention: spaces escaped with a backslash, or on Windows,
/// where the backslash separates folders, the path in double quotes.
pub fn mention(path: &str) -> String {
    if cfg!(windows) {
        if path.contains(char::is_whitespace) {
            format!("@\"{path}\"")
        } else {
            format!("@{path}")
        }
    } else {
        format!("@{}", path.replace(' ', "\\ "))
    }
}

fn words(text: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = text.chars();
    // Inside `@"..."`, a mention quoted because its path has spaces.
    let mut quoted = false;
    while let Some(c) = chars.next() {
        let word = out.last_mut().expect("never empty");
        match c {
            '"' if word == "@" && !quoted => quoted = true,
            '"' if quoted => quoted = false,
            '\\' if !cfg!(windows) && !quoted => word.extend(chars.next()),
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    out.push(String::new());
                }
            }
            c => word.push(c),
        }
    }
    out.retain(|w| !w.is_empty());
    out
}

/// Files, images and directories the prompt names as `@path`, as blocks
/// for the model, each with a short note for the user.
pub fn mentions(prompt: &str, cwd: &Path) -> Vec<(Block, String)> {
    const MAX_BYTES: u64 = 256 * 1024;
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for word in words(prompt) {
        let Some(name) = word.strip_prefix('@') else {
            continue;
        };
        let name = name.trim_end_matches([',', '.', ';', ':', '!', '?', ')', ']', '"', '\'']);
        if name.is_empty() || seen.iter().any(|s| s == name) {
            continue;
        }
        seen.push(name.to_string());
        let path = crate::path::resolve(cwd, name);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        // Devices and pipes report no size and may never end.
        if !meta.is_dir() && !meta.is_file() {
            continue;
        }
        let text = |t: String| Block::Text { text: t };
        if meta.is_dir() {
            let mut entries: Vec<String> = std::fs::read_dir(&path)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| {
                    let slash = if e.path().is_dir() { "/" } else { "" };
                    format!("{}{slash}", e.file_name().to_string_lossy())
                })
                .collect();
            entries.sort();
            let n = entries.len();
            entries.truncate(200);
            out.push((
                text(format!(
                    "<directory path=\"{name}\">\n{}\n</directory>",
                    entries.join("\n")
                )),
                format!("attached {name}/ · {n} entries"),
            ));
        } else if image_type(&path).is_some() {
            match image_block(&path) {
                Ok((block, kb)) => out.push((block, format!("attached {name} · image, {kb} KB"))),
                Err(e) => out.push((text(format!("[{name}: {e}]")), format!("{name}: {e}"))),
            }
        } else if meta.len() > MAX_BYTES {
            out.push((
                text(format!(
                    "[{name} is {} KB, too large to attach; read the parts you need]",
                    meta.len() / 1024
                )),
                format!("{name} is too large to attach; the model was told to read it"),
            ));
        } else if let Ok(body) = std::fs::read_to_string(&path) {
            let lines = body.lines().count();
            let s = if lines == 1 { "" } else { "s" };
            out.push((
                text(format!("<file path=\"{name}\">\n{body}\n</file>")),
                format!("attached {name} · {lines} line{s}"),
            ));
        }
    }
    out
}

/// The directory holding axio's settings, sessions and global AGENTS.md.
///
/// `AXIO_HOME`, when set, is that directory. Unset, it is `<home>/.axio/agent`
/// (`HOME`, or `USERPROFILE` on Windows).
pub fn home() -> PathBuf {
    agent_dir(
        std::env::var_os("AXIO_HOME").as_deref(),
        user_home().as_deref(),
    )
}

pub(crate) fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// `override_dir` is `AXIO_HOME`. Unset, the directory is `<user_home>/.axio/agent`.
pub fn agent_dir(override_dir: Option<&std::ffi::OsStr>, user_home: Option<&Path>) -> PathBuf {
    if let Some(dir) = override_dir {
        return PathBuf::from(dir);
    }
    user_home
        .unwrap_or(Path::new("."))
        .join(".axio")
        .join("agent")
}

/// Folders that hold axio itself, so they never mark a project: the parent of
/// the agent directory, and `<user home>/.axio`.
pub fn config_dirs(agent: &Path, user_home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = agent.parent() {
        dirs.push(parent.to_path_buf());
    }
    if let Some(user) = user_home {
        dirs.push(user.join(".axio"));
    }
    dirs
}

/// [`config_dirs`] for the process's environment.
pub fn own_dirs() -> Vec<PathBuf> {
    config_dirs(&home(), user_home().as_deref())
}

/// Global AGENTS.md first, then each directory from the filesystem root down
/// to `cwd`. CLAUDE.md is read where a directory has no AGENTS.md.
pub fn files(cwd: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let global = home().join("AGENTS.md");
    if let Ok(text) = std::fs::read_to_string(&global) {
        found.push((global, text));
    }
    let mut dirs: Vec<&Path> = cwd.ancestors().collect();
    dirs.reverse();
    for dir in dirs {
        for name in ["AGENTS.md", "CLAUDE.md"] {
            let path = dir.join(name);
            if let Ok(text) = std::fs::read_to_string(&path) {
                found.push((path, text));
                break;
            }
        }
    }
    found
}

const SUB_AGENT: &str = "You are a sub-agent in axio, a minimal coding agent harness. Another agent gave you the task in the first message. You cannot ask it questions, so make reasonable choices and say what you assumed. Use only the tools you have. Only say something is done, fixed or tested when tool output shows it. Your final reply is all the other agent receives: answer the task completely and concisely, and name files by their paths.";

/// The main agent's system prompt. `base` replaces axio's role and `append`
/// follows the rules for AGENTS.md files; the rules, skills, project
/// instructions and place always stay.
pub fn system_prompt(
    cwd: &Path,
    skills: Option<&str>,
    base: Option<&str>,
    append: Option<&str>,
) -> String {
    let mut prompt = base.map_or(ROLE, str::trim).to_string();
    prompt.push_str("\n\n");
    prompt.push_str(RULES);
    if let Some(append) = append {
        prompt.push_str("\n\n");
        prompt.push_str(append.trim());
    }
    if let Some(skills) = skills {
        prompt.push_str("\n\n");
        prompt.push_str(skills);
    }
    prompt.push_str(&project_instructions(cwd));
    prompt.push_str(&place(cwd));
    prompt
}
/// A `--system-prompt` value or its setting: the text, or the file `@path`
/// names, relative to `cwd`.
pub fn prompt_text(value: &str, cwd: &Path) -> Result<String, String> {
    let Some(name) = value.strip_prefix('@') else {
        return Ok(value.to_string());
    };
    let path = crate::path::resolve(cwd, name);
    std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
pub(crate) fn note_git_spawn() {
    GIT_SPAWNS.with(|n| n.set(n.get() + 1));
}

#[cfg(test)]
pub(crate) fn take_status_command() -> Option<std::process::Command> {
    STATUS_COMMAND.with(|slot| slot.borrow_mut().take())
}

#[cfg(test)]
thread_local! {
    static GIT_SPAWNS: Cell<u32> = const { Cell::new(0) };
    static STATUS_COMMAND: RefCell<Option<std::process::Command>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn reset_git_spawns() {
    GIT_SPAWNS.with(|n| n.set(0));
}

#[cfg(test)]
pub(crate) fn git_spawns() -> u32 {
    GIT_SPAWNS.with(|n| n.get())
}

#[cfg(test)]
fn clear_status_command() {
    STATUS_COMMAND.with(|slot| slot.borrow_mut().take());
}

/// `/init`: asks the model to write or improve the project's AGENTS.md.
pub fn init_prompt(root: &Path, extra: &str) -> String {
    let mut p = format!(
        "Study this project and write an AGENTS.md at {} for coding agents who will work in it later. Include the exact commands to build, test, lint and run it, checked against the repository (package files, scripts, CI configuration); how the code is laid out; conventions and constraints that are not obvious from reading the code; and what commonly goes wrong. Keep it short and specific to this project: no generic advice and nothing a reader gets from the file tree. If an AGENTS.md or CLAUDE.md already exists, improve it rather than starting over, and keep what is still true. Fold in rules from .cursor/rules, .cursorrules or .github/copilot-instructions.md where they apply.",
        root.join("AGENTS.md").display()
    );
    if !extra.is_empty() {
        p.push_str(&format!("\n\nAlso: {extra}"));
    }
    p
}

/// One part of the context window, for `/context` and ACP clients.
pub struct Part {
    pub label: String,
    pub tokens: u64,
}

/// What fills the context window, part by part, for `/context` and ACP
/// clients. Sizes are estimates at four characters a token, like
/// compaction's. MCP servers' instructions arrive with their first loaded
/// tool, so they count under Messages.
pub fn context_parts(
    agent: &crate::agent::Agent,
    library: &crate::skills::Library,
    cwd: &Path,
) -> Vec<Part> {
    let tokens = |chars: usize| (chars / 4) as u64;
    let project: usize = files(cwd)
        .iter()
        .map(|(p, t)| t.len() + p.display().to_string().len() + 50)
        .sum();
    let skills = library.prompt_section().map_or(0, |s| s.len());
    let held = agent.held_list_size();
    let base = agent.system.len().saturating_sub(project + skills + held);
    let mut builtin = 0;
    let mut agent_tool = 0;
    let mut servers: Vec<(String, usize)> = Vec::new();
    for t in agent.tool_specs() {
        let size = t.name.len() + t.description.len() + t.schema.to_string().len();
        if t.name == "Agent" {
            agent_tool += size;
        } else if let Some(rest) = t.name.strip_prefix("mcp__") {
            let server = rest.split("__").next().unwrap_or(rest).to_string();
            match servers.iter_mut().find(|(s, _)| *s == server) {
                Some((_, n)) => *n += size,
                None => servers.push((server, size)),
            }
        } else {
            builtin += size;
        }
    }
    let part = |label: &str, tokens: u64| Part {
        label: label.into(),
        tokens,
    };
    let mut parts = vec![
        part("System prompt", tokens(base)),
        part("AGENTS.md", tokens(project)),
        part("Skills list", tokens(skills)),
        part("MCP tool list", tokens(held)),
        part("Built-in tools", tokens(builtin)),
        part("Agent tool", tokens(agent_tool)),
    ];
    for (server, size) in servers {
        parts.push(part(&format!("MCP: {server}"), tokens(size)));
    }
    parts.push(part(
        "Messages",
        crate::compact::estimate_tokens(&agent.messages),
    ));
    parts.retain(|p| p.tokens > 0);
    parts
}

const WORKER: &str = "You are a worker in axio. You have one task, in the first message, and no one to ask: make reasonable choices and say what you assumed. Use only the tools you have and the files the task names. Only say something is done when tool output shows it. Your final reply is all that is returned: say what you changed, by path, and anything you could not do.";

/// `axio work`'s system prompt: the worker's role, the project's
/// instructions only when `rules` is set, and where it works.
pub fn worker_prompt(cwd: &Path, rules: bool) -> String {
    let mut prompt = WORKER.to_string();
    if rules {
        prompt.push_str(&project_instructions(cwd));
    }
    prompt.push_str(&place(cwd));
    prompt
}

/// A sub-agent's system prompt: its role, the project's instructions when
/// `rules` is set, and where it works.
pub fn sub_agent_prompt(cwd: &Path, instructions: &str, rules: bool) -> String {
    let mut prompt = SUB_AGENT.to_string();
    if !instructions.trim().is_empty() {
        prompt.push_str("\n\n");
        prompt.push_str(instructions.trim());
    }
    if rules {
        prompt.push_str(&project_instructions(cwd));
    }
    prompt.push_str(&place(cwd));
    prompt
}

fn project_instructions(cwd: &Path) -> String {
    let found = files(cwd);
    if found.is_empty() {
        return "\n\nNo AGENTS.md or CLAUDE.md applies to the working directory.".into();
    }
    found
        .into_iter()
        .map(|(path, text)| {
            format!(
                "\n\n<project-instructions path=\"{}\">\n{}\n</project-instructions>",
                path.display(),
                text.trim()
            )
        })
        .collect()
}

fn place(cwd: &Path) -> String {
    format!(
        "\n\nDate: {}\nWorking directory: {}",
        today(),
        cwd.display()
    )
}

fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `t` as UTC ISO 8601, to the second.
pub fn iso_time(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let s = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// Howard Hinnant's days-to-civil conversion, to avoid a date dependency.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_with_spaces_round_trip() {
        let path = if cfg!(windows) {
            r"C:\My Files\shot 1.png"
        } else {
            "/My Files/shot 1.png"
        };
        let text = format!("look at {} please", mention(path));
        assert_eq!(words(&text), ["look", "at", &format!("@{path}"), "please"]);
        assert_eq!(
            words(r#"say "hi there" to @a.txt"#),
            ["say", "\"hi", "there\"", "to", "@a.txt"],
            "ordinary quotes do not group words"
        );
    }

    #[test]
    fn mentions_attach_files_and_directories() {
        let dir = std::env::temp_dir().join(format!("axio-mentions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn a() {}\n").unwrap();
        let text = |b: &Block| match b {
            Block::Text { text } => text.clone(),
            _ => String::new(),
        };
        let got = mentions(
            "look at @src/a.rs, then @src and @missing.rs or mail me@x.y",
            &dir,
        );
        assert_eq!(got.len(), 2);
        assert_eq!(
            text(&got[0].0),
            "<file path=\"src/a.rs\">\nfn a() {}\n\n</file>"
        );
        assert_eq!(got[0].1, "attached src/a.rs · 1 line");
        assert_eq!(
            text(&got[1].0),
            "<directory path=\"src\">\na.rs\n</directory>"
        );
        assert_eq!(
            mentions("@src/a.rs @src/a.rs", &dir).len(),
            1,
            "each file once"
        );
        assert!(
            mentions("@/dev/null @/dev/zero", &dir).is_empty(),
            "devices are skipped"
        );
        std::fs::write(dir.join("Screen shot.PNG"), [0x89, b'P', b'N', b'G']).unwrap();
        let got = mentions(&format!("see {}", mention("Screen shot.PNG")), &dir);
        assert_eq!(
            got[0].0,
            Block::Image {
                media_type: "image/png".into(),
                data: "iVBORw==".into()
            }
        );
        assert_eq!(got[0].1, "attached Screen shot.PNG · image, 1 KB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The prompt for a folder holding an AGENTS.md, and where in the
    /// default prompt the rules for AGENTS.md files and the project's own
    /// instructions start.
    fn prompts(name: &str) -> (PathBuf, String, usize, usize) {
        let dir = std::env::temp_dir().join(format!("axio-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "Indent with tabs.").unwrap();
        let default = system_prompt(&dir, None, None, None);
        let rules = default.find("Project instructions: AGENTS.md").unwrap();
        let project = default.find("\n\n<project-instructions").unwrap();
        (dir, default, rules, project)
    }

    #[test]
    fn a_replaced_prompt_keeps_the_agents_md_rules_and_the_place() {
        let (dir, default, rules, _) = prompts("replace");
        assert!(default.starts_with("You are a coding agent running in axio"));
        let replaced = system_prompt(&dir, None, Some("You review code."), None);
        assert_eq!(
            replaced,
            format!("You review code.\n\n{}", &default[rules..]),
            "only the role changes"
        );
        assert!(replaced.contains("Deeper files win over shallower ones"));
        assert!(replaced.contains("Indent with tabs."));
        assert!(replaced.contains("\nDate: "));
        assert!(replaced.contains(&format!("Working directory: {}", dir.display())));
        let skills = system_prompt(&dir, Some("Skills: none"), Some("You review code."), None);
        assert!(skills.contains("over all of them.\n\nSkills: none\n\n<project-instructions"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_appended_prompt_follows_the_agents_md_rules() {
        let (dir, default, rules, project) = prompts("append");
        let appended = system_prompt(&dir, None, None, Some("Answer in French."));
        assert_eq!(
            appended,
            format!(
                "{}\n\nAnswer in French.{}",
                &default[..project],
                &default[project..]
            )
        );
        let both = system_prompt(&dir, None, Some("You review code."), Some("Be brief."));
        assert_eq!(
            both,
            format!(
                "You review code.\n\n{}\n\nBe brief.{}",
                &default[rules..project],
                &default[project..]
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_text_reads_an_at_file() {
        let dir = std::env::temp_dir().join(format!("axio-prompt-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("role.md"), "You review code.\n").unwrap();
        assert_eq!(prompt_text("@role.md", &dir).unwrap(), "You review code.\n");
        assert_eq!(prompt_text("plain words", &dir).unwrap(), "plain words");
        let missing = prompt_text("@gone.md", &dir).unwrap_err();
        assert!(missing.contains("gone.md"), "{missing}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn converts_days_to_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_768), (2026, 11, 11));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn axio_home_replaces_the_agent_directory_and_unset_keeps_it() {
        let user = Path::new("/Users/ada");
        assert_eq!(
            agent_dir(None, Some(user)),
            user.join(".axio").join("agent"),
            "unset AXIO_HOME is today's ~/.axio/agent"
        );
        assert_eq!(
            agent_dir(Some(std::ffi::OsStr::new("/cache/home")), Some(user)),
            PathBuf::from("/cache/home")
        );
        let agent = agent_dir(None, Some(user));
        assert_eq!(
            config_dirs(&agent, Some(user)),
            [user.join(".axio"), user.join(".axio")]
        );
        let custom = agent_dir(Some(std::ffi::OsStr::new("/cache/home")), Some(user));
        assert_eq!(
            config_dirs(&custom, Some(user)),
            [PathBuf::from("/cache"), user.join(".axio")]
        );
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Four commits, packed, with one modified file and one untracked file.
    fn sample_repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "axio-gitctx-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-b", "main"]);
        git(&dir, &["config", "user.email", "t@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        git(&dir, &["config", "commit.gpgsign", "false"]);
        for subject in ["alpha", &"L".repeat(400), "gamma", "delta"] {
            std::fs::write(dir.join("f.txt"), subject).unwrap();
            git(&dir, &["add", "f.txt"]);
            git(&dir, &["commit", "-m", subject]);
        }
        git(&dir, &["pack-refs", "--all"]);
        git(&dir, &["gc", "--quiet"]);
        std::fs::write(dir.join("f.txt"), "changed\n").unwrap();
        std::fs::write(dir.join("u.txt"), "new\n").unwrap();
        dir
    }

    fn after_place(prompt: &str, cwd: &Path) -> String {
        let place = place(cwd);
        let at = prompt.rfind(&place).expect("place");
        prompt[at + place.len()..].to_string()
    }

    fn prompt_without_git(cwd: &Path, skills: Option<&str>) -> String {
        let mut want = format!("{ROLE}\n\n{RULES}");
        if let Some(skills) = skills {
            want.push_str("\n\n");
            want.push_str(skills);
        }
        want.push_str(&project_instructions(cwd));
        want.push_str(&place(cwd));
        want
    }

    fn prompt_with_git(cwd: &Path, trusted: bool) -> String {
        let mut prompt = system_prompt(cwd, None, None, None);
        prompt.push_str(&crate::git::summary(cwd, trusted).unwrap());
        prompt
    }

    #[test]
    fn git_context_lists_branch_commits_and_dirty_files() {
        let dir = sample_repo("on");
        reset_git_spawns();
        clear_status_command();
        let prompt = prompt_with_git(&dir, true);
        let rest = after_place(&prompt, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            rest.starts_with("\n\nGit: main, dirty, 1 modified, 1 untracked\ndelta\ngamma\n"),
            "{rest:?}"
        );
        assert!(rest.len() <= 300, "{}", rest.len());
        assert!(!rest.contains("alpha"), "{rest:?}");
        assert!(rest.contains(&"L".repeat(20)), "{rest:?}");
        assert!(!rest.contains(&"L".repeat(400)), "{rest:?}");
        assert_eq!(git_spawns(), 2, "one status and one log");
    }

    #[test]
    fn git_context_off_matches_the_prompt_without_it() {
        let dir = sample_repo("off");
        let got = system_prompt(&dir, None, None, None);
        let with_skills = system_prompt(&dir, Some("Skills: ship"), None, None);
        let rest = after_place(&got, &dir);
        let want = prompt_without_git(&dir, None);
        let want_skills = prompt_without_git(&dir, Some("Skills: ship"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, want);
        assert_eq!(with_skills, want_skills);
        assert_eq!(rest, "");
    }

    #[test]
    fn untrusted_project_spawns_no_git() {
        let dir = sample_repo("untrusted");
        reset_git_spawns();
        clear_status_command();
        let prompt = prompt_with_git(&dir, false);
        let rest = after_place(&prompt, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            rest.starts_with("\n\nGit: main\ndelta\ngamma\n"),
            "{rest:?}"
        );
        assert!(
            !rest.contains("dirty") && !rest.contains("clean"),
            "{rest:?}"
        );
        assert_eq!(git_spawns(), 0);
    }

    #[test]
    fn a_branch_name_with_an_escape_is_cleaned() {
        let dir = sample_repo("escape");
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\u{1b}[31mred\n").unwrap();
        reset_git_spawns();
        let prompt = prompt_with_git(&dir, false);
        let rest = after_place(&prompt, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(rest.starts_with("\n\nGit: mainred"), "{rest:?}");
        assert!(!rest.contains('\u{1b}'), "{rest:?}");
    }

    #[test]
    fn a_worktree_gitdir_file_is_followed() {
        let repo = sample_repo("worktree");
        git(&repo, &["checkout", "-b", "feature"]);
        let root = repo.parent().unwrap();
        let linked = root.join(format!(
            "axio-gitctx-linked-{}",
            repo.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&linked);
        let gitdir = repo.join(".git/worktrees/linked");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(gitdir.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        std::fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        let gitdir_file = linked.join(".git");
        // Relative to the worktree, as git writes it.
        let rel = pathdiff(&gitdir, &linked);
        std::fs::write(&gitdir_file, format!("gitdir: {}\n", rel.display())).unwrap();
        let prompt = prompt_with_git(&linked, false);
        let rest = after_place(&prompt, &linked);
        let sha = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap();
        let sha = String::from_utf8(sha.stdout).unwrap();
        let sha = sha.trim();
        std::fs::write(gitdir.join("HEAD"), format!("{sha}\n")).unwrap();
        let detached = prompt_with_git(&linked, false);
        let detached = after_place(&detached, &linked);
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&linked);
        assert!(rest.starts_with("\n\nGit: feature\n"), "{rest:?}");
        assert!(rest.contains("delta"), "{rest:?}");
        assert!(
            detached.starts_with(&format!("\n\nGit: {}\n", &sha[..7])),
            "{detached:?}"
        );
        assert!(!detached.contains(sha), "{detached:?}");
        assert!(detached.contains("delta"), "{detached:?}");
    }

    #[test]
    fn git_status_timeout_leaves_dirty_state_out() {
        let dir = sample_repo("timeout");
        reset_git_spawns();
        clear_status_command();
        let cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "8", "127.0.0.1"]);
            c
        } else {
            let mut c = std::process::Command::new("sleep");
            c.arg("5");
            c
        };
        STATUS_COMMAND.with(|slot| *slot.borrow_mut() = Some(cmd));
        let started = std::time::Instant::now();
        let prompt = prompt_with_git(&dir, true);
        let elapsed = started.elapsed();
        clear_status_command();
        let rest = after_place(&prompt, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            rest.starts_with("\n\nGit: main\ndelta\ngamma\n"),
            "{rest:?}"
        );
        assert!(
            !rest.contains("dirty") && !rest.contains("clean"),
            "{rest:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "status waited {elapsed:?}"
        );
        assert_eq!(git_spawns(), 2);
    }

    /// `target` relative to `from`.
    fn pathdiff(target: &Path, from: &Path) -> PathBuf {
        let target: Vec<_> = target.components().collect();
        let from: Vec<_> = from.components().collect();
        let mut i = 0;
        while i < target.len() && i < from.len() && target[i] == from[i] {
            i += 1;
        }
        let mut out = PathBuf::new();
        for _ in i..from.len() {
            out.push("..");
        }
        for c in &target[i..] {
            out.push(c);
        }
        out
    }
}

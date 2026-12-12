//! `axio work`: the minimal worker. One task, run in this process over the
//! sub-agent machinery (`child`), with a short worker prompt, only the tools
//! named, and no AGENTS.md, skills, plugins, hooks, MCP servers or session
//! file unless asked. It ends with one result.

use crate::child::{Sees, Spec};
use crate::front_end::{Event, FrontEnd};
use crate::message::Message;
use crate::provider::{Model, Usage};
use crate::scope::Scope;
use crate::text::turn::Op;
use crate::tool_types::ToolSpec;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

pub const USAGE: &str = "Usage: axio work [options] <task>

Runs one task with the smallest axio that can finish it: a short worker
prompt, only the tools named, and no AGENTS.md, skills, plugins, hooks, MCP
servers or session file unless asked.

Options:
  -m, --model <provider/model|cheap>  the model; cheap is the provider's small one
  --effort <level>                    reasoning effort
  --read <path[:A-B]>                 let the tools read only these (repeatable);
                                      A-B puts those lines in the brief
  --write <path>                      let the tools write only these (repeatable)
  --tools <A,B,...>                   tools to offer (default Read,Edit,Write,Grep,Glob;
                                      with --write, Read,Edit,Write; with only
                                      --read, Read; Grep and Glob when a folder
                                      is in scope)
  --max-turns <n>                     stop after n model replies (default 10)
  --rules                             include the project's AGENTS.md
  --session                           keep a session file
  --json                              print the result as one JSON object

With --read or --write, only Read, Write, Edit, Grep and Glob can be
offered: a command could reach past the scope.

Exit status: 0 done, 1 error, 3 stopped at --max-turns, 4 refused before
starting.";

pub const DEFAULT_TOOLS: [&str; 5] = ["Read", "Edit", "Write", "Grep", "Glob"];
pub const MAX_TURNS: usize = 10;
/// The tools a scope can confine.
pub const SCOPED_TOOLS: [&str; 5] = ["Read", "Write", "Edit", "Grep", "Glob"];

#[derive(Debug, Default, PartialEq)]
pub struct Options {
    pub task: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The tools named with `--tools`; `None` for the defaults.
    pub tools: Option<Vec<String>>,
    pub read: Vec<String>,
    pub write: Vec<String>,
    pub max_turns: usize,
    pub rules: bool,
    pub session: bool,
    pub json: bool,
}

/// Reads `axio work`'s arguments. Words that are not options make the task;
/// after `--`, every word does.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        max_turns: MAX_TURNS,
        ..Options::default()
    };
    let mut task: Vec<&str> = Vec::new();
    let mut words_only = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = args.get(i + 1).cloned();
        let value = || next.clone().ok_or_else(|| format!("{a} needs a value"));
        if words_only {
            task.push(a);
            i += 1;
            continue;
        }
        match a {
            "--" => words_only = true,
            "-m" | "--model" => {
                o.model = Some(value()?);
                i += 1;
            }
            "--effort" => {
                o.effort = Some(value()?);
                i += 1;
            }
            "--tools" => {
                o.tools = Some(
                    value()?
                        .split(',')
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(String::from)
                        .collect(),
                );
                i += 1;
            }
            "--read" => {
                o.read.push(value()?);
                i += 1;
            }
            "--write" => {
                o.write.push(value()?);
                i += 1;
            }
            "--max-turns" => {
                o.max_turns = value()?
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| "--max-turns needs a number above 0".to_string())?;
                i += 1;
            }
            "--rules" => o.rules = true,
            "--session" => o.session = true,
            "--json" => o.json = true,
            f if f.starts_with('-') && f.len() > 1 => {
                return Err(format!("unknown option {f} (see axio work --help)"));
            }
            word => task.push(word),
        }
        i += 1;
    }
    o.task = task.join(" ");
    if o.task.trim().is_empty() {
        return Err("axio work needs a task (see axio work --help)".into());
    }
    if o.tools.as_ref().is_some_and(Vec::is_empty) {
        return Err("--tools needs at least one tool".into());
    }
    Ok(o)
}

/// The model `--model` names, the configured one, or the default; `cheap`
/// is the small model of that one's provider, as a role's `fast` is.
pub fn model(asked: Option<&str>, settings: &crate::settings::Settings) -> String {
    let configured = settings
        .model
        .clone()
        .unwrap_or_else(|| crate::provider::DEFAULT_MODEL.to_string());
    match asked {
        Some("cheap") => crate::roles::fast_model(&settings.subagents, &Model::parse(&configured)),
        Some(m) => m.to_string(),
        None => configured,
    }
}

/// The tools to offer: those named, or the defaults for this scope.
pub fn tools(o: &Options, scope: Option<&Scope>) -> Vec<String> {
    if let Some(named) = &o.tools {
        return named.clone();
    }
    let Some(scope) = scope else {
        return DEFAULT_TOOLS.iter().map(|t| t.to_string()).collect();
    };
    let mut tools = vec!["Read"];
    if !o.write.is_empty() {
        tools.extend(["Edit", "Write"]);
    }
    if scope.has_folder() {
        tools.extend(["Grep", "Glob"]);
    }
    tools.into_iter().map(String::from).collect()
}

/// Shorter descriptions for the file tools, without the per-property
/// ones: the worker pays for every byte of them on every turn.
const SLIM: [(&str, &str); 5] = [
    (
        "Read",
        "Read a file; offset (1-based) and limit page through it.",
    ),
    ("Write", "Write a file, replacing it."),
    (
        "Edit",
        "Replace old_string (must match once, or set replace_all) with new_string.",
    ),
    ("Grep", "Search files with a regex (ripgrep)."),
    ("Glob", "Find files by glob, newest first."),
];

fn slim(tool: &mut ToolSpec) {
    let Some((_, short)) = SLIM.iter().find(|(n, _)| *n == tool.name) else {
        return;
    };
    tool.description = short.to_string();
    if let Some(props) = tool.schema["properties"].as_object_mut() {
        for p in props.values_mut() {
            if let Some(p) = p.as_object_mut() {
                p.remove("description");
            }
        }
    }
}

/// The task as the worker sees it: the task, then the scope and the lines
/// `--read path:A-B` put in it.
fn brief(o: &Options, scope: Option<&Scope>) -> String {
    let Some(scope) = scope else {
        return o.task.clone();
    };
    let mut b = format!("{}\n\n<scope>\n", o.task);
    if !o.read.is_empty() {
        b.push_str(&format!("Read: {}\n", o.read.join(", ")));
    }
    if !o.write.is_empty() {
        b.push_str(&format!("Read and write: {}\n", o.write.join(", ")));
    }
    b.push_str("Tools are refused anything else.\n</scope>");
    for s in scope.sections() {
        let text = std::fs::read(&s.real).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<&str> = text
            .lines()
            .skip(s.start - 1)
            .take(s.end - s.start + 1)
            .collect();
        let end = s.start + lines.len().saturating_sub(1);
        b.push_str(&format!(
            "\n<file path=\"{}\" lines=\"{}-{}\">\n{}\n</file>",
            s.given,
            s.start,
            end,
            lines.join("\n")
        ));
    }
    b
}

/// What the run changed, as a unified diff with three lines of context.
pub fn diff(changed: &[(PathBuf, Option<Vec<u8>>)], cwd: &Path) -> String {
    let mut out = String::new();
    for (path, before) in changed {
        let after = std::fs::read(path).ok();
        if *before == after {
            continue;
        }
        let shown = path.strip_prefix(cwd).unwrap_or(path).display().to_string();
        let shown = shown.replace('\\', "/");
        let text = |b: &Option<Vec<u8>>| {
            String::from_utf8_lossy(b.as_deref().unwrap_or_default()).into_owned()
        };
        let (a, b) = (text(before), text(&after));
        let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
        let from = if before.is_some() {
            format!("a/{shown}")
        } else {
            "/dev/null".into()
        };
        let to = if after.is_some() {
            format!("b/{shown}")
        } else {
            "/dev/null".into()
        };
        out.push_str(&format!("--- {from}\n+++ {to}\n"));
        out.push_str(&hunks(&a, &b));
    }
    out
}

fn hunks(a: &[&str], b: &[&str]) -> String {
    const CONTEXT: usize = 3;
    // Each op with the line numbers (0-based) it sits at in a and b.
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    for op in crate::text::turn::line_diff(a, b) {
        let next = match op {
            Op::Same(_) => (i + 1, j + 1),
            Op::Del(_) => (i + 1, j),
            Op::Add(_) => (i, j + 1),
        };
        ops.push((i, j, op));
        (i, j) = next;
    }
    let changes: Vec<usize> = (0..ops.len())
        .filter(|&k| !matches!(ops[k].2, Op::Same(_)))
        .collect();
    let mut out = String::new();
    let mut k = 0;
    while k < changes.len() {
        let start = changes[k].saturating_sub(CONTEXT);
        let mut last = changes[k];
        while k + 1 < changes.len() && changes[k + 1] <= last + 2 * CONTEXT + 1 {
            k += 1;
            last = changes[k];
        }
        let end = (last + CONTEXT + 1).min(ops.len());
        let span = &ops[start..end];
        let count = |del: bool| {
            span.iter()
                .filter(|o| match o.2 {
                    Op::Same(_) => true,
                    Op::Del(_) => del,
                    Op::Add(_) => !del,
                })
                .count()
        };
        let (na, nb) = (count(true), count(false));
        let at = |n: usize, line: usize| if n == 0 { line } else { line + 1 };
        out.push_str(&format!(
            "@@ -{},{na} +{},{nb} @@\n",
            at(na, span[0].0),
            at(nb, span[0].1)
        ));
        for (_, _, op) in span {
            match *op {
                Op::Same(n) => out.push_str(&format!(" {}\n", b[n])),
                Op::Del(n) => out.push_str(&format!("-{}\n", a[n])),
                Op::Add(n) => out.push_str(&format!("+{}\n", b[n])),
            }
        }
        k += 1;
    }
    out
}

/// Counts what the model replies cost.
#[derive(Default)]
struct Tally {
    usage: Usage,
}

impl FrontEnd for Tally {
    fn local_tool(&self, _: &str) -> bool {
        true
    }

    fn event(&mut self, event: Event<'_>) {
        if let Event::Usage(u) = event {
            self.usage.input += u.input;
            self.usage.output += u.output;
            self.usage.cache_read += u.cache_read;
            self.usage.cache_write += u.cache_write;
        }
    }
}

fn refused_before_start(e: String, tools: &[String], started: Instant) -> (Value, u8) {
    let report = json!({
        "answer": "", "stopped": "refused", "error": e, "turns": 0,
        "tools": tools, "seconds": started.elapsed().as_secs_f64(),
    });
    (report, 4)
}

/// Runs the task in `cwd` and returns the result and the exit status.
pub fn run(o: &Options, home: &Path, cwd: PathBuf) -> (Value, u8) {
    let started = Instant::now();
    let scope = if o.read.is_empty() && o.write.is_empty() {
        None
    } else {
        match Scope::new(&cwd, &o.read, &o.write) {
            Ok(s) => Some(Arc::new(s)),
            Err(e) => return refused_before_start(e, &[], started),
        }
    };
    let tools = tools(o, scope.as_deref());
    if scope.is_some()
        && let Some(t) = tools.iter().find(|t| !SCOPED_TOOLS.contains(&t.as_str()))
    {
        let e = format!(
            "{t} cannot be kept to --read and --write; with them, offer only {}",
            SCOPED_TOOLS.join(", ")
        );
        return refused_before_start(e, &tools, started);
    }
    let settings = crate::settings::Settings::load(home, None).unwrap_or_default();
    let chosen = model(o.model.as_deref(), &settings);
    // A worker never asks: one line naming what to run instead.
    if let Some(hint) = crate::first_run::hint(&Model::parse(&chosen).provider) {
        let report = json!({
            "answer": "", "stopped": "error", "error": hint, "turns": 0,
            "model": chosen, "tools": tools,
            "seconds": started.elapsed().as_secs_f64(),
        });
        return (report, 1);
    }
    let spec = Spec {
        task: o.task.clone(),
        tools,
        cwd: Some(cwd.clone()),
        model: Some(chosen),
        effort: o.effort.clone(),
        context: if o.rules { Sees::Rules } else { Sees::Brief },
        max_turns: Some(o.max_turns),
        no_session: !o.session,
        ..Spec::default()
    };
    let mut agent = match crate::child::agent(&spec, home, cwd.clone(), None) {
        Ok(a) => a,
        Err(e) => {
            let report = json!({
                "answer": "", "stopped": "error", "error": e, "turns": 0,
                "model": spec.model, "tools": spec.tools,
                "seconds": started.elapsed().as_secs_f64(),
            });
            return (report, 1);
        }
    };
    agent.system = crate::context::worker_prompt(&cwd, o.rules);
    agent.map_tools(slim);
    agent.scope = scope.clone();
    let mut tally = Tally::default();
    let before = agent.messages.len();
    let result = agent.prompt(&brief(o, scope.as_deref()), &mut tally);
    let turns = agent.messages[before..]
        .iter()
        .filter(|m| matches!(m, Message::Assistant { .. }))
        .count();
    let answer = agent
        .messages
        .last()
        .filter(|m| matches!(m, Message::Assistant { .. }))
        .map(|m| m.text())
        .unwrap_or_default();
    let (stopped, code) = match &result {
        Ok(()) => ("done", 0),
        Err(e) if e.starts_with("reached the turn limit") => ("max_turns", 3),
        Err(_) => ("error", 1),
    };
    let u = tally.usage;
    let spend = agent.spent();
    let mut report = json!({
        "answer": answer,
        "stopped": stopped,
        "turns": turns,
        "tokens": {"input": u.input, "output": u.output,
                   "cache_read": u.cache_read, "cache_write": u.cache_write},
        "cost_usd": spend.usd,
        "on_plan": spend.on_plan,
        "model": format!("{}/{}", agent.model.provider, agent.model.id),
        "tools": agent.tool_names(),
        "session": agent.session.as_ref().map(|s| s.path.display().to_string()),
        "seconds": started.elapsed().as_secs_f64(),
        "diff": diff(&agent.changed_files(), &cwd),
    });
    match &scope {
        Some(s) => {
            report["scope"] = json!({"read": o.read, "write": o.write});
            report["refused"] = json!(s.refused());
            report["read_outside_sections"] = json!(s.outside_sections());
        }
        None => report["scope"] = json!("tools-only"),
    }
    if let Err(e) = result {
        report["error"] = json!(e);
    }
    (report, code)
}

/// The result without `--json`: the answer, then one line on stderr.
pub fn summary(report: &Value) -> String {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let mut line = format!(
        "axio work: {} after {} turn(s) on {}, {} tokens in, {} out",
        report["stopped"].as_str().unwrap_or("error"),
        n(&report["turns"]),
        report["model"].as_str().unwrap_or("?"),
        n(&report["tokens"]["input"]),
        n(&report["tokens"]["output"]),
    );
    if let Some(e) = report["error"].as_str() {
        line.push_str(&format!(": {}", crate::text::clean(e)));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_task_is_every_word_that_is_not_an_option() {
        let o = parse(&args(&["--json", "fix", "the", "-m", "x/y", "parser"])).unwrap();
        assert_eq!(o.task, "fix the parser");
        assert_eq!(o.model.as_deref(), Some("x/y"));
        assert!(o.json);
        assert_eq!(o.tools, None);
        assert_eq!(tools(&o, None), DEFAULT_TOOLS);
        assert_eq!(o.max_turns, MAX_TURNS);
    }

    #[test]
    fn after_a_double_dash_options_are_words() {
        let o = parse(&args(&["--", "explain", "--json"])).unwrap();
        assert_eq!(o.task, "explain --json");
        assert!(!o.json);
    }

    #[test]
    fn tools_are_a_comma_list() {
        let o = parse(&args(&["--tools", "Read, Grep,", "t"])).unwrap();
        assert_eq!(o.tools.unwrap(), ["Read", "Grep"]);
    }

    #[test]
    fn bad_arguments_say_why() {
        for (a, want) in [
            (
                &["--tools", ",", "t"][..],
                "--tools needs at least one tool",
            ),
            (
                &["--max-turns", "0", "t"][..],
                "--max-turns needs a number above 0",
            ),
            (&["--max-turns"][..], "--max-turns needs a value"),
            (&["--frob", "t"][..], "unknown option --frob"),
            (&["--json"][..], "needs a task"),
        ] {
            let e = parse(&args(a)).unwrap_err();
            assert!(e.contains(want), "{a:?}: {e}");
        }
    }

    #[test]
    fn scope_arguments_repeat() {
        let o = parse(&args(&[
            "--read", "a.rs:1-9", "--read", "src", "--write", "b.rs", "t",
        ]))
        .unwrap();
        assert_eq!(o.read, ["a.rs:1-9", "src"]);
        assert_eq!(o.write, ["b.rs"]);
        assert_eq!(o.task, "t");
    }

    fn project(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("axio-work-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(p.join("src")).unwrap();
        std::fs::write(p.join("src/a.rs"), "1\n2\n3\n4\n5\n").unwrap();
        crate::sandbox::resolve(&p).unwrap()
    }

    #[test]
    fn default_tools_follow_the_scope() {
        let p = project("defaults");
        let with = |read: &[&str], write: &[&str]| {
            let o = Options {
                read: args(read),
                write: args(write),
                ..Options::default()
            };
            let scope = Scope::new(&p, &o.read, &o.write).unwrap();
            tools(&o, Some(&scope))
        };
        assert_eq!(with(&["src/a.rs"], &[]), ["Read"]);
        assert_eq!(with(&[], &["src/a.rs"]), ["Read", "Edit", "Write"]);
        assert_eq!(
            with(&["src"], &["src/a.rs"]),
            ["Read", "Edit", "Write", "Grep", "Glob"]
        );
        let named = Options {
            tools: Some(args(&["Read", "Bash"])),
            ..Options::default()
        };
        assert_eq!(tools(&named, None), ["Read", "Bash"]);
        let _ = std::fs::remove_dir_all(p);
    }

    #[test]
    fn the_brief_carries_the_scope_and_its_sections() {
        let p = project("brief");
        let o = Options {
            task: "fix it".into(),
            read: args(&["src/a.rs:2-3", "src/a.rs:4-99"]),
            write: args(&["src/b.rs"]),
            ..Options::default()
        };
        let scope = Scope::new(&p, &o.read, &o.write).unwrap();
        assert_eq!(
            brief(&o, Some(&scope)),
            "fix it\n\n<scope>\nRead: src/a.rs:2-3, src/a.rs:4-99\nRead and write: src/b.rs\n\
             Tools are refused anything else.\n</scope>\n\
             <file path=\"src/a.rs\" lines=\"2-3\">\n2\n3\n</file>\n\
             <file path=\"src/a.rs\" lines=\"4-5\">\n4\n5\n</file>"
        );
        assert_eq!(brief(&o, None), "fix it");
        let _ = std::fs::remove_dir_all(p);
    }

    #[test]
    fn slim_tools_drop_property_descriptions() {
        let mut read = crate::tools::specs().remove(0);
        slim(&mut read);
        assert_eq!(read.description, SLIM[0].1);
        assert!(!read.schema.to_string().contains("description"));
        assert_eq!(read.schema["required"], json!(["file_path"]));
    }

    #[test]
    fn the_diff_is_unified_with_three_lines_of_context() {
        let p = project("diff");
        let lines: String = (1..=20).map(|n| format!("{n}\n")).collect();
        std::fs::write(p.join("src/a.rs"), lines.replace("10\n", "ten\n")).unwrap();
        std::fs::write(p.join("src/new.rs"), "x\n").unwrap();
        let changed = vec![
            (p.join("src/a.rs"), Some(lines.into_bytes())),
            (p.join("src/new.rs"), None),
            (p.join("src/same.rs"), None),
        ];
        assert_eq!(
            diff(&changed, &p),
            "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -7,7 +7,7 @@\n 7\n 8\n 9\n-10\n+ten\n 11\n 12\n 13\n\
             --- /dev/null\n+++ b/src/new.rs\n@@ -0,0 +1,1 @@\n+x\n"
        );
        let _ = std::fs::remove_dir_all(p);
    }

    #[test]
    fn hunks_merge_when_their_context_meets() {
        let a: Vec<String> = (1..=20).map(|n| n.to_string()).collect();
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        let mut b = a.clone();
        b[4] = "five";
        b[11] = "twelve";
        b[19] = "twenty";
        let h = hunks(&a, &b);
        assert_eq!(h.matches("@@ -").count(), 2, "{h}");
        assert!(h.starts_with("@@ -2,14 +2,14 @@\n"), "{h}");
        assert!(h.contains("@@ -17,4 +17,4 @@\n"), "{h}");
    }

    #[test]
    fn cheap_is_the_configured_providers_small_model() {
        let mut s = crate::settings::Settings {
            model: Some("anthropic/claude-opus-5-5".into()),
            ..Default::default()
        };
        assert_eq!(model(Some("cheap"), &s), "anthropic/claude-haiku-4-5");
        assert_eq!(model(Some("openai/gpt-x"), &s), "openai/gpt-x");
        assert_eq!(model(None, &s), "anthropic/claude-opus-5-5");
        s.subagents.fast_model = Some("openai/mini".into());
        assert_eq!(model(Some("cheap"), &s), "openai/mini");
    }

    #[test]
    fn the_summary_names_how_it_ended() {
        let r = json!({"stopped": "max_turns", "turns": 3, "model": "a/b",
                       "tokens": {"input": 9, "output": 4}, "error": "reached the turn limit (3)"});
        assert_eq!(
            summary(&r),
            "axio work: max_turns after 3 turn(s) on a/b, 9 tokens in, 4 out: reached the turn limit (3)"
        );
    }
}

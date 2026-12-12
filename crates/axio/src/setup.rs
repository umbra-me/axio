//! Startup on the command line: the questions and notices of opening a
//! workspace, as lines on stderr and answers read from stdin. Deciding what
//! to ask and what loads is axio-core's (`workspace`).

use crate::{import, session};
use axio_core::workspace::{ImportDecision, ImportReview, Notice, SetupHost};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The terminal's stderr and stdin. Commands that cannot ask (`-p`, `axio
/// acp`) use it too; startup then asks only for `-r`'s pick.
#[derive(Default)]
pub struct Console<'a> {
    /// Reads answers instead of stdin: after setup at the terminal, its key
    /// reader owns stdin.
    pub keys: Option<&'a mut dyn FnMut(&str) -> String>,
}

impl Console<'_> {
    /// Shows `question` and reads one answer line.
    fn ask(&mut self, question: &str) -> Result<String, String> {
        if let Some(keys) = self.keys.as_mut() {
            return Ok(keys(question));
        }
        eprint!("{question}");
        let _ = io::stderr().flush();
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        Ok(answer)
    }
}

impl SetupHost for Console<'_> {
    fn notice(&mut self, notice: Notice<'_>) {
        match notice {
            Notice::Untrusted => eprintln!(
                "axio: ignoring this project's configuration (not trusted; run with --trust to allow it)"
            ),
            Notice::Duplicate(what) => eprintln!("axio: ignored duplicate {what}"),
            Notice::InvalidRule(rule) => eprintln!("axio: ignored the permission rule {rule:?}"),
            Notice::DeprecatedSetting(key) => eprintln!("axio: {key} is deprecated and ignored"),
            Notice::SkippedHook(why) => eprintln!("axio: skipped hook: {why}"),
            Notice::SkippedMcp(why) => eprintln!("axio: skipped MCP server: {why}"),
            Notice::McpFailed(why) => eprintln!(
                "axio: MCP server failed to start: {}",
                axio_core::text::clean(why)
            ),
            Notice::McpPending(line) => eprintln!("axio: {line}"),
            Notice::SkippedRole(why) => eprintln!("axio: skipped role file {why}"),
            Notice::ImportLater => {
                eprintln!("asking again next time; `axio import` reviews this any time")
            }
        }
    }

    fn trust_project(&mut self, root: &Path, files: &[PathBuf]) -> Result<bool, String> {
        eprintln!("This project has configuration that can make axio run programs:");
        for f in files {
            eprintln!("  {}", f.display());
        }
        let answer = self.ask(&format!("Trust {}? [y/N] ", root.display()))?;
        Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
    }

    /// Lists the sessions and reads which to continue: a number from 1,
    /// or nothing for the newest.
    fn pick_session(&mut self, recent: &[session::Summary]) -> Result<usize, String> {
        let now = std::time::SystemTime::now();
        for (i, s) in recent.iter().enumerate() {
            let secs = now.duration_since(s.modified).map_or(0, |d| d.as_secs());
            let age = match secs {
                0..60 => "just now".to_string(),
                60..3600 => format!("{}m ago", secs / 60),
                3600..86_400 => format!("{}h ago", secs / 3600),
                _ => format!("{}d ago", secs / 86_400),
            };
            let shown = s.label();
            let first: String = session::plain(shown.lines().next().unwrap_or(""))
                .chars()
                .take(70)
                .collect();
            eprint!("{:>2}  {age:>8}  {first}", i + 1);
            if s.messages > 0 {
                eprint!("  \x1b[2m({} messages)\x1b[0m", s.messages);
            }
            eprintln!();
        }
        let line = self.ask("Continue which? [1] ")?;
        let n = match line.trim() {
            "" => 1,
            t => t
                .parse::<usize>()
                .map_err(|_| format!("not a number: {t}"))?,
        };
        Ok(n.wrapping_sub(1))
    }

    fn review_imports(&mut self, review: ImportReview<'_>) -> Result<ImportDecision, String> {
        let cache = std::cell::RefCell::new(std::collections::HashMap::new());
        let versions = |h: &str| {
            cache
                .borrow_mut()
                .entry(h.to_string())
                .or_insert_with(|| import::harness_version(h, review.user_home))
                .clone()
        };
        eprint!("{}", import::render(review.pending, &versions));
        eprintln!("\n[a] import everything that works  [c] choose  [l] later  [n] never ask");
        eprintln!(
            "Turn this off any time: \"importFromOtherHarnesses\": \"off\" in {}",
            review.settings.display()
        );
        Ok(match self.ask("> ")?.trim().to_lowercase().as_str() {
            "a" => ImportDecision::All,
            "c" => ImportDecision::Choose,
            "n" => ImportDecision::Never,
            _ => ImportDecision::Later,
        })
    }

    fn choose_import(&mut self, i: &import::Item) -> Result<bool, String> {
        let answer = self.ask(&format!("Use {} {} {}? [y/N] ", i.harness, i.label, i.name))?;
        Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
    }

    fn executable(&mut self) -> Result<PathBuf, String> {
        crate::axio_exe()
    }
}

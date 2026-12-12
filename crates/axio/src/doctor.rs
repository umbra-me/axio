//! `axio doctor`: one line per check of this installation and its local
//! configuration. Nothing is started and no network call is made.

use axio_core::{auth, provider, sandbox, session, settings, workspace};
use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

pub const USAGE: &str = "Usage: axio doctor

Checks this installation and its local configuration, one line per check.
Starts no MCP server and makes no network call. Exits non-zero when a check
fails.";

pub fn main(args: &[String], home: &Path, cwd: &Path) -> Result<ExitCode, String> {
    if let Some(arg) = args.first() {
        return Err(format!("unknown option {arg}\n\n{USAGE}"));
    }
    let mut failed = false;
    let mut say = |status: &str, name: &str, message: &str| {
        failed |= status == "fail";
        println!("{status} {name}: {message}");
    };

    let version = option_env!("AXIO_DEV").unwrap_or(env!("CARGO_PKG_VERSION"));
    match std::env::current_exe() {
        Ok(exe) => say(
            "ok",
            "version",
            &format!(
                "axio {version}, installed through {}; {}",
                installed_through(&exe.display().to_string().to_lowercase()),
                exe.display()
            ),
        ),
        Err(e) => say(
            "fail",
            "version",
            &format!("axio {version}; cannot find the running binary: {e}"),
        ),
    }

    let mut settings_files = vec![("settings", home.join("settings.json"))];
    let project = settings::project_root(cwd).join(".axio/settings.json");
    if project.exists() {
        settings_files.push(("project settings", project));
    }
    for (name, path) in settings_files {
        let (status, message) = settings::examine(&path);
        say(status, &format!("{name} ({})", path.display()), &message);
    }

    match auth::read_whole(&home.join("permissions.json")) {
        Ok(doc) => {
            let projects = doc
                .get("projects")
                .and_then(|p| p.as_object())
                .map_or(0, |p| p.len());
            say(
                "ok",
                "permissions",
                &format!("saved rules for {projects} project(s)"),
            );
        }
        Err(e) => say("fail", "permissions", &e),
    }

    match auth::read_whole(&home.join("auth.json")) {
        Ok(saved) => {
            let mut found: Vec<String> = saved
                .keys()
                .filter(|k| *k != "mcp")
                .map(|k| format!("{k} in auth.json"))
                .collect();
            for p in provider::KNOWN {
                let mut names = auth::key_names(p);
                if p == "anthropic" {
                    names.push("ANTHROPIC_AUTH_TOKEN".into());
                }
                found.extend(
                    names
                        .into_iter()
                        .filter(|n| std::env::var_os(n).is_some_and(|v| !v.is_empty())),
                );
            }
            if found.is_empty() {
                say(
                    "warn",
                    "sign-ins",
                    "none found; run `axio auth set <provider>` or /login",
                );
            } else {
                say("ok", "sign-ins", &found.join(", "));
            }
        }
        Err(e) => say("fail", "sign-ins", &e),
    }

    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let term = std::env::var("TERM").unwrap_or_default();
    let mut message = format!(
        "TTY={tty}; TERM={term}; COLORTERM={}; colour {}",
        std::env::var("COLORTERM").unwrap_or_default(),
        if std::env::var_os("NO_COLOR").is_some() {
            "off (NO_COLOR)"
        } else {
            "on"
        }
    );
    let fine = tty && !term.is_empty() && term != "dumb";
    if !tty {
        message.push_str("; run it from an interactive terminal");
    } else if !fine {
        message.push_str("; set TERM to your terminal's type");
    }
    say(if fine { "ok" } else { "warn" }, "terminal", &message);

    // The servers `axio mcp list` shows: what a run here would start.
    let options = workspace::Options {
        no_session: true,
        inspect: Some(workspace::Inspect::Mcp),
        ..Default::default()
    };
    match workspace::prepare(home, cwd, &options, &mut crate::setup::Console::default()) {
        Ok(workspace::Opened::Mcp(config)) => {
            for skipped in &config.skipped {
                say("warn", "mcp", &format!("skipped {skipped}"));
            }
            if config.servers.is_empty() {
                say("ok", "mcp", "no servers configured");
            }
            for server in &config.servers {
                let name = format!("mcp.{}", server.name);
                if server.url.is_some() {
                    say("ok", &name, "HTTP server; not contacted");
                } else if command_exists(&server.command) {
                    say(
                        "ok",
                        &name,
                        &format!("`{}` found; not started", server.command),
                    );
                } else {
                    say(
                        "fail",
                        &name,
                        &format!(
                            "`{}` is not on PATH; install it or fix the command",
                            server.command
                        ),
                    );
                }
            }
        }
        Ok(_) => {}
        Err(e) => say("fail", "mcp", &e),
    }

    if sandbox::available() {
        say("ok", "sandbox", "available");
    } else {
        say(
            "warn",
            "sandbox",
            if cfg!(target_os = "linux") {
                "unavailable; install bubblewrap and allow user namespaces"
            } else if cfg!(target_os = "macos") {
                "unavailable; /usr/bin/sandbox-exec is missing"
            } else {
                "not on this OS; permission rules still apply"
            },
        );
    }

    // A session file made and removed the way a run makes one.
    let dir = session::dir_for(home, cwd);
    let name = format!("session folder ({})", dir.display());
    match session::Session::create(&dir, cwd) {
        Ok(created) => {
            let path = created.path.clone();
            drop(created);
            let _ = std::fs::remove_file(&path);
            let last = match session::latest(&dir) {
                Some(last) => format!("`axio -c` continues {}", last.display()),
                None => "no sessions here yet".into(),
            };
            say("ok", &name, &format!("writable; {last}"));
        }
        Err(e) => say("fail", &name, &format!("not writable: {e}")),
    }

    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn installed_through(exe: &str) -> &'static str {
    if exe.contains("cellar") || exe.contains("homebrew") {
        "Homebrew"
    } else if exe.contains("axio-dev") {
        "axd"
    } else if exe.contains(".cargo") {
        "cargo"
    } else if cfg!(windows) && exe.contains("programs\\axio") {
        "the PowerShell installer"
    } else if exe.contains(".local/bin") {
        "install.sh"
    } else {
        "a local build or a copy"
    }
}

fn command_exists(command: &str) -> bool {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| program_on_path(&dir, command, cfg!(windows)))
    })
}

/// Whether `dir` holds the program `Command::new(command)` would start.
/// `windows` selects that platform's lookup so tests can cover it anywhere.
fn program_on_path(dir: &Path, command: &str, windows: bool) -> bool {
    // `Command::new` appends `.exe` when the name has no extension, and it
    // does not search PATHEXT, so `npx.cmd` is not a program it can start.
    if windows && !command.contains('.') {
        return dir.join(format!("{command}.exe")).is_file();
    }
    dir.join(command).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_lookup_matches_the_exe_spawn_and_ignores_cmd_shims() {
        let dir = std::env::temp_dir().join(format!("axio-which-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("npx.CMD"), b"@echo off\n").unwrap();
        assert!(
            !program_on_path(&dir, "npx", true),
            "npx.cmd would not be started by Command::new"
        );
        std::fs::write(dir.join("npx.exe"), b"MZ").unwrap();
        assert!(program_on_path(&dir, "npx", true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

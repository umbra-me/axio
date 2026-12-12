use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[allow(dead_code)]
#[path = "../src/cli.rs"]
mod cli;

fn contains_word(script: &str, word: &str) -> bool {
    script
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .any(|part| part == word)
}

#[test]
fn every_shells_completion_names_every_subcommand_from_the_table() {
    for shell in cli::Shell::ALL {
        let script = cli::completion(shell).unwrap();
        for command in cli::COMMANDS {
            if command.name == "agent" {
                assert!(
                    !contains_word(&script, "agent"),
                    "{shell:?} offers the hidden agent command"
                );
                continue;
            }
            assert!(
                contains_word(&script, command.name),
                "{shell:?} completion does not name {}",
                command.name
            );
        }
    }
}

#[test]
fn mcp_completions_cover_configuration_commands() {
    let mcp = cli::COMMANDS.iter().find(|c| c.name == "mcp").unwrap();
    for action in [
        "add", "remove", "enable", "disable", "list", "login", "logout",
    ] {
        assert!(mcp.subcommands.contains(&action), "missing mcp {action}");
    }
    for flag in ["--project", "--env"] {
        assert!(mcp.flags.contains(&flag), "missing mcp {flag}");
    }
}

struct Home {
    root: PathBuf,
}

impl Home {
    fn new(name: &str) -> Home {
        let root =
            std::env::temp_dir().join(format!("axio-completions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("work")).unwrap();
        Home { root }
    }

    fn run(&self, command_args: &[&str], args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_axio"));
        command
            .args(command_args)
            .args(args)
            .current_dir(self.root.join("work"))
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("TERM", "xterm-256color")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in extra {
            command.env(name, value);
        }
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        for name in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        finish(&mut command)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn text(output: &Output) -> String {
    let mut all = output.stdout.clone();
    all.extend_from_slice(&output.stderr);
    String::from_utf8_lossy(&all).into_owned()
}

/// Waits for `command` and kills it if it is still running after a few
/// seconds, so a command that reads stdin cannot hang the suite.
fn finish(command: &mut Command) -> Output {
    let mut child = command.spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            let _ = child.wait();
            drop(out.join());
            drop(err.join());
            panic!("command did not exit within 5s");
        }
        std::thread::park_timeout(Duration::from_millis(20));
    };
    Output {
        status,
        stdout: out.join().unwrap(),
        stderr: err.join().unwrap(),
    }
}

#[test]
fn completions_offer_global_flags_after_a_valued_flag() {
    let script = cli::completion(cli::Shell::Bash).unwrap();
    let reply = bash_completions(&script, &["axio", "-m", "x", "--ef"]);
    if let Some(reply) = reply {
        assert!(
            reply.split_whitespace().any(|word| word == "--effort"),
            "axio -m x --ef did not complete --effort: {reply}"
        );
    }
    let reply = bash_completions(&script, &["axio", "-p", "--mo"]);
    if let Some(reply) = reply {
        assert!(
            reply.split_whitespace().any(|word| word == "--model"),
            "axio -p --mo did not complete --model: {reply}"
        );
    }
    let zsh = cli::completion(cli::Shell::Zsh).unwrap();
    assert!(
        !zsh.contains("words[2]"),
        "zsh still treats the second word as the subcommand"
    );
    let powershell = cli::completion(cli::Shell::Powershell).unwrap();
    assert!(
        powershell.contains("IsNullOrEmpty($wordToComplete)"),
        "powershell drops an empty word being completed"
    );
    assert!(
        !powershell.contains("$words[1]"),
        "powershell still treats the first argument as the subcommand"
    );
}

fn shell_command(name: &str) -> Command {
    // Windows may resolve bash to a WSL launcher without a distribution.
    #[cfg(windows)]
    if name == "bash"
        && let Some(root) = std::env::var_os("ProgramFiles")
    {
        let bash = PathBuf::from(root).join("Git/bin/bash.exe");
        if bash.is_file() {
            return Command::new(bash);
        }
    }
    Command::new(name)
}

#[test]
fn completion_scripts_are_valid_shell_syntax() {
    for (shell, script) in [
        ("bash", cli::completion(cli::Shell::Bash).unwrap()),
        ("zsh", cli::completion(cli::Shell::Zsh).unwrap()),
        ("fish", cli::completion(cli::Shell::Fish).unwrap()),
    ] {
        if shell_command(shell)
            .arg("-c")
            .arg("exit 0")
            .output()
            .is_err()
        {
            continue;
        }
        let run = shell_command(shell)
            .args(["-n", "-c", &script])
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{shell} -n failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

#[test]
fn bash_completion_falls_back_to_files_and_fish_completes_export_output_paths() {
    let bash = cli::completion(cli::Shell::Bash).unwrap();
    assert!(
        bash.contains("complete -o default"),
        "bash completion does not fall back to file names"
    );
    let fish = cli::completion(cli::Shell::Fish).unwrap();
    let output = fish
        .lines()
        .find(|line| line.contains("from export") && line.contains(" -l output"))
        .expect("export --output completion");
    assert!(
        output.contains(" -r") && output.contains(" -F"),
        "export --output does not complete files: {output}"
    );
}

#[test]
fn each_command_flag_is_accepted_by_its_parser() {
    let home = Home::new("flags");
    for command in cli::COMMANDS {
        if command.name == "work" {
            for flag in command.flags {
                let with_value = vec![(*flag).to_string(), "1".into(), "task".into()];
                let bare = vec![(*flag).to_string(), "task".into()];
                let unknown = |args: &Vec<String>| {
                    axio_core::work::parse(args)
                        .err()
                        .is_some_and(|error| error.contains("unknown option"))
                };
                assert!(
                    !unknown(&with_value) || !unknown(&bare),
                    "axio work does not accept {flag}"
                );
            }
            continue;
        }
        for flag in command.flags {
            let mut args = vec![command.name];
            match (command.name, *flag) {
                ("settings", "--project") => args.extend(["--project", "list"]),
                ("settings", "--force") => {
                    args.extend(["--project", "--force", "set", "model", "stub/m"])
                }
                ("settings", "--json") => args.extend(["list", "--json"]),
                ("plugin" | "mcp", "--project") => args.extend(["list", "--project"]),
                ("mcp", "--env") => {
                    args.extend(["add", "example", "--env", "TEST", "--", "example"])
                }
                ("export", "-s" | "--session" | "-o" | "--output") | ("acp", "--profile") => {
                    args.extend([*flag, "standard"]);
                }
                _ => args.push(flag),
            }
            let extra: &[(&str, &str)] = if command.name == "update" {
                &[("AXIO_UPDATE_URL", "http://127.0.0.1:9")]
            } else {
                &[]
            };
            let run = home.run(&[], &args, extra);
            let all = text(&run);
            if matches!(command.name, "mcp" | "settings") {
                assert!(
                    run.status.success(),
                    "axio {} failed:\n{all}",
                    args.join(" ")
                );
            }
            assert!(
                !all.contains("unknown option"),
                "axio {} rejected {}:\n{all}",
                args.join(" "),
                flag
            );
        }
    }
}

fn bash_completions(script: &str, words: &[&str]) -> Option<String> {
    if shell_command("bash")
        .arg("-c")
        .arg("exit 0")
        .output()
        .is_err()
    {
        return None;
    }
    let listed = words
        .iter()
        .map(|word| format!("'{}'", word.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ");
    let program = format!(
        r#"{script}
COMP_WORDS=({listed})
COMP_CWORD={}
COMP_LINE="${{COMP_WORDS[*]}}"
COMP_POINT=${{#COMP_LINE}}
_axio
printf '%s\n' "${{COMPREPLY[@]}}"
"#,
        words.len() - 1
    );
    let run = shell_command("bash")
        .arg("-c")
        .arg(program)
        .output()
        .unwrap();
    let mut all = String::from_utf8_lossy(&run.stdout).into_owned();
    all.push_str(&String::from_utf8_lossy(&run.stderr));
    assert!(run.status.success(), "bash completion failed: {all}");
    Some(all)
}

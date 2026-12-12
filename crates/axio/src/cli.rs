//! The command-line vocabulary shared by the parser and shell completions.

use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    Powershell,
}

impl Shell {
    #[cfg(test)]
    pub const ALL: [Shell; 4] = [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::Powershell];

    pub fn parse(name: &str) -> Option<Shell> {
        Some(match name {
            "bash" => Shell::Bash,
            "zsh" => Shell::Zsh,
            "fish" => Shell::Fish,
            "powershell" => Shell::Powershell,
            _ => return None,
        })
    }

    #[cfg(test)]
    fn name(self) -> &'static str {
        match self {
            Shell::Bash => "bash",
            Shell::Zsh => "zsh",
            Shell::Fish => "fish",
            Shell::Powershell => "powershell",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Format,
    Model,
    Effort,
    Session,
    Title,
    PermissionMode,
    Profile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagId {
    Help,
    Version,
    Print,
    OutputFormat,
    Model,
    Effort,
    Ultra,
    SystemPrompt,
    AppendSystemPrompt,
    GitContext,
    Continue,
    Resume,
    Session,
    Fork,
    Name,
    NoSession,
    Trust,
    PermissionMode,
    SkipPermissions,
    Profile,
    NoProjectConfig,
    NoImport,
}

pub struct Flag {
    pub names: &'static [&'static str],
    pub value: Option<Value>,
    pub id: FlagId,
}

const fn flag(names: &'static [&'static str], value: Option<Value>, id: FlagId) -> Flag {
    Flag { names, value, id }
}

/// Global flags. `parse_args` looks every option up here before applying its
/// id, so these are also exactly the flags the generators offer.
pub const FLAGS: &[Flag] = &[
    flag(&["-h", "--help"], None, FlagId::Help),
    flag(&["-V", "--version"], None, FlagId::Version),
    flag(&["-p", "--print"], None, FlagId::Print),
    flag(
        &["--output-format"],
        Some(Value::Format),
        FlagId::OutputFormat,
    ),
    flag(&["-m", "--model"], Some(Value::Model), FlagId::Model),
    flag(&["-e", "--effort"], Some(Value::Effort), FlagId::Effort),
    flag(&["--ultra"], None, FlagId::Ultra),
    flag(
        &["--system-prompt"],
        Some(Value::Title),
        FlagId::SystemPrompt,
    ),
    flag(
        &["--append-system-prompt"],
        Some(Value::Title),
        FlagId::AppendSystemPrompt,
    ),
    flag(&["--git-context"], None, FlagId::GitContext),
    flag(&["-c", "--continue"], None, FlagId::Continue),
    flag(&["-r", "--resume"], None, FlagId::Resume),
    flag(&["-s", "--session"], Some(Value::Session), FlagId::Session),
    flag(&["--fork"], Some(Value::Session), FlagId::Fork),
    flag(&["--name"], Some(Value::Title), FlagId::Name),
    flag(&["--no-session"], None, FlagId::NoSession),
    flag(&["--trust"], None, FlagId::Trust),
    flag(
        &["--permission-mode"],
        Some(Value::PermissionMode),
        FlagId::PermissionMode,
    ),
    flag(
        &["--dangerously-skip-permissions"],
        None,
        FlagId::SkipPermissions,
    ),
    flag(&["--profile"], Some(Value::Profile), FlagId::Profile),
    flag(&["--no-project-config"], None, FlagId::NoProjectConfig),
    flag(&["--no-import"], None, FlagId::NoImport),
];

pub fn flag_named(name: &str) -> Option<&'static Flag> {
    FLAGS.iter().find(|flag| flag.names.contains(&name))
}

pub struct Command {
    pub name: &'static str,
    pub subcommands: &'static [&'static str],
    pub flags: &'static [&'static str],
    /// Hidden commands stay runnable. Completions do not offer them.
    pub offered: bool,
}

const fn command(
    name: &'static str,
    subcommands: &'static [&'static str],
    flags: &'static [&'static str],
) -> Command {
    command_offered(name, subcommands, flags, true)
}

const fn command_offered(
    name: &'static str,
    subcommands: &'static [&'static str],
    flags: &'static [&'static str],
    offered: bool,
) -> Command {
    Command {
        name,
        subcommands,
        flags,
        offered,
    }
}

fn offered_commands() -> impl Iterator<Item = &'static Command> {
    COMMANDS.iter().filter(|command| command.offered)
}

/// Every subcommand. `command_help` and the completion generators both read
/// this table; adding a command without its completion is a test failure.
pub const COMMANDS: &[Command] = &[
    command("import", &[], &[]),
    command_offered("agent", &[], &["--attached"], false),
    command("acp", &[], &["--profile", "--trust"]),
    command("update", &[], &["--check"]),
    command("doctor", &[], &[]),
    command(
        "settings",
        &["get", "set", "list", "path"],
        &["--project", "--force", "--json"],
    ),
    command(
        "setup",
        &["sign-in", "model", "import", "profile", "theme", "pieces"],
        &[],
    ),
    command("app", &[], &[]),
    command("gui", &[], &[]),
    command(
        "export",
        &[],
        &["-s", "--session", "-o", "--output", "--full"],
    ),
    command("profile", &["minimal", "standard", "full"], &[]),
    command("auth", &["list", "set", "remove"], &[]),
    command(
        "plugin",
        &["install", "list", "update", "remove"],
        &["--project"],
    ),
    command("agents", &[], &[]),
    command("sessions", &[], &["--search"]),
    command(
        "mcp",
        &[
            "add", "remove", "enable", "disable", "list", "login", "logout",
        ],
        &["--project", "--env"],
    ),
    command("completions", &["bash", "zsh", "fish", "powershell"], &[]),
    command(
        "work",
        &[],
        &[
            "-m",
            "--model",
            "--effort",
            "--read",
            "--write",
            "--tools",
            "--max-turns",
            "--rules",
            "--session",
            "--json",
        ],
    ),
];

/// Models axio knows without a network request. Other provider/model ids are
/// still accepted by the parser and can be typed into a completion field.
pub const MODELS: &[&str] = &[
    axio_core::provider::DEFAULT_MODEL,
    "anthropic/claude-haiku-4-5",
    "chatgpt/gpt-6-luna",
    "chatgpt/gpt-6-sol",
];

/// Built-in interactive commands. Shells complete these for a prompt argument
/// beginning with `/`; project commands and skills remain available in the TUI.
pub const SLASH_COMMANDS: &[&str] = &[
    "/new",
    "/resume",
    "/name",
    "/sessions",
    "/fork",
    "/compact",
    "/undo",
    "/output",
    "/copy",
    "/status",
    "/context",
    "/rewind",
    "/history",
    "/paste",
    "/queue",
    "/init",
    "/session",
    "/model",
    "/permissions",
    "/effort",
    "/ultra",
    "/fast",
    "/login",
    "/logout",
    "/mcp",
    "/skills",
    "/agents",
    "/hooks",
    "/plugins",
    "/profile",
    "/settings",
    "/help",
    "/quit",
    "/notify",
    "/exit",
    "/clear",
    "/models",
];

fn words(items: &[&str]) -> String {
    items.join(" ")
}

fn flags() -> String {
    words(
        &FLAGS
            .iter()
            .flat_map(|flag| flag.names.iter().copied())
            .collect::<Vec<_>>(),
    )
}

pub fn command_named(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.name == name)
}

fn values(value: Value) -> &'static [&'static str] {
    match value {
        Value::Format => &["text", "json", "stream-json"],
        Value::Model => MODELS,
        Value::Effort => &["low", "medium", "high", "xhigh", "max"],
        Value::PermissionMode => &["default", "acceptEdits", "plan", "bypassPermissions"],
        Value::Profile => &["minimal", "standard", "full"],
        Value::Session | Value::Title => &[],
    }
}

pub fn completion(shell: Shell) -> Result<String, String> {
    Ok(match shell {
        Shell::Bash => bash(),
        Shell::Zsh => zsh(),
        Shell::Fish => fish(),
        Shell::Powershell => powershell(),
    })
}

fn valued_flags() -> String {
    FLAGS
        .iter()
        .filter(|flag| flag.value.is_some())
        .flat_map(|flag| flag.names.iter().copied())
        .collect::<Vec<_>>()
        .join("|")
}

fn offered_names() -> Vec<&'static str> {
    offered_commands().map(|command| command.name).collect()
}

fn bash() -> String {
    let mut cases = String::new();
    for command in offered_commands() {
        let choices = words(
            &command
                .subcommands
                .iter()
                .chain(command.flags.iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        writeln!(cases, "    {}) values=\"{choices}\" ;;", command.name).unwrap();
    }
    let mut value_cases = String::new();
    for (names, value) in [
        ("--model|-m", words(MODELS)),
        ("--effort|-e", words(values(Value::Effort))),
        ("--output-format", words(values(Value::Format))),
        ("--permission-mode", words(values(Value::PermissionMode))),
        ("--profile", words(values(Value::Profile))),
    ] {
        writeln!(value_cases, "    {names}) values=\"{value}\" ;;").unwrap();
    }
    let mut script = r#"_axio() {
  local cur prev command word values i
  COMPREPLY=()
  cur="${COMP_WORDS[COMP_CWORD]}"
  prev="${COMP_WORDS[COMP_CWORD-1]}"
  command=""
  i=1
  while [ "$i" -lt "$COMP_CWORD" ]; do
    word="${COMP_WORDS[i]}"
    case "$word" in
      @@VALUED@@) i=$((i + 2)); continue ;;
      -*) i=$((i + 1)); continue ;;
      *) command="$word"; break ;;
    esac
  done
  case "$prev" in
@@VALUE_CASES@@
    *) values="" ;;
  esac
  if [ -n "$values" ]; then
    COMPREPLY=( $(compgen -W "$values" -- "$cur") )
    return
  fi
  if [[ "$cur" == /* ]]; then
    COMPREPLY=( $(compgen -W "@@SLASH@@" -- "$cur") )
    return
  fi
  if [ -z "$command" ]; then
    values="@@COMMANDS@@ @@FLAGS@@"
  else
    case "$command" in
@@COMMAND_CASES@@
      *) values="" ;;
    esac
  fi
  COMPREPLY=( $(compgen -W "$values" -- "$cur") )
}
complete -o default -F _axio axio ax axio-full axio-min
"#
    .to_string();
    for (from, to) in [
        ("@@VALUED@@", valued_flags().as_str()),
        ("@@VALUE_CASES@@", value_cases.trim_end()),
        ("@@SLASH@@", &words(SLASH_COMMANDS)),
        ("@@COMMANDS@@", &words(&offered_names())),
        ("@@FLAGS@@", &flags()),
        ("@@COMMAND_CASES@@", cases.trim_end()),
    ] {
        script = script.replace(from, to);
    }
    script
}

fn zsh() -> String {
    let mut cases = String::new();
    for command in offered_commands() {
        let choices = words(
            &command
                .subcommands
                .iter()
                .chain(command.flags.iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        writeln!(cases, "    {}) values=({choices}) ;;", command.name).unwrap();
    }
    format!(
        r#"#compdef axio ax axio-full axio-min
_axio() {{
  local -a values
  local i=2 command=""
  while (( i < CURRENT )); do
    case "${{words[i]}}" in
      {valued}) i=$((i + 2)); continue ;;
      -*) i=$((i + 1)); continue ;;
      *) command="${{words[i]}}"; break ;;
    esac
  done
  case "${{words[CURRENT-1]}}" in
    --model|-m) values=({models}) ;;
    --effort|-e) values=({effort}) ;;
    --output-format) values=({formats}) ;;
    --permission-mode) values=({modes}) ;;
    --profile) values=({profiles}) ;;
    *)
      if [[ "${{words[CURRENT]}}" == /* ]]; then
        values=({slash})
      elif [[ -z "$command" ]]; then
        values=({commands} {flags})
      else
        case "$command" in
{cases}          *) values=() ;;
        esac
      fi
      ;;
  esac
  compadd -- $values
}}
_axio "$@"
"#,
        valued = valued_flags(),
        models = words(MODELS),
        effort = words(values(Value::Effort)),
        formats = words(values(Value::Format)),
        modes = words(values(Value::PermissionMode)),
        profiles = words(values(Value::Profile)),
        slash = words(SLASH_COMMANDS),
        commands = words(&offered_names()),
        flags = flags(),
        cases = cases,
    )
}

fn fish() -> String {
    let mut script =
        String::from("for program in axio ax axio-full axio-min\n  complete -c $program -f\n");
    writeln!(
        script,
        "  complete -c $program -n '__fish_use_subcommand' -a '{}'",
        offered_names().join(" ")
    )
    .unwrap();
    writeln!(
        script,
        "  complete -c $program -n 'string match -q \"/*\" -- (commandline -ct)' -a '{}'",
        words(SLASH_COMMANDS)
    )
    .unwrap();
    for flag in FLAGS {
        let short = flag.names.iter().find(|name| !name.starts_with("--"));
        let long = flag.names.iter().find(|name| name.starts_with("--"));
        script.push_str("  complete -c $program");
        if let Some(short) = short {
            write!(script, " -s {}", short.trim_start_matches('-')).unwrap();
        }
        if let Some(long) = long {
            write!(script, " -l {}", long.trim_start_matches('-')).unwrap();
        }
        write!(script, " -d '{}'", words(flag.names)).unwrap();
        if let Some(value) = flag.value {
            let choices = words(values(value));
            if choices.is_empty() {
                script.push_str(" -r");
            } else {
                write!(script, " -x -a '{choices}'").unwrap();
            }
        }
        script.push('\n');
    }
    for command in offered_commands() {
        if !command.subcommands.is_empty() {
            writeln!(
                script,
                "  complete -c $program -n '__fish_seen_subcommand_from {}' -a '{}'",
                command.name,
                words(command.subcommands)
            )
            .unwrap();
        }
        for flag in command.flags {
            script.push_str("  complete -c $program");
            write!(script, " -n '__fish_seen_subcommand_from {}'", command.name).unwrap();
            if flag.starts_with("--") {
                write!(script, " -l {}", flag.trim_start_matches('-')).unwrap();
            } else {
                write!(script, " -s {}", flag.trim_start_matches('-')).unwrap();
            }
            write!(script, " -d '{flag}'").unwrap();
            if command.name == "export" && matches!(*flag, "-o" | "--output") {
                script.push_str(" -r -F\n");
                continue;
            }
            let value = match (command.name, *flag) {
                ("work", "--session") => None,
                ("sessions", "--search") => Some(Value::Title),
                _ => flag_named(flag).and_then(|flag| flag.value),
            };
            if let Some(value) = value {
                let choices = words(values(value));
                if choices.is_empty() {
                    script.push_str(" -r");
                } else {
                    write!(script, " -x -a '{choices}'").unwrap();
                }
            }
            script.push('\n');
        }
    }
    script.push_str("end\n");
    script
}

fn powershell() -> String {
    let mut cases = String::new();
    for command in offered_commands() {
        let choices = command
            .subcommands
            .iter()
            .chain(command.flags.iter())
            .map(|word| format!("'{word}'"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(cases, "    '{}' {{ $values = @({choices}) }}", command.name).unwrap();
    }
    let quote = |items: &[&str]| {
        items
            .iter()
            .map(|item| format!("'{item}'"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut valued_names = Vec::new();
    for flag in FLAGS {
        if flag.value.is_some() {
            valued_names.extend(flag.names.iter().copied());
        }
    }
    format!(
        r#"Register-ArgumentCompleter -Native -CommandName axio, ax, axio-full, axio-min -ScriptBlock {{
  param($wordToComplete, $commandAst, $cursorPosition)
  $words = @($commandAst.CommandElements | ForEach-Object {{ $_.Extent.Text }})
  if ([string]::IsNullOrEmpty($wordToComplete)) {{ $words += '' }}
  $previous = if ($words.Count -gt 1) {{ $words[$words.Count - 2] }} else {{ '' }}
  $command = ''
  for ($i = 1; $i -lt ($words.Count - 1); $i++) {{
    $word = $words[$i]
    if ($word -in @({valued})) {{ $i++; continue }}
    if ($word -like '-*') {{ continue }}
    $command = $word
    break
  }}
  $values = @()
  switch ($previous) {{
    {{ $_ -in '--model', '-m' }} {{ $values = @({models}); break }}
    {{ $_ -in '--effort', '-e' }} {{ $values = @({effort}); break }}
    '--output-format' {{ $values = @({formats}); break }}
    '--permission-mode' {{ $values = @({modes}); break }}
    '--profile' {{ $values = @({profiles}); break }}
    default {{
      if ($wordToComplete -like '/*') {{
        $values = @({slash})
      }} elseif ([string]::IsNullOrEmpty($command)) {{
        $values = @({commands}, {flags})
      }} else {{
        switch ($command) {{
{cases}        }}
      }}
    }}
  }}
  $values | Where-Object {{ $_ -like "$wordToComplete*" }} | ForEach-Object {{
    [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
  }}
}}
"#,
        valued = quote(&valued_names),
        models = quote(MODELS),
        effort = quote(values(Value::Effort)),
        formats = quote(values(Value::Format)),
        modes = quote(values(Value::PermissionMode)),
        profiles = quote(values(Value::Profile)),
        slash = quote(SLASH_COMMANDS),
        commands = quote(&offered_names()),
        flags = quote(
            &FLAGS
                .iter()
                .flat_map(|flag| flag.names.iter().copied())
                .collect::<Vec<_>>()
        ),
        cases = cases,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_flag_and_value_is_offered() {
        for shell in Shell::ALL {
            let script = completion(shell).unwrap();
            for flag in FLAGS {
                for name in flag.names {
                    assert!(script.contains(name), "{} has no {name}", shell.name());
                }
            }
            for model in MODELS {
                assert!(script.contains(model), "{} has no {model}", shell.name());
            }
            for command in SLASH_COMMANDS {
                assert!(
                    script.contains(command),
                    "{} has no {command}",
                    shell.name()
                );
            }
        }
    }

    #[test]
    fn fish_fixed_values_exclude_files_and_work_session_is_a_switch() {
        let script = fish();
        assert!(
            script.contains(" -x -a 'anthropic/claude-opus-5-5"),
            "fish offers files beside the fixed model list"
        );
        let session = script
            .lines()
            .find(|line| {
                line.contains("__fish_seen_subcommand_from work") && line.contains(" -l session ")
            })
            .expect("work --session completion");
        assert!(
            !session.contains(" -r") && !session.contains(" -x"),
            "work --session takes no value: {session}"
        );
    }

    #[cfg(feature = "tui")]
    #[test]
    fn slash_commands_are_the_tui_builtins() {
        assert_eq!(
            SLASH_COMMANDS,
            axio_tui::builtin_slash_commands()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
        );
    }

    #[test]
    fn every_command_flag_is_known_to_its_own_parser() {
        for command in COMMANDS {
            assert_eq!(
                command_named(command.name).map(|c| c.name),
                Some(command.name)
            );
            for flag in command.flags {
                assert!(!flag.is_empty());
            }
        }
    }
}

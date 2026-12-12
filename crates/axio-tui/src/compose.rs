use crate::{editor::Editor, term};
use axio_core::private;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::iter::Peekable;
use std::path::PathBuf;
use std::process::Command;
use std::str::Bytes;

#[cold]
pub fn edit_prompt(
    editor: &mut Editor,
    raw: &term::RawMode,
    row: usize,
) -> Result<(), &'static str> {
    print!("\r");
    if row > 0 {
        print!("\x1b[{row}A");
    }
    print!("\x1b[J");
    let _ = io::stdout().flush();

    let (mut command, draft) = match prepare(&editor.text()) {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("axio: {error}");
            return Ok(());
        }
    };
    if let Some(error) = raw.run_editor(&mut command)? {
        eprintln!("axio: {error}");
    } else if let Ok(text) = fs::read_to_string(&draft.0) {
        editor.prefill(&term::clean(text.trim_start_matches('\u{feff}')));
    } else {
        eprintln!("axio: could not read the editor draft");
    }
    Ok(())
}

struct Draft(PathBuf);

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn prepare(text: &str) -> Result<(Command, Draft), &'static str> {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let mut command = editor_command(visual.as_deref(), editor.as_deref())?;
    let path = private::temporary_path("axio-draft", ".md")
        .map_err(|_| "could not name the editor draft")?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    command.arg(&path);
    let mut file = options
        .open(&path)
        .map_err(|_| "could not create the editor draft")?;
    let draft = Draft(path);
    let written = file.write_all(text.as_bytes());
    drop(file);
    written.map_err(|_| "could not write the editor draft")?;
    Ok((command, draft))
}

fn editor_command(visual: Option<&str>, editor: Option<&str>) -> Result<Command, &'static str> {
    let default = if cfg!(windows) { "notepad" } else { "vi" };
    let command = visual
        .filter(|s| !s.trim().is_empty())
        .or(editor.filter(|s| !s.trim().is_empty()))
        .unwrap_or(default);
    let mut words = command.bytes().peekable();
    let program = next_arg(&mut words)?
        .filter(|s| !s.is_empty())
        .ok_or("editor command has no program")?;
    #[cfg(windows)]
    let program = {
        // Rust can implicitly run cmd.exe for a batch file.
        match std::path::Path::new(&program).extension() {
            None => program + ".exe",
            Some(ext) if ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com") => {
                program
            }
            _ => {
                return Err("editor command must name an executable (.exe or .com)");
            }
        }
    };
    let mut command = Command::new(program);
    while let Some(word) = next_arg(&mut words)? {
        command.arg(word);
    }
    Ok(command)
}

/// Shell quoting and escaping, without expanding variables or metacharacters.
fn next_arg(bytes: &mut Peekable<Bytes<'_>>) -> Result<Option<String>, &'static str> {
    let mut quote = 0;
    let mut word = Vec::new();
    let mut started = false;
    while let Some(mut byte) = bytes.next() {
        if quote == 0 && byte.is_ascii_whitespace() {
            if started {
                break;
            }
            continue;
        }
        if quote != 0 && quote == byte {
            quote = 0;
            continue;
        }
        if quote == 0 && matches!(byte, b'\'' | b'"') {
            quote = byte;
            started = true;
            continue;
        }
        if byte == b'\\' && quote != b'\'' {
            if let Some(&next) = bytes.peek() {
                if next == b'\n' {
                    bytes.next();
                    continue;
                }
                let escape = if quote == 0 {
                    !cfg!(windows) || next.is_ascii_whitespace() || matches!(next, b'\'' | b'"')
                } else {
                    matches!(next, b'"' | b'$' | b'`') || (!cfg!(windows) && next == b'\\')
                };
                if escape {
                    bytes.next();
                    byte = next;
                }
            } else if !cfg!(windows) && quote == 0 {
                return Err("unterminated escape in editor command");
            }
        }
        started = true;
        word.push(byte);
    }
    if quote != 0 {
        return Err("unterminated quote in editor command");
    }
    if !started {
        return Ok(None);
    }
    // Quoting only removes ASCII bytes, preserving UTF-8.
    String::from_utf8(word)
        .map(Some)
        .map_err(|_| "invalid UTF-8 in editor command")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_precedence_and_quoted_arguments() {
        let cmd = editor_command(
            Some(r#"code --wait 'two words' "" $(literal) "café""#),
            Some("vi"),
        )
        .unwrap();
        assert_eq!(
            cmd.get_program(),
            if cfg!(windows) { "code.exe" } else { "code" }
        );
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            ["--wait", "two words", "", "$(literal)", "café"]
        );
        assert_eq!(
            editor_command(Some(" "), Some("vim"))
                .unwrap()
                .get_program(),
            if cfg!(windows) { "vim.exe" } else { "vim" }
        );
        assert_eq!(
            editor_command(None, None).unwrap().get_program(),
            if cfg!(windows) { "notepad.exe" } else { "vi" }
        );
        assert!(editor_command(Some("vi 'bad"), None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_editor_preserves_path_separators_and_rejects_batch_files() {
        let program = r"\\server\path with spaces\editor.exe";
        let cmd = editor_command(Some(&format!(r#""{program}" --wait"#)), None).unwrap();
        assert_eq!(cmd.get_program(), program);
        assert!(editor_command(Some("editor.CMD"), None).is_err());
    }
}

//! `axio auth`: the command-line half of the credential store. The store
//! itself — the file, its lock, migration and lookups — is in axio-core;
//! this holds what talks to the terminal: listing entries, reading a value
//! from stdin without echo, and never printing one in full.

pub use axio_core::auth::{forget, read, save, set_home};

use std::io::{IsTerminal, Write};
use std::path::Path;

pub const USAGE: &str = "Usage: axio auth list
       axio auth set <provider> [apiKey|authToken|baseUrl]   (reads the value from stdin)
       axio auth remove <provider>";

/// `axio auth list | set | remove`. Values are read from stdin (hidden on a
/// terminal) and never printed in full.
pub fn main(args: &[String], home: &Path) -> Result<(), String> {
    let path = home.join("auth.json");
    let all = read(&path);
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["list"] | [] => {
            if all.is_empty() {
                println!("{} has no entries", path.display());
            }
            for (provider, v) in &all {
                if provider == "mcp" {
                    let n = v.as_object().map_or(0, serde_json::Map::len);
                    println!("mcp  {n} signed-in server(s)");
                    continue;
                }
                let fields: Vec<String> = v
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, val)| {
                        let s = val.as_str().unwrap_or("");
                        if k == "baseUrl" {
                            format!("{k} {s}")
                        } else {
                            format!("{k} {}", mask(s))
                        }
                    })
                    .collect();
                println!("{provider}  {}", fields.join(", "));
            }
            Ok(())
        }
        ["set", provider, rest @ ..] => {
            if *provider == "mcp" {
                return Err("use `axio mcp login <name>` for MCP servers".into());
            }
            let field = match rest {
                [] => "apiKey",
                ["apiKey" | "authToken" | "baseUrl"] => rest[0],
                _ => return Err(USAGE.into()),
            };
            let value = read_secret(&format!("{field} for {provider}: "), field != "baseUrl")?;
            if value.is_empty() {
                return Err("nothing entered; nothing changed".into());
            }
            save(&path, provider, field, &value)?;
            println!("saved {provider} {field} to {}", path.display());
            Ok(())
        }
        ["remove", provider] => {
            if !forget(&path, provider)? {
                return Err(format!("{provider} is not in {}", path.display()));
            }
            println!("removed {provider}");
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

/// A saved value shows only its last four characters.
fn mask(v: &str) -> String {
    let tail: String = v
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

/// One line from stdin; on a terminal, typed without echo.
fn read_secret(prompt: &str, hidden: bool) -> Result<String, String> {
    let tty = std::io::stdin().is_terminal();
    // Refuse to read a key if the console cannot hide the input.
    let echo = (tty && hidden)
        .then(WithoutEcho::enter)
        .transpose()
        .map_err(|e| format!("could not turn off terminal echo: {e}"))?;
    if tty {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
    }
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    if echo.is_some() {
        drop(echo);
        eprintln!();
    }
    read.map_err(|e| e.to_string())?;
    Ok(line.trim().to_string())
}

#[cfg(not(windows))]
struct WithoutEcho;

#[cfg(not(windows))]
impl WithoutEcho {
    fn enter() -> std::io::Result<Self> {
        let status = std::process::Command::new("stty").arg("-echo").status()?;
        if status.success() {
            Ok(Self)
        } else {
            Err(std::io::Error::other("stty failed"))
        }
    }
}

#[cfg(not(windows))]
impl Drop for WithoutEcho {
    fn drop(&mut self) {
        let _ = std::process::Command::new("stty").arg("echo").status();
    }
}

#[cfg(windows)]
use console::WithoutEcho;

#[cfg(windows)]
mod console {
    use std::ffi::c_void;
    use std::io;

    type Handle = *mut c_void;
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn GetConsoleMode(console: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(console: Handle, mode: u32) -> i32;
    }

    pub(super) struct WithoutEcho {
        input: Handle,
        mode: u32,
    }

    impl WithoutEcho {
        pub(super) fn enter() -> io::Result<Self> {
            let mut mode = 0;
            // SAFETY: The mode pointer is valid and the borrowed console handle
            // stays open throughout the command.
            unsafe {
                let input = GetStdHandle(STD_INPUT_HANDLE);
                if GetConsoleMode(input, &mut mode) == 0
                    || SetConsoleMode(input, mode & !ENABLE_ECHO_INPUT) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self { input, mode })
            }
        }
    }

    impl Drop for WithoutEcho {
        fn drop(&mut self) {
            // SAFETY: This is the still-open input handle and its original mode.
            unsafe { SetConsoleMode(self.input, self.mode) };
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_value_shows_only_its_last_four_characters() {
        assert_eq!(super::mask("sk-1234567890"), "…7890");
        assert_eq!(super::mask("k"), "…k");
    }
}

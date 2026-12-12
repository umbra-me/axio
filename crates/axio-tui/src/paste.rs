//! A clipboard image as an `@` mention. The platform's own tool reads the
//! image; nothing here is a new dependency.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const NONE: &str = "no image on the clipboard";
const SAVE: &str = "could not save the image";
// PowerShell can take seconds to start.
const WAIT: Duration = Duration::from_secs(5);

struct Tool {
    program: &'static str,
    args: &'static [&'static str],
}

#[cfg(windows)]
const POWERSHELL: &str = "$i=Get-Clipboard -Format Image;if($null -eq $i){exit 1};$m=New-Object IO.MemoryStream;$i.Save($m,[Drawing.Imaging.ImageFormat]::Png);[Console]::OpenStandardOutput().Write($m.ToArray(),0,$m.Length)";

/// `/paste`, with or without trailing words. Nothing else.
pub fn command(line: &str) -> bool {
    line.split_whitespace().next() == Some("/paste")
}

fn host_tools() -> &'static [Tool] {
    #[cfg(target_os = "macos")]
    const TOOLS: &[Tool] = &[Tool {
        program: "osascript",
        args: &["-e", "the clipboard as «class PNGf»"],
    }];
    #[cfg(all(unix, not(target_os = "macos")))]
    const TOOLS: &[Tool] = &[
        Tool {
            program: "wl-paste",
            args: &["--type", "image/png"],
        },
        Tool {
            program: "xclip",
            args: &["-selection", "clipboard", "-t", "image/png", "-o"],
        },
    ];
    #[cfg(windows)]
    const TOOLS: &[Tool] = &[Tool {
        program: "powershell",
        args: &["-NoProfile", "-Sta", "-Command", POWERSHELL],
    }];
    #[cfg(not(any(unix, windows)))]
    const TOOLS: &[Tool] = &[];
    TOOLS
}

type ToolRun<'a> = &'a mut dyn FnMut(&str, &[&str]) -> Option<Vec<u8>>;

/// Reads a PNG from the first tool whose output is one.
fn read_tools(tools: &[Tool], run: ToolRun<'_>) -> Result<Vec<u8>, &'static str> {
    for tool in tools {
        if let Some(png) = run(tool.program, tool.args).and_then(|bytes| decode(&bytes)) {
            return Ok(png);
        }
    }
    Err(NONE)
}

/// Saves `png` in the session directory's `pastes` folder and returns its
/// path, which the editor takes as a dropped image.
fn save(dir: &Path, png: &[u8]) -> Result<String, &'static str> {
    crate::private::dir(dir).map_err(|_| SAVE)?;
    let folder = dir.join("pastes");
    crate::private::dir(&folder).map_err(|_| SAVE)?;
    let path = folder.join(paste_name());
    crate::private::write(&path, png).map_err(|_| SAVE)?;
    Ok(path.display().to_string())
}

/// Reads the clipboard and stores the image under the session directory.
pub fn from_clipboard(dir: &Path) -> Result<String, &'static str> {
    save(
        dir,
        &read_tools(host_tools(), &mut |p, a| run_for(p, a, WAIT))?,
    )
}

fn run_for(program: &str, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let Ok(buf) = rx.recv_timeout(limit) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    (child.wait().ok()?.success() && !buf.is_empty()).then_some(buf)
}

fn paste_name() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{}-{ms}-{n}.png", std::process::id())
}

fn decode(raw: &[u8]) -> Option<Vec<u8>> {
    // The PNG signature itself ends in a newline, so only a text dump is trimmed.
    let bytes = raw.trim_ascii_start();
    if bytes.starts_with(b"\x89PNG") {
        return Some(bytes.to_vec());
    }
    let text = std::str::from_utf8(bytes.trim_ascii_end()).ok()?;
    let hex = text.split_once("PNGf")?.1;
    let end = hex
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(hex.len());
    decode_hex(&hex[..end])
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.len() < 16 || !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().as_chunks::<2>().0 {
        out.push(nibble(pair[0])? << 4 | nibble(pair[1])?);
    }
    out.starts_with(b"\x89PNG").then_some(out)
}

fn nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_command_parses() {
        assert!(command("/paste"));
        assert!(command("  /paste  "));
        assert!(command("/paste now"));
        assert!(!command("/pastes"));
        assert!(!command("/paste-image"));
        assert!(!command("paste"));
        assert!(!command(""));
        assert!(!command("/Paste"));
    }

    #[test]
    fn fallback_tries_the_next_tool_when_the_first_is_missing() {
        let png = b"\x89PNG\r\n\x1a\n".to_vec();
        let tools = [
            Tool {
                program: "wl-paste",
                args: &["--type", "image/png"],
            },
            Tool {
                program: "xclip",
                args: &["-selection", "clipboard", "-t", "image/png", "-o"],
            },
        ];
        let mut calls = Vec::new();
        let got = read_tools(&tools, &mut |program, args| {
            calls.push((program.to_string(), args.len()));
            (program == "xclip").then(|| png.clone())
        })
        .unwrap();
        assert_eq!(got, png);
        assert_eq!(
            calls,
            [("wl-paste".to_string(), 2), ("xclip".to_string(), 5)]
        );
    }

    #[test]
    fn a_bad_reply_falls_through_and_no_image_is_a_notice() {
        let png = b"\x89PNG\r\n\x1a\nx".to_vec();
        let tools = [
            Tool {
                program: "wl-paste",
                args: &[],
            },
            Tool {
                program: "xclip",
                args: &[],
            },
        ];
        let got = read_tools(&tools, &mut |program, _| {
            if program == "wl-paste" {
                Some(b"nope".to_vec())
            } else {
                Some(png.clone())
            }
        })
        .unwrap();
        assert_eq!(got, png);
        let err = read_tools(&tools[..1], &mut |_, _| None).unwrap_err();
        assert_eq!(err, NONE);
        let err = read_tools(&tools[..1], &mut |_, _| Some(b"not an image".to_vec())).unwrap_err();
        assert_eq!(err, NONE);
    }

    #[test]
    fn osascript_pngf_parses_as_png_bytes() {
        let text = "«data PNGf89504E470D0A1A0A»\n";
        let tools = [Tool {
            program: "osascript",
            args: &["-e", "the clipboard as «class PNGf»"],
        }];
        let mut saw = false;
        let got = read_tools(&tools, &mut |program, args| {
            saw = program == "osascript" && args == ["-e", "the clipboard as «class PNGf»"];
            Some(text.as_bytes().to_vec())
        })
        .unwrap();
        assert!(saw);
        assert_eq!(got, b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn a_pasted_image_is_a_private_file_dropped_as_a_mention() {
        let dir = std::env::temp_dir().join(format!("axio-paste-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let png = b"\x89PNG\r\n\x1a\nrest";
        let path = save(&dir, png).unwrap();
        let file = std::fs::read_dir(dir.join("pastes"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(path, file.display().to_string());
        assert_eq!(std::fs::read(&file).unwrap(), png);
        assert!(file.extension().is_some_and(|ext| ext == "png"));
        let mut e = crate::editor::Editor::default();
        e.handle(crate::term::Key::Paste(path.clone()));
        assert_eq!(
            e.text(),
            format!("{} ", crate::context::mention(&path)),
            "the same mention as a dropped image"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join("pastes")), 0o700);
            assert_eq!(mode(&file), 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_clipboard_tool_is_skipped() {
        assert!(run_for("axio-no-such-paste-tool", &[], WAIT).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_tool_returns_its_stdout() {
        let out = run_for("/bin/echo", &["hi"], Duration::from_secs(2)).unwrap();
        assert_eq!(out, b"hi\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_clipboard_tool_is_stopped_at_the_timeout() {
        let started = std::time::Instant::now();
        assert!(run_for("sleep", &["30"], Duration::from_millis(200)).is_none());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_paste_command_is_wl_paste_then_xclip() {
        let tools = host_tools();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].program, "wl-paste");
        assert_eq!(tools[0].args, &["--type", "image/png"][..]);
        assert_eq!(tools[1].program, "xclip");
        assert_eq!(
            tools[1].args,
            &["-selection", "clipboard", "-t", "image/png", "-o"][..]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_paste_command_is_osascript_pngf() {
        let tools = host_tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].program, "osascript");
        assert_eq!(tools[0].args, &["-e", "the clipboard as «class PNGf»"][..]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_paste_command_is_powershell_get_clipboard() {
        let tools = host_tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].program, "powershell");
        assert!(
            tools[0]
                .args
                .iter()
                .any(|arg| arg.contains("Get-Clipboard") && arg.contains("-Format Image"))
        );
    }
}

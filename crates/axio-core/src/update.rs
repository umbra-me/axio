//! `axio update`'s core: comparing versions, checking the release's
//! SHA-256 and replacing the binary. The command itself — `current_exe()`,
//! `--check`, the messages and the exit code — lives in the binary crate.

use std::io::Read;
use std::path::Path;

const LATEST: &str = "https://api.github.com/repos/axio-sh/axio/releases/latest";
/// Larger than any build; stops a bad server from filling memory.
const MAX_BYTES: u64 = 256 << 20;

/// This platform's asset name in a release; see .github/workflows/release.yml.
pub fn asset() -> Option<&'static str> {
    Some(match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => "axio-aarch64-apple-darwin",
        ("x86_64", "macos") => "axio-x86_64-apple-darwin",
        ("x86_64", "linux") => "axio-x86_64-unknown-linux-musl",
        ("aarch64", "linux") => "axio-aarch64-unknown-linux-musl",
        ("x86_64", "windows") => "axio-x86_64-pc-windows-msvc.exe",
        _ => return None,
    })
}

/// `1.2.3` or `v1.2.3-beta.1` as numbers plus whether it is a prerelease.
fn version(s: &str) -> Option<((u64, u64, u64), bool)> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let (core, pre) = match s.split_once('-') {
        Some((c, _)) => (c, true),
        None => (s, false),
    };
    let mut n = core.split('.').map(|p| p.parse::<u64>().ok());
    let v = (n.next()??, n.next()??, n.next()??);
    n.next().is_none().then_some((v, pre))
}

/// Whether `latest` is a later release than `current`.
fn newer(latest: &str, current: &str) -> bool {
    match (version(latest), version(current)) {
        (Some((l, lp)), Some((c, cp))) => l > c || (l == c && cp && !lp),
        _ => false,
    }
}

fn get(url: &str) -> Result<Vec<u8>, String> {
    // GitHub serves release files through a redirect to another host, so
    // this client follows redirects; it sends no credentials.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .https_only(crate::provider::env("AXIO_UPDATE_URL").is_none())
        .build()
        .into();
    let resp = agent
        .get(url)
        .header("user-agent", concat!("axio/", env!("CARGO_PKG_VERSION")))
        .header("accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Err(format!(
            "{url}: no published release found (none yet, or the repository is private)"
        ));
    }
    if !(200..300).contains(&status) {
        return Err(format!("{url}: HTTP {status}"));
    }
    let mut body = Vec::new();
    resp.into_body()
        .into_reader()
        .take(MAX_BYTES)
        .read_to_end(&mut body)
        .map_err(|e| format!("{url}: {e}"))?;
    Ok(body)
}

/// What [`update`] found or did; the command turns each into its message.
pub enum Outcome {
    /// The newest release is already installed; `latest` names it.
    UpToDate { latest: String },
    /// A newer release exists; `--check` reports it without installing.
    Available { latest: String },
    /// The newer release was installed, over the canonical `exe`.
    Updated { latest: String },
}

/// The body of `axio update`: `started` is the path the process was started
/// by and `exe` its canonical path, so both the link and the real file take
/// part in the packaged-binary check. `current` is the running version.
pub fn update(started: &Path, exe: &Path, current: &str, check: bool) -> Result<Outcome, String> {
    // Left behind by the last update on Windows, where a running binary can
    // be renamed but not deleted.
    let _ = std::fs::remove_file(old_path(exe));
    let custom = crate::provider::env("AXIO_UPDATE_URL");
    let release: serde_json::Value =
        serde_json::from_slice(&get(custom.as_deref().unwrap_or(LATEST))?)
            .map_err(|e| format!("release: {e}"))?;
    let tag = release["tag_name"].as_str().ok_or("release: no tag_name")?;
    if tag.contains("-dev") {
        return Err(format!("release: refusing development build {tag}"));
    }
    let latest = tag.strip_prefix('v').unwrap_or(tag);
    if !newer(latest, current) {
        return Ok(Outcome::UpToDate {
            latest: latest.into(),
        });
    }
    if check {
        return Ok(Outcome::Available {
            latest: latest.into(),
        });
    }
    // An app, or Homebrew's folder, may be in the path axio was started by
    // or in the one that leads to: a link on the way hides it from one.
    if let Some(why) = kept_by(started).or_else(|| kept_by(exe)) {
        return Err(format!(
            "axio {latest} is available (this is {current}), but {why}"
        ));
    }
    let name = asset().ok_or("no release binary is built for this platform")?;
    let url_of = |n: &str| -> Result<String, String> {
        let url = release["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["name"] == n)
            .and_then(|a| a["browser_download_url"].as_str())
            .ok_or(format!("release {tag} has no {n}"))?;
        if custom.is_none() && !url.starts_with("https://") {
            return Err(format!("refusing a download that is not https: {url}"));
        }
        Ok(url.to_string())
    };
    let sums = String::from_utf8_lossy(&get(&url_of("SHA256SUMS")?)?).to_string();
    let want = sums
        .lines()
        .filter_map(|l| l.split_once(char::is_whitespace))
        .find(|(_, file)| file.trim().trim_start_matches('*') == name)
        .map(|(sum, _)| sum.to_lowercase())
        .ok_or(format!("SHA256SUMS for {tag} does not list {name}"))?;
    let binary = get(&url_of(name)?)?;
    let got = crate::crypto::hex(&crate::crypto::sha256(&binary));
    if got != want {
        return Err(format!(
            "the downloaded {name} does not match its SHA-256 in SHA256SUMS; nothing was changed"
        ));
    }
    replace(exe, &binary)?;
    Ok(Outcome::Updated {
        latest: latest.into(),
    })
}

/// Why this binary is not replaced where it is, when something else keeps
/// it: a package manager would not know, and an app's seal would break.
fn kept_by(exe: &Path) -> Option<String> {
    kept_on(exe, cfg!(target_os = "macos"), cfg!(unix))
}

/// [`kept_by`] for a platform: `mac` where apps are, and where file names
/// do not tell `.app` from `.APP`; `brew` where Homebrew is, which is macOS
/// and Linux. Elsewhere those names are only folders.
fn kept_on(exe: &Path, mac: bool, brew: bool) -> Option<String> {
    let names: Vec<_> = exe
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    let ends = |name: &str, end: &str| match name.len().checked_sub(end.len()) {
        Some(at) if mac => name.as_bytes()[at..].eq_ignore_ascii_case(end.as_bytes()),
        _ => name.ends_with(end),
    };
    // Homebrew keeps each version in `<prefix>/Cellar/<formula>/<version>/`.
    let cellar = names
        .iter()
        .position(|n| n.len() == "Cellar".len() && ends(n, "Cellar"));
    if brew && cellar.is_some_and(|at| names.len() > at + 3) {
        return Some("Homebrew keeps this copy: run `brew upgrade axio`".into());
    }
    // A macOS app is signed with everything in it.
    if !mac {
        return None;
    }
    let folders = &names[..names.len().saturating_sub(1)];
    // A folder called just `.app` has no name, and is not one.
    let app = folders
        .iter()
        .rev()
        .find(|n| n.len() > ".app".len() && ends(n, ".app"))?;
    Some(format!(
        "this copy is part of {app} and is updated with it; \
         for a terminal, install axio's own: curl -fsSL https://axio.sh/install | sh"
    ))
}

fn old_path(exe: &Path) -> std::path::PathBuf {
    exe.with_extension("old")
}

/// Writes the new binary beside the old one and renames it into place, so
/// the path is never half-written.
fn replace(exe: &Path, binary: &[u8]) -> Result<(), String> {
    let dir = exe.parent().ok_or("this binary has no folder")?;
    let tmp = dir.join(format!(".axio-update-{}", std::process::id()));
    let result = (|| -> Result<(), String> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o755);
        let mut f = options
            .open(&tmp)
            .map_err(|e| format!("cannot write in {}: {e}", dir.display()))?;
        std::io::Write::write_all(&mut f, binary).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        if cfg!(windows) {
            let old = old_path(exe);
            std::fs::rename(exe, &old).map_err(|e| format!("{}: {e}", exe.display()))?;
            if let Err(e) = std::fs::rename(&tmp, exe) {
                let _ = std::fs::rename(&old, exe);
                return Err(format!("{}: {e}", exe.display()));
            }
            Ok(())
        } else {
            std::fs::rename(&tmp, exe).map_err(|e| format!("{}: {e}", exe.display()))
        }
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number_and_prerelease() {
        assert!(newer("0.1.1", "0.1.0"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("0.2.0", "0.2.0-beta.1"));
        assert!(!newer("0.2.0-beta.1", "0.2.0"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.0.9", "0.1.0"));
        assert!(!newer("nonsense", "0.1.0"));
        assert!(!newer("1.2", "0.1.0"));
    }

    #[test]
    fn an_axio_that_something_else_keeps_is_not_replaced_in_place() {
        // `current_exe` is resolved as well, so Homebrew's link in `bin`
        // arrives here as the file in its Cellar.
        let brewed = [
            "/opt/homebrew/Cellar/axio/0.11.0/bin/axio",
            "/usr/local/Cellar/axio/0.11.0/bin/axio",
            "/home/linuxbrew/.linuxbrew/Cellar/axio/0.11.0/bin/axio",
        ];
        let apps = [
            (
                "/Applications/Axio.app/Contents/Resources/bin/axio",
                "part of Axio.app",
            ),
            (
                "/Users/dev/Downloads/Axio 2.app/Contents/Resources/bin/axio",
                "part of Axio 2.app",
            ),
        ];
        // Names that macOS reads as the same, and no other system does.
        let loud = [
            (
                "/Applications/Axio.APP/Contents/Resources/bin/axio",
                "part of Axio.APP",
            ),
            (
                "/opt/homebrew/cellar/axio/0.11.0/bin/axio",
                "brew upgrade axio",
            ),
        ];
        let plain = [
            "/Users/dev/.local/bin/axio",
            "/Users/dev/.cargo/bin/axio",
            "/usr/local/bin/axio",
            "/Users/dev/apps/axio",
            "/Users/dev/Cellar-notes/axio",
            "/Users/dev/my.apps/axio",
            "/Users/dev/.app/axio.app",
        ];
        let on = |path: &str, mac, brew| kept_on(Path::new(path), mac, brew);

        // macOS: apps and Homebrew, in any case.
        for path in brewed {
            assert!(on(path, true, true).unwrap().contains("brew upgrade axio"));
        }
        for (path, says) in apps.into_iter().chain(loud) {
            let why = on(path, true, true).unwrap_or_else(|| panic!("{path} is kept"));
            assert!(why.contains(says), "{path}: {why}");
        }
        // The app's axio is not the one for a terminal: say how to get that.
        assert!(
            on(apps[0].0, true, true)
                .unwrap()
                .contains("https://axio.sh/install")
        );
        // Linux: Homebrew by its exact name, and no apps.
        for path in brewed {
            assert!(on(path, false, true).is_some(), "{path}");
        }
        for (path, _) in apps.into_iter().chain(loud) {
            assert_eq!(on(path, false, true), None, "{path}");
        }
        // Windows: neither.
        for path in brewed.into_iter().chain(apps.map(|(path, _)| path)) {
            assert_eq!(on(path, false, false), None, "{path}");
        }
        for path in plain {
            assert_eq!(on(path, true, true), None, "{path}");
            assert_eq!(on(path, false, true), None, "{path}");
        }
        // This build's own rule is one of those three.
        assert_eq!(
            kept_by(Path::new(brewed[0])),
            on(brewed[0], cfg!(target_os = "macos"), cfg!(unix))
        );
    }

    #[test]
    fn this_platform_has_a_release_binary() {
        assert!(asset().is_some());
    }
}

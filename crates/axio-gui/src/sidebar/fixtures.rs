//! Saved sessions written for tests into a folder that goes when the test
//! ends, pass or fail.

use axio_core::message::{Block, Message};
use axio_core::session;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// An axio home of its own, removed on drop.
pub struct Home(pub PathBuf);

impl Home {
    pub fn new(name: &str) -> Home {
        let path =
            std::env::temp_dir().join(format!("axio-gui-sidebar-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Home(path)
    }

    /// Writes session `name` as having run in `cwd` (`None` leaves the
    /// header out), with `prompts` each answered, last used `age` ago.
    pub fn session(&self, cwd: &str, name: &str, prompts: &[&str], age: Duration) -> PathBuf {
        let dir = session::dir_for(&self.0, Path::new(cwd));
        self.write(&dir, Some(cwd), name, prompts, age)
    }

    pub fn write(
        &self,
        dir: &Path,
        cwd: Option<&str>,
        name: &str,
        prompts: &[&str],
        age: Duration,
    ) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let mut lines = Vec::new();
        if let Some(cwd) = cwd {
            lines.push(json!({"type": "session", "version": 1, "cwd": cwd, "created_ms": 0}));
        }
        let text = |text: &str| vec![Block::Text { text: text.into() }];
        for prompt in prompts {
            for message in [
                Message::User {
                    content: text(prompt),
                },
                Message::Assistant {
                    content: text("Done."),
                },
            ] {
                lines.push(json!({"type": "message", "message": message}));
            }
        }
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let path = dir.join(format!("{name}.jsonl"));
        std::fs::write(&path, body).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
        path
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

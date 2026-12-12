//! Typed attachments, checked against the project root. A file small
//! enough is sent inline; a larger one becomes a reference to its path in
//! the workspace, which the person can review and the agent can read. A
//! path outside the root, by name or through a symlink, is refused.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Image,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attachment {
    /// Read and sent with the prompt.
    Inline {
        path: String,
        kind: Kind,
        bytes: u64,
    },
    /// Past the inline cap: the prompt names the path instead.
    Reference {
        path: String,
        kind: Kind,
        bytes: u64,
    },
    Folder {
        path: String,
    },
}

impl Attachment {
    /// Its path from the project root, with `/` between parts.
    pub fn path(&self) -> &str {
        match self {
            Self::Inline { path, .. } | Self::Reference { path, .. } | Self::Folder { path } => {
                path
            }
        }
    }

    pub fn inline_bytes(&self) -> u64 {
        match self {
            Self::Inline { bytes, .. } => *bytes,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub text: u64,
    pub image: u64,
    /// Whether the agent takes images at all.
    pub images: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            text: 256 * 1024,
            image: 5 * 1024 * 1024,
            images: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Missing,
    Outside,
    /// Inside by name, but a symlink leads out of the project.
    Escapes,
    Unsupported(&'static str),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "it no longer exists",
            Self::Outside => "it is outside this project",
            Self::Escapes => "it is a link that leads outside this project",
            Self::Unsupported(why) => why,
        })
    }
}

const IMAGES: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];
const SNIFF: usize = 8 * 1024;

/// Checks `path` (relative to `root`, or absolute) and types it.
pub fn attach(root: &Path, path: &Path, limits: &Limits) -> Result<Attachment, Refusal> {
    let named = lexical(&root.join(path));
    if !named.starts_with(lexical(root)) {
        return Err(Refusal::Outside);
    }
    let real_root = fs::canonicalize(root).map_err(|_| Refusal::Missing)?;
    let real = fs::canonicalize(&named).map_err(|_| Refusal::Missing)?;
    let Ok(inside) = real.strip_prefix(&real_root) else {
        return Err(Refusal::Escapes);
    };
    let rel = inside
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    let meta = fs::metadata(&real).map_err(|_| Refusal::Missing)?;
    if meta.is_dir() {
        return Ok(Attachment::Folder { path: rel });
    }
    if !meta.is_file() {
        return Err(Refusal::Unsupported("it is not a file or a folder"));
    }
    let image = real
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| IMAGES.contains(&ext.to_ascii_lowercase().as_str()));
    let (kind, cap) = if image {
        if !limits.images {
            return Err(Refusal::Unsupported("this agent does not take images"));
        }
        (Kind::Image, limits.image)
    } else {
        if !reads_as_text(&real) {
            return Err(Refusal::Unsupported(
                "it is a binary file; attach text, images or folders",
            ));
        }
        (Kind::Text, limits.text)
    };
    let bytes = meta.len();
    Ok(if bytes > cap {
        Attachment::Reference {
            path: rel,
            kind,
            bytes,
        }
    } else {
        Attachment::Inline {
            path: rel,
            kind,
            bytes,
        }
    })
}

/// UTF-8 with no NUL in its first bytes. A character cut at the end of
/// the sample still counts.
fn reads_as_text(path: &Path) -> bool {
    let mut head = Vec::with_capacity(SNIFF);
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    if file.take(SNIFF as u64).read_to_end(&mut head).is_err() || head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(&head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

/// `path` with `.` and `..` resolved by name alone, following no links.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A folder under the system temp folder, removed when dropped.
    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("axio-composer-{name}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub(crate) fn file(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn project() -> (Scratch, PathBuf) {
        let scratch = Scratch::new("attach");
        let root = scratch.0.join("project");
        fs::create_dir_all(&root).unwrap();
        (scratch, root)
    }

    #[test]
    fn small_files_go_inline_and_folders_by_reference() {
        let (scratch, root) = project();
        scratch.file("project/src/main.rs", b"fn main() {}\n");
        scratch.file("project/shot.png", &[0x89, b'P', b'N', b'G', 0, 0, 1]);
        let limits = Limits::default();
        assert_eq!(
            attach(&root, Path::new("src/main.rs"), &limits),
            Ok(Attachment::Inline {
                path: "src/main.rs".into(),
                kind: Kind::Text,
                bytes: 13
            })
        );
        assert_eq!(
            attach(&root, &root.join("shot.png"), &limits),
            Ok(Attachment::Inline {
                path: "shot.png".into(),
                kind: Kind::Image,
                bytes: 7
            })
        );
        assert_eq!(
            attach(&root, Path::new("src"), &limits),
            Ok(Attachment::Folder { path: "src".into() })
        );
    }

    #[test]
    fn an_oversized_file_becomes_a_workspace_reference() {
        let (scratch, root) = project();
        scratch.file("project/logs/big.log", &vec![b'x'; 300 * 1024]);
        scratch.file("project/huge.jpg", &[1u8; 64]);
        let limits = Limits {
            text: 256 * 1024,
            image: 32,
            images: true,
        };
        assert_eq!(
            attach(&root, Path::new("logs/big.log"), &limits),
            Ok(Attachment::Reference {
                path: "logs/big.log".into(),
                kind: Kind::Text,
                bytes: 300 * 1024
            })
        );
        assert_eq!(
            attach(&root, Path::new("huge.jpg"), &limits),
            Ok(Attachment::Reference {
                path: "huge.jpg".into(),
                kind: Kind::Image,
                bytes: 64
            })
        );
    }

    #[test]
    fn paths_outside_the_project_are_refused() {
        let (scratch, root) = project();
        let secret = scratch.file("secret.txt", b"no");
        let limits = Limits::default();
        assert_eq!(attach(&root, &secret, &limits), Err(Refusal::Outside));
        assert_eq!(
            attach(&root, Path::new("../secret.txt"), &limits),
            Err(Refusal::Outside)
        );
        assert_eq!(
            attach(&root, Path::new("src/../../secret.txt"), &limits),
            Err(Refusal::Outside)
        );
        assert_eq!(
            attach(&root, Path::new("gone.txt"), &limits),
            Err(Refusal::Missing)
        );
        assert_eq!(Refusal::Outside.to_string(), "it is outside this project");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_project_is_refused() {
        use std::os::unix::fs::symlink;
        let (scratch, root) = project();
        let secret = scratch.file("secret.txt", b"no");
        scratch.file("project/real.txt", b"yes");
        symlink(&secret, root.join("link.txt")).unwrap();
        symlink(scratch.0.as_path(), root.join("up")).unwrap();
        symlink(root.join("real.txt"), root.join("inside.txt")).unwrap();
        let limits = Limits::default();
        assert_eq!(
            attach(&root, Path::new("link.txt"), &limits),
            Err(Refusal::Escapes)
        );
        assert_eq!(
            attach(&root, Path::new("up/secret.txt"), &limits),
            Err(Refusal::Escapes)
        );
        assert_eq!(
            attach(&root, Path::new("up"), &limits),
            Err(Refusal::Escapes)
        );
        // A link that stays inside is fine, named by where it leads.
        assert_eq!(
            attach(&root, Path::new("inside.txt"), &limits)
                .unwrap()
                .path(),
            "real.txt"
        );
    }

    #[test]
    fn unsupported_types_say_why() {
        let (scratch, root) = project();
        scratch.file("project/app.bin", &[0x7f, b'E', b'L', b'F', 0, 1, 2]);
        scratch.file("project/latin1.txt", &[b'c', b'a', b'f', 0xe9, b'\n']);
        scratch.file("project/pic.png", b"png");
        let limits = Limits::default();
        let binary = attach(&root, Path::new("app.bin"), &limits).unwrap_err();
        assert!(matches!(binary, Refusal::Unsupported(_)));
        assert!(binary.to_string().contains("binary"), "{binary}");
        assert!(matches!(
            attach(&root, Path::new("latin1.txt"), &limits),
            Err(Refusal::Unsupported(_))
        ));
        let no_images = Limits {
            images: false,
            ..limits
        };
        let image = attach(&root, Path::new("pic.png"), &no_images).unwrap_err();
        assert!(image.to_string().contains("image"), "{image}");
    }

    #[test]
    fn utf8_cut_at_the_sniff_edge_is_still_text() {
        let (scratch, root) = project();
        let mut bytes = vec![b'a'; SNIFF - 1];
        bytes.extend("é and more".as_bytes());
        scratch.file("project/edge.txt", &bytes);
        assert!(matches!(
            attach(&root, Path::new("edge.txt"), &Limits::default()),
            Ok(Attachment::Inline {
                kind: Kind::Text,
                ..
            })
        ));
    }
}

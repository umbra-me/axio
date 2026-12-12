//! Optional durable dispatch for Axio.
//!
//! The adversary is the agent's own tools. Arbitrary same-user code is out
//! of scope. Core's protected path blocks Write and Edit. Bash deny rules
//! are best effort. The full profile's OS sandbox provides the Bash
//! boundary when available. The approval generation, file identity and
//! modification time cause rewritten jobs to pause. Real unattended
//! firing stays gated off pending owner approval.

#[cfg(not(any(
    all(
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64"),
        target_pointer_width = "64"
    ),
    all(
        target_os = "windows",
        any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
    )
)))]
compile_error!(
    "axio-dispatch supports 64-bit x86 and Arm on Linux and macOS, and x86, x86-64 and Arm64 on Windows"
);

mod identity;
pub mod store;

fn epoch_ms(time: std::time::SystemTime) -> i64 {
    use std::time::UNIX_EPOCH;
    match time.duration_since(UNIX_EPOCH) {
        Ok(span) => i64::try_from(span.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
mod fixture {
    use std::path::PathBuf;

    pub struct Home(pub PathBuf);

    impl Home {
        pub fn new() -> Self {
            let nonce = axio_core::crypto::base64url(&axio_core::crypto::random(12).unwrap());
            let path = std::env::temp_dir().join(format!("axio-dispatch-{nonce}"));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

pub mod run;

fn new_id() -> std::io::Result<String> {
    axio_core::crypto::random(16)
        .map(|random| axio_core::crypto::base64url(&random))
        .map_err(std::io::Error::other)
}

pub mod time;

pub mod job;
pub mod tick;

fn sha256(value: &impl serde::Serialize) -> std::io::Result<String> {
    Ok(digest_bytes(&serde_json::to_vec(value)?))
}

fn digest_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in axio_core::crypto::sha256(bytes) {
        write!(&mut hex, "{byte:02x}").expect("writing to a string");
    }
    hex
}

pub mod cli;
mod timer;

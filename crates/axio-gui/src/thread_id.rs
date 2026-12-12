/// Session file stems use a millisecond timestamp and a process ID. The
/// ASCII alphabet also accommodates named IDs passed through the GUI.
pub(crate) fn is_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

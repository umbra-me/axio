use axio_core::crypto::base64;
use axio_core::message::Message;
use std::io::{self, IsTerminal};

#[cold]
pub fn copy(messages: &[Message], target: &str) -> String {
    if !io::stdout().is_terminal() || std::env::var_os("TERM").is_some_and(|term| term == "dumb") {
        return "terminal does not support OSC 52".into();
    }
    let text = match selection(messages, target) {
        Ok(text) => text,
        Err(note) => return note.into(),
    };
    // Three bytes become four base64 characters. Keep the encoded payload
    // under 100 KB and keep the final UTF-8 character whole.
    let end = text.floor_char_boundary(75_000);
    let copied = &text[..end];
    let encoded = base64(copied.as_bytes());
    let osc = osc_parts(&encoded, std::env::var_os("TMUX").is_some());
    if crate::term::write_stdout(&osc).is_err() {
        return "clipboard write failed".into();
    }
    let count = copied.chars().count();
    let truncated = end < text.len();
    let suffix = if truncated {
        " (truncated to fit OSC 52)"
    } else {
        ""
    };
    format!("copied {count} characters{suffix}")
}

fn selection(messages: &[Message], target: &str) -> Result<String, &'static str> {
    let code = target == "code";
    let mut index = if target.is_empty() || code {
        0
    } else {
        target
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or("usage: /copy [N|code]")?
    };
    for message in messages.iter().rev() {
        let Some(reply) = crate::ui::assistant_text(message) else {
            continue;
        };
        let reply = crate::term::clean(&reply);
        if code {
            if let Some(block) = last_fence(&reply) {
                return Ok(block.into());
            }
        } else if !reply.trim().is_empty() {
            if index == 0 {
                return Ok(reply);
            }
            index -= 1;
        }
    }
    Err(if code {
        "no fenced code block to copy"
    } else {
        "no matching assistant reply to copy"
    })
}

#[cold]
fn last_fence(text: &str) -> Option<&str> {
    let mut open = None;
    let mut last = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let bytes = line.as_bytes();
        let mut indent = 0;
        while bytes.get(indent) == Some(&b' ') && indent < 4 {
            indent += 1;
        }
        let fence = &bytes[indent..];
        if indent == 4 {
            continue;
        }
        let Some(marker @ (b'`' | b'~')) = fence.first().copied() else {
            continue;
        };
        let width = fence.iter().take_while(|&&b| b == marker).count();
        match open {
            Some((body, kind, min))
                if marker == kind
                    && width >= min
                    && fence[width..].iter().all(u8::is_ascii_whitespace) =>
            {
                let block = &text[body..start];
                last = Some(block.strip_suffix('\n').unwrap_or(block));
                open = None;
            }
            None if width >= 3 && (marker == b'~' || !fence[width..].contains(&b'`')) => {
                open = Some((offset, marker, width));
            }
            _ => {}
        }
    }
    last
}

fn osc_parts(encoded: &str, tmux: bool) -> [&str; 3] {
    if tmux {
        ["\x1bPtmux;\x1b\x1b]52;c;", encoded, "\x07\x1b\\"]
    } else {
        ["\x1b]52;c;", encoded, "\x07"]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axio_core::message::Block;

    #[test]
    fn copies_only_assistant_text_and_checks_the_target() {
        let replies = [
            Message::Assistant {
                content: vec![Block::Text {
                    text: "old\n\n  ~~~sh\n\tprintf ok\n  ~~~  ".into(),
                }],
            },
            Message::Assistant {
                content: vec![Block::Text {
                    text: "new \x1b[31mreply\x1b[0m\x1b]52;c;b2xk\x07".into(),
                }],
            },
            Message::Assistant { content: vec![] },
            Message::user_text("user"),
        ];
        assert_eq!(selection(&replies, ""), Ok("new reply".into()));
        assert_eq!(
            selection(&replies, "2").unwrap().lines().next(),
            Some("old")
        );
        assert_eq!(selection(&replies, "code"), Ok("\tprintf ok".into()));
        assert!(selection(&replies, "0").is_err());
        assert!(selection(&replies, "3").is_err());
        assert!(selection(&[], "").is_err());
    }

    #[test]
    fn emits_a_plain_osc_with_the_encoded_payload() {
        let encoded = base64("é\n".as_bytes());
        assert_eq!(osc_parts(&encoded, false).concat(), "\x1b]52;c;w6kK\x07");
    }
}

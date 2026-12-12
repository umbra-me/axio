use axio_protocol::{
    Frame, FrameError, MAX_FRAME, PairCode, PermissionOutcome, Question, Unanswered, Update,
    decode, encode, method, read_line,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Cursor, Read};

#[test]
fn golden_transcripts_round_trip_byte_for_byte() {
    for fixture in [
        include_str!("../fixtures/initialize.jsonl"),
        include_str!("../fixtures/sessions.jsonl"),
        include_str!("../fixtures/pairing.jsonl"),
        include_str!("../fixtures/sequenced-update.jsonl"),
    ] {
        let mut reader = Cursor::new(fixture);
        let mut line = Vec::new();
        let mut encoded = Vec::new();
        let mut methods = BTreeMap::new();
        while read_line(&mut reader, &mut line).unwrap() {
            let frame = decode(&line).unwrap();
            match &frame {
                Frame::Request {
                    id, method, params, ..
                } => {
                    check_payload(method, params, false);
                    methods.insert(*id, method.clone());
                }
                Frame::Notification {
                    method,
                    params,
                    extra,
                } if method == axio_protocol::method::UPDATE => {
                    let update =
                        axio_protocol::SessionUpdate::from_parts(params.clone(), extra.clone())
                            .unwrap();
                    assert_eq!(update.into_frame().unwrap(), frame);
                }
                Frame::Notification { method, params, .. } => check_payload(method, params, false),
                Frame::Response { id, result, .. } => check_payload(&methods[id], result, true),
                Frame::Error { .. } => {}
            }
            encode(&mut encoded, &frame).unwrap();
        }
        assert_eq!(encoded, fixture.as_bytes());
    }
}

fn check_payload(method: &str, payload: &Value, response: bool) {
    use axio_protocol::*;
    fn check<T: serde::de::DeserializeOwned + serde::Serialize>(payload: &Value) {
        let value: T = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(&serde_json::to_value(value).unwrap(), payload);
    }
    match (method, response) {
        (method::INITIALIZE, false) => check::<InitializeParams>(payload),
        (method::INITIALIZE, true) => check::<InitializeResult>(payload),
        (method::LIST, false) => check::<ListParams>(payload),
        (method::LIST, true) => check::<ListResult>(payload),
        (method::ATTACH, false) => check::<AttachParams>(payload),
        (method::ATTACH, true) => check::<AttachResult>(payload),
        (method::HISTORY, false) => check::<HistoryParams>(payload),
        (method::HISTORY, true) => check::<HistoryResult>(payload),
        (method::PROMPT, false) => check::<PromptParams>(payload),
        (method::PROMPT, true) => check::<PromptResult>(payload),
        (method::STEER, false) => check::<SteerParams>(payload),
        (method::STEER, true) => check::<SteerResult>(payload),
        (method::PERMISSION, false) => check::<PermissionParams>(payload),
        (method::CANCEL | method::DETACH, false) => check::<SessionId>(payload),
        (method::PROJECTS, true) => check::<ProjectListResult>(payload),
        (method::NEW, false) => check::<NewParams>(payload),
        (method::NEW, true) => check::<NewResult>(payload),
        (method::SESSIONS_CHANGED, false) => check::<SessionsChanged>(payload),
        (method::PAIR_CLAIM, false) => check::<PairClaimParams>(payload),
        (method::PAIR_CLAIM, true) => check::<PairClaimResult>(payload),
        _ => check::<Empty>(payload),
    }
}

#[test]
fn unknown_fields_and_updates_survive() {
    let unknown = json!({"sessionUpdate":"future","payload":{"value":42}});
    let update: Update = serde_json::from_value(unknown.clone()).unwrap();
    assert!(matches!(&update, Update::Unknown(value) if value == &unknown));
    assert_eq!(serde_json::to_value(update).unwrap(), unknown);

    let update = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi","extra":1},"newField":2});
    let typed: Update = serde_json::from_value(update.clone()).unwrap();
    assert!(matches!(typed, Update::AgentMessageChunk(_)));
    assert_eq!(serde_json::to_value(typed).unwrap(), update);

    let line = br#"{"jsonrpc":"2.0","protocolVersion":1,"method":"future/method","params":{"extra":42},"extension":true}"#;
    let frame = decode(line).unwrap();
    let mut encoded = Vec::new();
    encode(&mut encoded, &frame).unwrap();
    assert_eq!(&encoded[..encoded.len() - 1], line);
}

#[test]
fn rejects_wrong_envelope_shapes() {
    for line in [
        r#"{"jsonrpc":"1.0","id":1,"method":"ping","params":{}}"#,
        r#"{"jsonrpc":"2.0","protocolVersion":1,"id":"request","result":{}}"#,
        r#"{"jsonrpc":"2.0","protocolVersion":1,"id":1,"method":"ping","params":{},"result":{}}"#,
        r#"{"jsonrpc":"2.0","protocolVersion":1,"id":1,"result":{},"error":{}}"#,
        r#"{"jsonrpc":"2.0","protocolVersion":1,"error":{"code":-32700,"message":"Parse error"}}"#,
        r#"[]"#,
    ] {
        assert!(decode(line.as_bytes()).is_err(), "{line}");
    }
    assert!(matches!(
        decode(br#"{"jsonrpc":"2.0","protocolVersion":1,"id":null,"error":{"code":-32700,"message":"Parse error"}}"#),
        Ok(Frame::Error { id: None, .. })
    ));
}

#[test]
fn caps_lines_before_copying_unbounded_input() {
    struct Unending {
        chunk: [u8; 4096],
        consumed: usize,
    }
    impl Read for Unending {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("use fill_buf to bound reads");
        }
    }
    impl BufRead for Unending {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            assert!(self.consumed <= MAX_FRAME);
            Ok(&self.chunk)
        }
        fn consume(&mut self, count: usize) {
            self.consumed += count;
        }
    }
    let mut input = Unending {
        chunk: [b'x'; 4096],
        consumed: 0,
    };
    let mut line = Vec::new();
    assert!(matches!(
        read_line(&mut input, &mut line),
        Err(FrameError::TooLarge)
    ));
    assert!(line.capacity() <= MAX_FRAME);
    assert_eq!(input.consumed, MAX_FRAME);

    let mut exact = vec![b'x'; MAX_FRAME];
    exact.extend_from_slice(b"\n{}\n");
    let mut input = Cursor::new(exact);
    assert!(read_line(&mut input, &mut line).unwrap());
    assert_eq!(line.len(), MAX_FRAME);
    assert!(read_line(&mut input, &mut line).unwrap());
    assert_eq!(line, b"{}");
    assert!(!read_line(&mut input, &mut line).unwrap());
    assert!(
        matches!(read_line(&mut Cursor::new(b"{}"), &mut line), Err(FrameError::Io(err)) if err.kind() == io::ErrorKind::UnexpectedEof)
    );
}

#[test]
fn crockford_code_normalizes_and_checks_length() {
    let code: PairCode = "o0il-2345-6789-abcd".parse().unwrap();
    assert_eq!(code.to_string(), "0011-2345-6789-ABCD");
    assert_eq!(code.to_string().parse(), Ok(code));
    assert_eq!(
        PairCode::from_bytes([255; 10]).to_string(),
        "ZZZZ-ZZZZ-ZZZZ-ZZZZ"
    );
    assert_eq!(
        "0000-0000-0000-0001"
            .parse::<PairCode>()
            .unwrap()
            .as_bytes()[9],
        1
    );
    for bad in [
        "1234",
        "0123456789abcdef0",
        "0123456789ABCDEU",
        "0123456789ABCDE💡",
    ] {
        assert!(bad.parse::<PairCode>().is_err());
    }
}

#[test]
fn axio_extensions_are_namespaced() {
    assert_eq!(method::LIST, "session/list");
    assert_eq!(method::STEER, "_axio/steer");
    for method in [
        method::PING,
        method::ATTACH,
        method::HISTORY,
        method::DETACH,
        method::PERMISSION,
        method::PROJECTS,
        method::NEW,
        method::PAIR_CLAIM,
        method::PAIR_CONFIRM,
        method::FORGET,
        method::SESSIONS_CHANGED,
    ] {
        assert!(method.starts_with("_axio/"), "{method}");
    }
    assert!(decode(br#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_err());
}

fn permission_question() -> Question {
    let line = include_str!("../fixtures/sessions.jsonl")
        .lines()
        .find(|line| line.contains(r#""sessionUpdate":"_axio/permission_request""#))
        .unwrap();
    let Frame::Notification { params, .. } = decode(line.as_bytes()).unwrap() else {
        panic!("expected notification");
    };
    let update: Update = serde_json::from_value(params["update"].clone()).unwrap();
    let Update::PermissionRequest(question) = update else {
        panic!("expected question")
    };
    assert_eq!(question.tool_call.tool.as_deref(), Some("Bash"));
    assert_eq!(
        question.tool_call.raw_input.as_ref().unwrap()["command"],
        "npm test -- login --repeat 20"
    );
    assert!(!question.tool_call.content.as_ref().unwrap().is_empty());
    assert_eq!(
        question
            .options
            .iter()
            .map(|option| option.name.as_str())
            .collect::<Vec<_>>(),
        [
            "Yes",
            "Yes, and don't ask again for Bash(npm test:*) in this project",
            "Yes, for the rest of this session",
            "No",
        ]
    );
    *question
}

#[test]
fn dismissing_a_question_is_no() {
    assert_no(Unanswered::Dismissed);
}

#[test]
fn timing_out_a_question_is_no() {
    assert_no(Unanswered::TimedOut);
}

#[test]
fn disconnecting_with_a_question_is_no() {
    assert_no(Unanswered::Disconnected);
}

#[test]
fn withdrawing_a_question_is_no() {
    assert_no(Unanswered::Withdrawn);
}

fn assert_no(cause: Unanswered) {
    assert_eq!(
        permission_question().unanswered(cause).outcome,
        PermissionOutcome::Selected {
            option_id: "3".into()
        }
    );
}

#[test]
fn reports_the_numeric_protocol_version_separately_from_jsonrpc() {
    for version in [0, 2, u32::MAX] {
        let line =
            format!(r#"{{"jsonrpc":"2.0","protocolVersion":{version},"id":1,"result":{{}}}}"#);
        assert!(matches!(decode(line.as_bytes()), Err(FrameError::Version(n)) if n == version));
    }
    assert!(matches!(
        decode(br#"{"jsonrpc":"1.0"}"#),
        Err(FrameError::Json(_))
    ));
    assert!(matches!(
        decode(br#"{"jsonrpc":"1.0","protocolVersion":2,"id":1,"result":{}}"#),
        Err(FrameError::Json(_))
    ));
}

#[test]
fn permission_question_requires_a_title_and_cancels_without_no() {
    let mut question = permission_question();
    question
        .options
        .retain(|option| option.kind != "reject_once");
    assert_eq!(
        question.unanswered(Unanswered::Withdrawn).outcome,
        PermissionOutcome::Cancelled
    );

    let mut payload = serde_json::to_value(question).unwrap();
    payload["toolCall"].as_object_mut().unwrap().remove("title");
    assert!(serde_json::from_value::<Question>(payload).is_err());
}

#[test]
fn axio_fields_are_nested_and_question_ids_are_hex() {
    use axio_protocol::method;
    let frames: Vec<_> = include_str!("../fixtures/sessions.jsonl")
        .lines()
        .map(|line| decode(line.as_bytes()).unwrap())
        .collect();
    let reset = frames
        .iter()
        .find_map(|frame| match frame {
            Frame::Response { result, .. } if result["resumed"] == false => Some(result),
            _ => None,
        })
        .unwrap();
    let state = &reset["_meta"]["axio"]["state"];
    let pending = &state["_meta"]["axio"]["pending"];
    assert_eq!(state["_meta"]["axio"]["project"], "app");
    assert_eq!(pending["questionId"], "6a289cc5baf7b7a5");
    assert!(pending["_meta"]["axio"]["askedAt"].is_string());
    assert_eq!(pending["_meta"]["axio"]["inputTruncated"], false);
    assert!(reset.get("state").is_none());

    let status = frames
        .iter()
        .find_map(|frame| match frame {
            Frame::Notification {
                method: name,
                params,
                extra,
            } if name == method::UPDATE && params["update"]["sessionUpdate"] == "_axio/status" => {
                Some((params, extra))
            }
            _ => None,
        })
        .unwrap();
    assert!(status.1["seq"].is_number());
    assert_eq!(status.0["update"]["_meta"]["axio"]["state"], "thinking");

    let hello = include_str!("../fixtures/initialize.jsonl")
        .lines()
        .nth(1)
        .unwrap();
    let Frame::Response { result, .. } = decode(hello.as_bytes()).unwrap() else {
        panic!("expected hello")
    };
    for key in ["host", "device", "limits"] {
        assert!(result["_meta"]["axio"][key].is_object(), "{key}");
        assert!(result.get(key).is_none(), "{key}");
    }
}

#[test]
fn sequenced_envelope_fixture_keeps_axio_fields_in_metadata() {
    use axio_protocol::SessionUpdate;
    let line = include_str!("../fixtures/sequenced-update.jsonl");
    let Frame::Notification { params, extra, .. } = decode(line.as_bytes()).unwrap() else {
        panic!("expected notification");
    };
    assert_eq!(extra["seq"], 4183);
    assert_eq!(extra["epoch"], "6f1c9a2e4b7d8c01");
    assert!(params.get("seq").is_none() && params.get("epoch").is_none());
    let update = SessionUpdate::from_parts(params, extra).unwrap();
    let Update::PermissionRequest(question) = &update.update else {
        panic!("expected question")
    };
    assert_eq!(question.question_id.len(), 16);
    assert!(question.question_id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(question.meta.axio.asked_at, "2026-12-12T21:04:02Z");
    let mut bytes = Vec::new();
    encode(&mut bytes, &update.into_frame().unwrap()).unwrap();
    assert_eq!(bytes, line.as_bytes());
}

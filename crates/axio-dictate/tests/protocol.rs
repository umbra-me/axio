use axio_dictate::{ClientMessage, DictationState, ErrorCode, Level, ModuleMessage, TakeMode};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

fn round_trip<T>(message: &T, line: &str, expected: Value)
where
    T: Serialize + DeserializeOwned + std::fmt::Debug + PartialEq,
{
    assert_eq!(line.lines().count(), 1);
    assert!(line.ends_with('\n'));
    assert_eq!(serde_json::from_str::<Value>(line).unwrap(), expected);
    assert_eq!(&serde_json::from_str::<T>(line).unwrap(), message);

    for field in ["audio", "bytes", "samples", "pcm"] {
        let mut with_audio = expected.clone();
        with_audio[field] = json!([0, 1]);
        assert!(serde_json::from_value::<T>(with_audio).is_err(), "{line}");
    }
}

#[test]
fn every_client_message_is_one_json_line_and_rejects_audio_fields() {
    for (message, expected) in [
        (ClientMessage::Status {}, json!({"type": "status"})),
        (
            ClientMessage::Begin {
                mode: TakeMode::Hold,
            },
            json!({"type": "begin", "mode": "hold"}),
        ),
        (
            ClientMessage::Begin {
                mode: TakeMode::HandsFree,
            },
            json!({"type": "begin", "mode": "hands-free"}),
        ),
        (ClientMessage::End {}, json!({"type": "end"})),
        (ClientMessage::Cancel {}, json!({"type": "cancel"})),
        (ClientMessage::Shutdown {}, json!({"type": "shutdown"})),
    ] {
        round_trip(&message, &message.to_json_line(), expected);
    }
}

#[test]
fn every_module_message_is_one_json_line_and_rejects_audio_fields() {
    for (state, name) in [
        (DictationState::Idle, "idle"),
        (DictationState::Listening, "listening"),
        (DictationState::Transcribing, "transcribing"),
        (DictationState::Error, "error"),
    ] {
        let message = ModuleMessage::State { state };
        round_trip(
            &message,
            &message.to_json_line(),
            json!({"type": "state", "state": name}),
        );
    }
    for (code, name) in [
        (ErrorCode::NotInstalled, "not-installed"),
        (ErrorCode::MicDenied, "mic-denied"),
        (ErrorCode::NoModel, "no-model"),
        (ErrorCode::Failed, "failed"),
    ] {
        let message = ModuleMessage::Error { code };
        round_trip(
            &message,
            &message.to_json_line(),
            json!({"type": "error", "code": name}),
        );
    }
    for (message, expected) in [
        (
            ModuleMessage::Level {
                level: Level::try_from(0.5).unwrap(),
            },
            json!({"type": "level", "level": 0.5}),
        ),
        (
            ModuleMessage::Partial {
                text: "first\nsecond".into(),
            },
            json!({"type": "partial", "text": "first\nsecond"}),
        ),
        (
            ModuleMessage::Final {
                text: "done".into(),
            },
            json!({"type": "final", "text": "done"}),
        ),
    ] {
        round_trip(&message, &message.to_json_line(), expected);
    }
}

#[test]
fn meter_accepts_only_a_scalar_from_zero_to_one() {
    for value in [0.0, 1.0] {
        let level = Level::try_from(value).unwrap();
        assert_eq!(f32::from(level), value);
        assert_eq!(
            serde_json::from_value::<Level>(json!(value)).unwrap(),
            level
        );
    }
    for value in [-0.1, 1.1, f32::NAN, f32::INFINITY] {
        assert!(Level::try_from(value).is_err());
    }
    for value in [
        json!(-0.1),
        json!(1.1),
        json!([0, 1]),
        json!({"samples": [0, 1]}),
    ] {
        assert!(serde_json::from_value::<Level>(value).is_err());
    }
}

use std::time::{Duration, Instant};

use axio_dictate::{DictationSettings, Style, TakeMode, TextRule, cleanup, join_spoken};

fn plain(spoken: &str) -> String {
    cleanup(spoken, "", TakeMode::Hold, Style::Plain, &[], &[])
}

#[test]
fn joins_spoken_text_like_the_desktop_composer() {
    for (draft, spoken, expected) in [
        ("", "fix the footer", "fix the footer"),
        ("Please", " fix the footer ", "Please fix the footer"),
        ("Please ", "fix it", "Please fix it"),
        ("Line one\n", "line two", "Line one\nline two"),
        ("Keep", "  ", "Keep"),
        ("Keep\u{feff}", "\u{feff}this", "Keep\u{feff}this"),
        ("Keep\u{85}", "this", "Keep\u{85} this"),
    ] {
        assert_eq!(join_spoken(draft, spoken), expected);
    }
}

#[test]
fn removes_only_whole_word_fillers() {
    assert_eq!(
        plain("UM, uh er ah hmm like so yeah some humming"),
        "Er ah like so yeah some humming."
    );
    assert_eq!(plain("um, uh."), "");
    assert_eq!(plain("one, um, two"), "One, two.");
}

#[test]
fn preserves_er_and_ah() {
    assert_eq!(
        ["the ER is full", "er ist hier", "ah yes"].map(plain),
        ["The ER is full.", "Er ist hier.", "Ah yes."]
    );
}

#[test]
fn collapses_only_repeats_with_a_filler_between_them() {
    assert_eq!(
        [
            "she had had enough",
            "bye bye",
            "we uh we",
            "we WE uh we can can, can we"
        ]
        .map(plain),
        [
            "She had had enough.",
            "Bye bye.",
            "We.",
            "We WE can can, can we."
        ]
    );
    assert_eq!(plain("we uh we we"), "We we.");
}

#[test]
fn converts_spoken_punctuation_and_normalizes_spacing() {
    assert_eq!(
        plain("hello   comma, world question mark?  yes exclamation point"),
        "Hello, world? Yes!"
    );
    assert_eq!(
        plain("one : two semicolon three full stop\nnext , item."),
        "One: two; three.\nNext, item."
    );
    assert_eq!(
        plain("version 2.5 costs 1,000 dollars"),
        "Version 2.5 costs 1,000 dollars."
    );
}

#[test]
fn leaves_punctuation_names_after_determiners() {
    assert_eq!(
        [
            "the period is over",
            "use a comma here",
            "the colon is an organ",
            "a full stop at the lights",
            "an exclamation mark is loud",
        ]
        .map(plain),
        [
            "The period is over.",
            "Use a comma here.",
            "The colon is an organ.",
            "A full stop at the lights.",
            "An exclamation mark is loud.",
        ]
    );
    assert_eq!(
        cleanup(
            "hello comma world",
            "",
            TakeMode::HandsFree,
            Style::Plain,
            &[],
            &[]
        ),
        "Hello, world"
    );
}

#[test]
fn colons_stay_attached_before_digits_and_backslashes() {
    let paths = ["https://example.com:8080", r"D:\Projects\app"];
    assert_eq!(
        paths.map(|path| cleanup(path, "", TakeMode::Hold, Style::Code, &[], &[])),
        paths
    );
}

#[test]
fn scratch_and_strike_delete_the_previous_clause() {
    assert_eq!(
        [
            "we should strike that deal",
            "scratch that itch",
            "keep this scratch, that"
        ]
        .map(plain),
        ["We should strike that deal.", "Scratch that itch.", ""]
    );
    assert_eq!(plain("keep this, remove that scratch that"), "Keep this.");
    assert_eq!(
        plain("keep this. wrong clause. Strike that. use this"),
        "Keep this. Use this."
    );
    assert_eq!(
        plain("keep this\nwrong clause scratch that. use this"),
        "Keep this\nUse this."
    );
    assert_eq!(plain("wrong clause scratch that"), "");
}

#[test]
fn dictionary_matches_words_then_longest_snippet_expands_verbatim() {
    let dictionary = [
        TextRule {
            spoken: "key ann",
            text: "Kian",
        },
        TextRule {
            spoken: "axio",
            text: "axio.sh",
        },
    ];
    let snippets = [
        TextRule {
            spoken: "send",
            text: "short",
        },
        TextRule {
            spoken: "send kian",
            text: "hi Kian,\n  Thanks!",
        },
        TextRule {
            spoken: "thanks",
            text: "do not expand again",
        },
    ];
    assert_eq!(
        cleanup(
            "SEND Key Ann",
            "",
            TakeMode::Hold,
            Style::Plain,
            &dictionary,
            &snippets
        ),
        "hi Kian,\n  Thanks!"
    );
    assert_eq!(
        cleanup(
            "AXIO and axiomatic",
            "",
            TakeMode::Hold,
            Style::Plain,
            &dictionary,
            &[]
        ),
        "axio.sh and axiomatic."
    );
}

#[test]
fn snippet_matching_is_case_insensitive_and_word_bounded() {
    let snippets = [TextRule {
        spoken: "café",
        text: "chez nous",
    }];
    assert_eq!(
        cleanup(
            "CAFÉ",
            "",
            TakeMode::HandsFree,
            Style::Plain,
            &[],
            &snippets
        ),
        "chez nous"
    );
    assert_eq!(
        cleanup(
            "caféteria",
            "",
            TakeMode::Hold,
            Style::Plain,
            &[],
            &snippets
        ),
        "Caféteria."
    );
}

#[test]
fn dictionary_and_snippet_match_composed_and_decomposed_accents() {
    let composed = "café";
    let decomposed = "cafe\u{301}";
    for (spoken, trigger) in [(decomposed, composed), (composed, decomposed)] {
        let rules = [TextRule {
            spoken: trigger,
            text: "Chez Nous",
        }];
        let dictionary = cleanup(spoken, "", TakeMode::HandsFree, Style::Plain, &rules, &[]);
        let snippet = cleanup(spoken, "", TakeMode::HandsFree, Style::Plain, &[], &rules);
        assert_eq!(
            (dictionary.as_str(), snippet.as_str()),
            ("Chez Nous", "Chez Nous")
        );
    }
}

#[test]
fn sentence_caps_skip_quotes_and_brackets_but_not_digits() {
    assert_eq!(
        ["2nd place", "401k plan", "“élan”", "(lunch)", "[lunch]"].map(plain),
        [
            "2nd place.",
            "401k plan.",
            "“Élan”.",
            "(Lunch).",
            "[Lunch]."
        ]
    );
}

#[test]
fn recognizes_a_sentence_end_before_draft_closers() {
    let drafts = [
        "Done.\"",
        "Done.'",
        "Done.”",
        "Done.’",
        "Done.)",
        "Done.]",
        "Done.\") ",
    ];
    assert_eq!(
        drafts.map(|draft| cleanup("thanks", draft, TakeMode::Hold, Style::Plain, &[], &[])),
        drafts.map(|_| "Thanks.")
    );
    assert_eq!(
        cleanup(
            "thanks",
            "still waiting)",
            TakeMode::Hold,
            Style::Plain,
            &[],
            &[]
        ),
        "thanks"
    );
}

#[test]
fn plain_uses_the_draft_and_release_to_choose_caps_and_a_final_period() {
    assert_eq!(plain("élan"), "Élan.");
    assert_eq!(plain("“élan”"), "“Élan”.");
    assert_eq!(plain("already punctuated!"), "Already punctuated!");
    assert_eq!(
        cleanup(
            "continue here",
            "Please",
            TakeMode::Hold,
            Style::Plain,
            &[],
            &[]
        ),
        "continue here"
    );
    for draft in ["Done. ", "A new line\n"] {
        assert_eq!(
            cleanup("start here", draft, TakeMode::Hold, Style::Plain, &[], &[]),
            "Start here."
        );
    }
    assert_eq!(
        cleanup(
            "start here",
            "",
            TakeMode::HandsFree,
            Style::Plain,
            &[],
            &[]
        ),
        "Start here"
    );
}

#[test]
fn casual_omits_the_period_for_short_takes() {
    assert_eq!(
        cleanup("see you soon", "", TakeMode::Hold, Style::Casual, &[], &[]),
        "See you soon"
    );
    assert_eq!(
        cleanup(
            "one two three four five six seven eight nine ten eleven",
            "",
            TakeMode::Hold,
            Style::Casual,
            &[],
            &[]
        ),
        "One two three four five six seven eight nine ten eleven."
    );
}

#[test]
fn casual_counts_spoken_words_before_snippet_expansion() {
    let long = "one two three four five six seven eight nine ten eleven";
    let snippets = [
        TextRule {
            spoken: "say more",
            text: long,
        },
        TextRule {
            spoken: long,
            text: "OK",
        },
    ];
    assert_eq!(
        ["say more", long].map(|spoken| cleanup(
            spoken,
            "",
            TakeMode::Hold,
            Style::Casual,
            &[],
            &snippets
        )),
        [long, "OK."]
    );
}

#[test]
fn code_keeps_case_and_only_uses_explicit_punctuation() {
    assert_eq!(
        cleanup(
            "cargo  test  Foo.rs",
            "",
            TakeMode::Hold,
            Style::Code,
            &[],
            &[]
        ),
        "cargo test Foo.rs"
    );
    assert_eq!(
        cleanup("run comma check", "", TakeMode::Hold, Style::Code, &[], &[]),
        "run, check"
    );
}

#[test]
fn settings_default_to_off_and_plain() {
    let defaults = DictationSettings::default();
    assert!(!defaults.enabled);
    assert_eq!(defaults.style, Style::Plain);
    assert_eq!(
        serde_json::from_str::<DictationSettings>("{}").unwrap(),
        defaults
    );
    let selected = DictationSettings {
        enabled: true,
        style: Style::Code,
    };
    assert_eq!(
        serde_json::to_string(&selected).unwrap(),
        r#"{"enabled":true,"style":"code"}"#
    );
    assert_eq!(
        serde_json::from_str::<DictationSettings>(r#"{"enabled":true,"style":"code"}"#).unwrap(),
        selected
    );
}

#[cfg(debug_assertions)]
const CLEANUP_BUDGET: Duration = Duration::from_millis(25);

#[cfg(not(debug_assertions))]
const CLEANUP_BUDGET: Duration = Duration::from_millis(5);

#[test]
fn cleans_one_thousand_words_within_budget() {
    let transcript = "um send kian comma check axio axio before lunch today ".repeat(100);
    assert_eq!(transcript.split_whitespace().count(), 1_000);
    let dictionary = [TextRule {
        spoken: "axio",
        text: "Axio",
    }];
    let snippets = [TextRule {
        spoken: "send kian",
        text: "Message Kian",
    }];
    let start = Instant::now();
    let cleaned = cleanup(
        &transcript,
        "",
        TakeMode::Hold,
        Style::Plain,
        &dictionary,
        &snippets,
    );
    let elapsed = start.elapsed();
    println!(
        "1,000-word cleanup: {:.3} ms",
        elapsed.as_secs_f64() * 1_000.0
    );
    assert!(elapsed < CLEANUP_BUDGET, "{elapsed:?}");
    assert_eq!(
        cleaned,
        format!(
            "{}.",
            "Message Kian, check Axio Axio before lunch today "
                .repeat(100)
                .trim_end()
        )
    );
}

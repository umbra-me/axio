//! Tool status text as emitted and stored in session results. Front ends can
//! use these strings to recognise outcomes in saved transcripts.

// Keep static text in the format string so formatting it takes no extra
// arguments in the release binary. This also defines the public constants.
macro_rules! tool_status_text {
    (USER_DECLINED) => {
        "the user declined this call"
    };
    (DENY_RULE_PREFIX) => {
        "denied by the rule "
    };
    (HOOK_BLOCKED) => {
        "blocked by a hook"
    };
    (PLAN_MODE_DENIAL_PREFIX) => {
        "plan mode: files and commands are read-only;"
    };
    (WORK_SCOPE_REFUSAL_PREFIX) => {
        "Refused by axio work's scope: "
    };
    (PERMISSION_WITHOUT_PROMPT) => {
        " needs permission and there is no one to ask;"
    };
    (NOT_RUN_PREFIX) => {
        "not run:"
    };
    (NOT_FINISHED_PREFIX) => {
        "not finished:"
    };
    (HOOK_ENDED_TURN_PREFIX) => {
        concat!(
            tool_status_text!(NOT_RUN_PREFIX),
            " a hook ended the turn ("
        )
    };
    (POST_TOOL_USE_MARKER) => {
        "[PostToolUse hook]"
    };
    (BASH_EXIT_CODE_PREFIX) => {
        "[exit code "
    };
}
pub(crate) use tool_status_text;

pub const USER_DECLINED: &str = tool_status_text!(USER_DECLINED);
pub const ASK_USER_DECLINED: &str = "user declined";
pub const ASK_USER_UNAVAILABLE: &str = "AskUser: no user available";
pub const DENY_RULE_PREFIX: &str = tool_status_text!(DENY_RULE_PREFIX);
pub const HOOK_BLOCK_PREFIX: &str = concat!(tool_status_text!(HOOK_BLOCKED), ": ");
pub const PLAN_MODE_DENIAL_PREFIX: &str = tool_status_text!(PLAN_MODE_DENIAL_PREFIX);
pub const WORK_SCOPE_REFUSAL_PREFIX: &str = tool_status_text!(WORK_SCOPE_REFUSAL_PREFIX);
/// Follows the tool name in a refusal and precedes suggestions for allowing it.
pub const PERMISSION_WITHOUT_PROMPT: &str = tool_status_text!(PERMISSION_WITHOUT_PROMPT);

pub const NOT_RUN_PREFIX: &str = concat!(tool_status_text!(NOT_RUN_PREFIX), " ");
pub const HOOK_ENDED_TURN_PREFIX: &str = tool_status_text!(HOOK_ENDED_TURN_PREFIX);
pub const SKIPPED_AFTER_STOP: &str = concat!(
    tool_status_text!(NOT_RUN_PREFIX),
    " the user stopped the turn"
);
pub const TURN_LIMIT_REACHED: &str = concat!(
    tool_status_text!(NOT_RUN_PREFIX),
    " the turn limit was reached"
);
pub const INTERRUPTED_BEFORE_RUN: &str = "interrupted before the tool ran";
/// Ends the output of a command the user stopped.
pub const STOPPED: &str = "[stopped by the user]";

pub const POST_TOOL_USE_MARKER: &str = tool_status_text!(POST_TOOL_USE_MARKER);
pub const BASH_EXIT_CODE_PREFIX: &str = tool_status_text!(BASH_EXIT_CODE_PREFIX);

pub(crate) const HOOK_BLOCKED: &str = tool_status_text!(HOOK_BLOCKED);
pub(crate) const PLAN_MODE_DENIAL: &str = concat!(
    tool_status_text!(PLAN_MODE_DENIAL_PREFIX),
    " propose a plan instead, and the user will switch modes to carry it out"
);
// The CLI also matches saved records where no space follows the marker.
pub(crate) const NOT_RUN_MARKER: &str = tool_status_text!(NOT_RUN_PREFIX);

#[cfg(test)]
mod tests {
    /// File name, its source, and each expected snippet with its count.
    type Emitter<'a> = (&'a str, &'a str, &'a [(&'a str, usize)]);

    #[test]
    fn every_status_emitter_uses_the_shared_text() {
        let emitters: &[Emitter<'_>] = &[
            (
                "agent.rs",
                include_str!("agent.rs"),
                &[
                    ("Some(USER_DECLINED.into())", 1),
                    ("tool_status_text!(USER_DECLINED)", 1),
                    ("tool_status_text!(HOOK_BLOCKED)", 2),
                    ("tool_status_text!(NOT_RUN_PREFIX)", 2),
                    ("tool_status_text!(PERMISSION_WITHOUT_PROMPT)", 1),
                    ("tool_status_text!(HOOK_ENDED_TURN_PREFIX)", 3),
                    ("Err(SKIPPED_AFTER_STOP.into())", 1),
                    ("output: TURN_LIMIT_REACHED.into()", 1),
                    ("tool_status_text!(POST_TOOL_USE_MARKER)", 1),
                    (
                        r#"concat!(tool_status_text!(NOT_RUN_PREFIX), " {}"), STOPPED"#,
                        1,
                    ),
                    (
                        r#"concat!(tool_status_text!(NOT_FINISHED_PREFIX), " {}"), STOPPED"#,
                        1,
                    ),
                ],
            ),
            (
                "hooks.rs",
                include_str!("hooks.rs"),
                &[("HOOK_BLOCKED.into()", 1), ("unwrap_or(HOOK_BLOCKED)", 1)],
            ),
            (
                "permissions.rs",
                include_str!("permissions.rs"),
                &[
                    ("tool_status_text!(DENY_RULE_PREFIX)", 1),
                    ("Verdict::Deny(PLAN_MODE_DENIAL.into())", 1),
                ],
            ),
            (
                "scope.rs",
                include_str!("scope.rs"),
                &[("tool_status_text!(WORK_SCOPE_REFUSAL_PREFIX)", 1)],
            ),
            (
                "session.rs",
                include_str!("session.rs"),
                &[("output: INTERRUPTED_BEFORE_RUN.into()", 1)],
            ),
            (
                "tools.rs",
                include_str!("tools.rs"),
                &[
                    ("tool_status_text!(BASH_EXIT_CODE_PREFIX)", 1),
                    (r#"format!("{text}\n{STOPPED}")"#, 1),
                ],
            ),
            (
                "subagent.rs",
                include_str!("subagent.rs"),
                &[
                    (
                        r#"concat!(tool_status_text!(NOT_FINISHED_PREFIX), " {}"), STOPPED"#,
                        1,
                    ),
                    (
                        r#"concat!(tool_status_text!(NOT_RUN_PREFIX), " {}"), STOPPED"#,
                        1,
                    ),
                ],
            ),
            (
                "mcp.rs",
                include_str!("mcp.rs"),
                &[("crate::tool_types::STOPPED.to_string()", 1)],
            ),
            (
                "acp.rs",
                include_str!("acp.rs"),
                &[("crate::tools::STOPPED.to_string()", 1)],
            ),
            (
                "child.rs",
                include_str!("child.rs"),
                &[("Err(crate::tools::STOPPED.into())", 1)],
            ),
        ];

        for (file, source, needles) in emitters {
            let production = source
                .split("\nmod tests {")
                .next()
                .unwrap()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            for (needle, expected) in *needles {
                assert_eq!(
                    production.matches(needle).count(),
                    *expected,
                    "{file}: {needle}"
                );
            }
        }
    }
}

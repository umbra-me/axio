use super::{Kind, Match, find, redact};
use crate::crypto::{base64, base64url};

fn jwt(header: &[u8]) -> String {
    [
        base64url(header),
        base64url(br#"{"sub":"fixture"}"#),
        base64url(b"fake-signature"),
    ]
    .join(".")
}

fn assert_span(left: &str, value: &str, right: &str, kind: Kind) {
    let input = format!("{left}{value}{right}");
    assert_eq!(
        find(&input),
        [Match {
            range: left.len()..left.len() + value.len(),
            kind,
        }],
        "case starting with {left:?}"
    );
    assert_eq!(
        redact(&input),
        format!("{left}[redacted {}]{right}", kind.label())
    );
}

#[test]
fn secrets_find_provider_shapes() {
    for prefix in [
        "sk-",
        "sk-ant-",
        "sk-proj-",
        "ghp_",
        "gho_",
        "github_pat_",
        "glpat-",
        "xoxa-",
        "xoxb-",
        "xoxp-",
        "xoxr-",
        "xoxs-",
        "AIza",
        "hf_",
        "sk_live_",
        "rk_live_",
        "npm_",
    ] {
        assert_span(
            "🔑 ",
            &format!("{prefix}{}", "z".repeat(40)),
            ". Done",
            Kind::ApiKey,
        );
    }
    for prefix in ["AKIA", "ASIA"] {
        assert_span(
            "Access key ID: ",
            &format!("{prefix}{}", "Z".repeat(16)),
            ". Done",
            Kind::ApiKey,
        );
    }
    assert_span(
        "id ",
        &format!("AKI\nA{}\n{}", "Z".repeat(15), "Z"),
        "\n",
        Kind::ApiKey,
    );
    assert_span(
        "(",
        &format!("{}.{}", "a".repeat(32), "b".repeat(32)),
        ")",
        Kind::ApiKey,
    );
}

#[test]
fn secrets_find_jwts_and_authorization() {
    let token = jwt(br#"{"alg":"HS256"}"#);
    for left in ["(", "Bearer ", "Authorization: Bearer "] {
        assert_span(left, &token, ") next", Kind::Jwt);
    }
    let (header, rest) = token.split_once('.').unwrap();
    assert_span("jwt ", &format!("{header}.\n  {rest}"), " end", Kind::Jwt);
    let unsecured = format!(
        "{}.{}.",
        base64url(br#"{"alg":"none"}"#),
        base64url(br#"{"sub":"fixture"}"#)
    );
    assert_span("(", &unsecured, " ) next", Kind::Jwt);
    let basic = base64(b"fake-user:fake-pass");
    assert_span(
        "Authorization: Basic ",
        &basic,
        " (test)",
        Kind::Authorization,
    );
    assert_span(
        r#"{\"AuThOrIzAtIoN\": \"bEaReR "#,
        &["FAKE", "01", "az", "AZ", "23", "xy", "XY", "89"].join(""),
        r#"\"}"#,
        Kind::Authorization,
    );
    assert_span(
        "authorization: Token ",
        &["FAKE", "89", "az", "AZ", "-23", "xy", "XY", "01"].join(""),
        "\nnext",
        Kind::Authorization,
    );
}

#[test]
fn secrets_find_assignment_values() {
    for (left, value, right) in [
        ("api_key=", "fake-example", "\n"),
        ("token: ", "sample-credential", "\nnext: enabled"),
        ("  token: ", "sample credential with spaces", " # comment\n"),
        ("password = '", "null", "';"),
        (
            r#"{"password": ""#,
            "fake passphrase",
            r#"", "other": true}"#,
        ),
        (r#"{"password": ""#, r#"fake\"quoted\\value"#, r#""}"#),
        (r#"{\"password\": \""#, r#"fake\\\"quoted"#, r#"\"}"#),
        ("let passwd = '", "sample secret", "';"),
        ("[config]\napikey = '", "fake value", "'\n"),
        (
            "export SERVICE_CLIENT_SECRET=",
            "fake-example",
            " # comment",
        ),
        ("PRIVATE_KEY=", "fake-example", "\n"),
        ("access_key: ", "fake-example", "\n"),
        ("aws_secret_access_key=", "fake-example", "\n"),
        ("let myPassword = \"", "fake-example", "\";"),
        ("password = \"", "fake partial", "\nnext line"),
        (r#"\u0070ass\u0077ord\u003d"#, "fake-example", "\n"),
    ] {
        assert_span(left, value, right, Kind::Assignment);
    }
}

#[test]
fn secrets_find_url_userinfo_and_private_keys() {
    assert_span(
        "https://",
        "user:fake-pass",
        "@example.invalid/path",
        Kind::UrlCredentials,
    );
    assert_span(
        r#"https:\/\/"#,
        r#"user%40test:p\u0061ss"#,
        "@[::1]:443/a",
        Kind::UrlCredentials,
    );
    assert_span(
        "before ",
        "-----BEGIN RSA PRIVATE KEY-----\nFAKE\n-----END RSA PRIVATE KEY-----",
        "\n-----BEGIN PUBLIC KEY-----\nPUBLIC\n-----END PUBLIC KEY-----",
        Kind::PrivateKey,
    );
    assert_span(
        "key: ",
        r"-----BEGIN OPENSSH PRIVATE KEY-----\nFAKE\n-----END OPENSSH PRIVATE KEY-----",
        " after",
        Kind::PrivateKey,
    );
    assert_span(
        "",
        "-----BEGIN PRIVATE KEY-----\nFAKE PARTIAL",
        "\n-----BEGIN PUBLIC KEY-----\nPUBLIC\n-----END PUBLIC KEY-----",
        Kind::PrivateKey,
    );
}

#[test]
fn secrets_find_obscured_keys_with_original_byte_spans() {
    let body = "Z9".repeat(15);
    for value in [
        format!("s\u{200b}k-\u{2060}{}", body),
        format!("s\\u200dk\\u002d{}", body),
        format!("s\n  k-{}", body),
        format!("sk-proj-{}\r\n  {}", &body[..7], &body[7..]),
        format!("sk-proj-{body}\\n  {}", "Q7".repeat(8)),
        format!("sk-proj-{body}\n  {}", "Q7".repeat(8)),
        format!("sk-proj-{body}\\u000a  {}", "Q7".repeat(8)),
    ] {
        assert_span("🦀 key (", &value, ") next", Kind::ApiKey);
    }
    assert_span(
        "key ",
        &format!("sk-{body}"),
        "\nnormal prose",
        Kind::ApiKey,
    );
}

#[test]
fn secrets_keep_wrapped_credentials_whole_inside_assignments() {
    let body = "Z9".repeat(15);
    let value = format!(
        "sk-{}\n  {}",
        &body[..body.len() - 2],
        &body[body.len() - 2..]
    );
    assert_span("token=", &value, "\nnormal prose", Kind::Assignment);
    assert_span("key ", &value, "\nnormal prose", Kind::ApiKey);

    let jwt = jwt(br#"{"alg":"HS256"}"#);
    let (header, rest) = jwt.split_once('.').unwrap();
    let wrapped_jwt = format!("{header}.\n  {rest}");
    assert_span("token=\"", &wrapped_jwt, "\";", Kind::Assignment);
}

#[test]
fn secrets_keep_two_provider_credentials_on_adjacent_lines_separate() {
    for (first, second) in [
        (
            format!("sk-{}", "A".repeat(30)),
            format!("ghp_{}", "B".repeat(40)),
        ),
        (
            format!("AKIA{}", "Z".repeat(16)),
            format!("ASIA{}", "X".repeat(16)),
        ),
    ] {
        let text = format!("{first}\n{second}");
        assert_eq!(
            find(&text),
            [
                Match {
                    range: 0..first.len(),
                    kind: Kind::ApiKey
                },
                Match {
                    range: first.len() + 1..text.len(),
                    kind: Kind::ApiKey
                },
            ],
        );
    }
}

#[test]
fn secrets_leave_prose_public_material_and_placeholders_unchanged() {
    let no_alg = jwt(br#"{"typ":"JWT"}"#);
    for input in [
        "Bearer championship results",
        "Bearer of bad news",
        "token economy",
        "password reset email",
        "Authorization: Bearer championship results",
        "Authorization: Bearer championshipresults",
        "Authorization: Basic nonsense",
        "Authorization: Token AAAAAAAAAAAAAAAAAAAA",
        "Authorization: Bearer fake-auth",
        "The word token: economy discussion",
        "password == something",
        "password = null",
        "password: \"\"",
        "api_key: # placeholder",
        "sk-short\nordinary discussion",
        "ticket for xoxb-short",
        "sk_live_example",
        "https://example.invalid/user:pass@somewhere",
        "https://example.invalid/?email=user@example.invalid",
        "-----BEGIN PUBLIC KEY-----\nFAKE\n-----END PUBLIC KEY-----",
        "first.second.third",
        "ababABAB1234cdcdCDCD5678efefEFEF",
        &no_alg,
    ] {
        assert!(find(input).is_empty(), "unexpected match for {input:?}");
        assert_eq!(redact(input), input);
    }
}

#[test]
fn secrets_find_multiple_matches_once_in_source_order() {
    let auth = base64(b"fake-user:fake-pass");
    let left = format!("é Authorization: Basic {auth}\n");
    let right = r#"{"password":"fake pass"}"#;
    let input = format!("{left}{right}");
    let start = left.find(&auth).unwrap();
    let other = left.len() + right.find("fake pass").unwrap();
    assert_eq!(
        find(&input),
        [
            Match {
                range: start..start + auth.len(),
                kind: Kind::Authorization
            },
            Match {
                range: other..other + "fake pass".len(),
                kind: Kind::Assignment
            },
        ]
    );
}

#[test]
fn secrets_find_matches_at_and_past_chunk_boundaries() {
    const MIB: usize = 1024 * 1024;
    let left = format!("{}é\n", " ".repeat(4 * MIB - 11));
    let value = format!(r#"s\u200dk\u002d{}"#, "X".repeat(40));
    let next = format!("\n{}\npassword=", " ".repeat(4 * MIB));
    let last = "fake-pass";
    let input = format!("{left}{value}{next}{last}");
    let start = left.len();
    let end = start + value.len();
    assert_eq!(
        find(&input),
        [
            Match {
                range: start..end,
                kind: Kind::ApiKey
            },
            Match {
                range: input.len() - last.len()..input.len(),
                kind: Kind::Assignment
            },
        ]
    );
    assert_eq!(
        redact(&input),
        format!("{left}[redacted API key]{next}[redacted credential assignment]")
    );
}

#[test]
fn secrets_find_private_key_across_more_than_one_chunk() {
    let value = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----",
        "FAKE\n".repeat(900_000)
    );
    let input = format!("{value}\nkeep");
    assert_eq!(
        find(&input),
        [Match {
            range: 0..value.len(),
            kind: Kind::PrivateKey
        }]
    );
    assert_eq!(redact(&input), "[redacted private key]\nkeep");
}

/// Verify both that the right bytes were replaced and that no credential
/// fragment survives when a consumer applies every returned span.
fn assert_fully_redacted(left: &str, value: &str, right: &str, kind: Kind) {
    let input = format!("{left}{value}{right}");
    let spans = find(&input);
    let mut redacted = input.clone();
    for found in spans.iter().rev() {
        redacted.replace_range(found.range.clone(), "[redacted]");
    }
    for fragment in value.as_bytes().windows(8) {
        assert!(
            !redacted
                .as_bytes()
                .windows(8)
                .any(|window| window == fragment),
            "eight credential bytes survived in the case starting with {left:?}",
        );
    }
    assert_span(left, value, right, kind);
}

#[test]
fn secrets_redact_typed_declaration_values() {
    for left in [
        "let password: String = \"",
        "const API_KEY: &str = \"",
        "let password: Option<Result<String, Error>> = \"",
        "let password: impl Iterator<Item = String> = \"",
        "const API_KEY: \"fixture-type\" = \"",
        "const API_KEY: () => string = \"",
        "let password: &'static str := \"",
        "let password: &'static str =\n    \"",
    ] {
        assert_fully_redacted(left, "FAKE-TYPED-DECLARATION", "\";", Kind::Assignment);
    }
}

#[test]
fn secrets_redact_multiline_yaml_scalars() {
    for left in [
        "password: |\n  ",
        "password: >- # fixture\n  ",
        "password: |2+\r\n  ",
        "- password: >\n    ",
    ] {
        let indent = if left.starts_with('-') { "    " } else { "  " };
        let newline = if left.contains('\r') { "\r\n" } else { "\n" };
        let value = format!("FAKE-YAML-FIRST{newline}{indent}FAKE-YAML-SECOND");
        let right = if left.starts_with('-') {
            "\n  status: ready"
        } else {
            "\n\nstatus: ready"
        };
        assert_fully_redacted(left, &value, right, Kind::Assignment);
    }
    for quote in ['\'', '"'] {
        let left = format!("  password: {quote}");
        let right = format!("{quote}\n  status: ready");
        let value = if quote == '\'' {
            "FAKE-YAML-FIRST\n    FAKE''YAML-SECOND"
        } else {
            "FAKE-YAML-FIRST\r\n    FAKE-YAML-SECOND"
        };
        assert_fully_redacted(&left, value, &right, Kind::Assignment);
    }
}

#[test]
fn secrets_redact_once_folded_authorization_headers() {
    let token = ["FAKE", "01", "az", "AZ", "23", "xy", "XY", "89"].join("");
    for left in [
        "Authorization: Bearer\r\n ",
        "Authorization=Bearer ",
        "Authorization:\r\n Bearer ",
        "Authorization: \r\n\tBearer\r\n  ",
    ] {
        assert_fully_redacted(left, &token, "\r\n", Kind::Authorization);
    }
    for prefix in [
        "Authorization:\r\n\r\n Bearer ".to_owned(),
        "Authorization: Bearer\r\n".to_owned(),
        format!("Authorization: Bearer\r\n{}", " ".repeat(257)),
    ] {
        let input = format!("{prefix}{token}");
        assert!(find(&input).is_empty());
        assert_eq!(redact(&input), input);
    }
}

#[test]
fn secrets_redact_all_five_jwe_parts() {
    let tail = [
        base64url(b"FAKE-INITIALIZATION-VECTOR"),
        base64url(b"FAKE-ENCRYPTED-CONTENT"),
        base64url(b"FAKE-AUTHENTICATION-TAG"),
    ]
    .join(".");
    for (header, key) in [
        (
            br#"{"alg":"dir","enc":"A256GCM"}"#.as_slice(),
            String::new(),
        ),
        (
            br#"{"alg":"RSA-OAEP","enc":"A256GCM"}"#.as_slice(),
            base64url(b"FAKE-ENCRYPTED-KEY"),
        ),
    ] {
        let token = format!("{}.{key}.{tail}", base64url(header));
        for left in ["(", "Authorization: Bearer "] {
            assert_fully_redacted(left, &token, ") next", Kind::Jwt);
        }
    }
    let invalid = format!("{}..{tail}", base64url(br#"{"alg":"dir"}"#));
    assert_eq!(redact(&invalid), invalid);
}

#[test]
fn secrets_redact_colon_equals_and_credential_identifier_words() {
    assert_fully_redacted("password:=", "FAKE-WALRUS-VALUE", "\n", Kind::Assignment);
    for name in [
        "clientSECRET",
        "client_secret",
        "ClientSecret",
        "CLIENT_SECRET",
        "myAPIKey",
        "awsAccessKeyId",
    ] {
        let left = format!("{name} = \"");
        assert_fully_redacted(&left, "FAKE-IDENTIFIER-VALUE", "\"\n", Kind::Assignment);
    }
    for input in ["apricot = fake", "secretary = fake", "monkey = fake"] {
        assert_eq!(redact(input), input);
    }
}

#[test]
fn secrets_leave_code_expressions_and_keep_config_values() {
    for input in [
        "let token = refresh_session();",
        "token = refresh_session()",
        "let password = current_password;",
        "let token: String = refresh_session();",
        "obj.token = fetch().value;",
        "const token: string = getToken()",
        "const token: \"fixture-type\";",
    ] {
        assert!(find(input).is_empty(), "unexpected match in {input:?}");
        assert_eq!(redact(input), input);
    }
    for left in [
        "token=",
        "export TOKEN=",
        "[service]\ntoken = ",
        "token: ",
        "let token = \"",
    ] {
        let right = if left.ends_with('"') { "\";" } else { "\n" };
        assert_fully_redacted(left, "FAKE-CONFIG-LITERAL", right, Kind::Assignment);
    }
    let value = format!("sk-{}", "Z".repeat(32));
    assert_fully_redacted("let token = ", &value, ";", Kind::Assignment);
}

#[test]
fn secrets_require_credential_evidence_in_url_userinfo() {
    for input in ["ssh://git@example.invalid", "https://user@example.invalid"] {
        assert!(find(input).is_empty(), "unexpected match in {input:?}");
        assert_eq!(redact(input), input);
    }
    for separator in [":", "%3A", "%3a"] {
        let value = format!("user{separator}FAKE-URL-PASSWORD");
        assert_fully_redacted("https://", &value, "@example.invalid", Kind::UrlCredentials);
    }
    let shaped = format!("ghp_{}", "Z".repeat(40));
    assert_fully_redacted(
        "https://",
        &shaped,
        "@example.invalid",
        Kind::UrlCredentials,
    );
}

#[test]
fn secrets_preserve_binary_encodings_and_public_identifiers() {
    let lock_hash = "fedcba9876543210".repeat(4);
    let git_sha = format!("{}{}", "0123456789abcdef".repeat(2), "FEDCBA98");
    let image = base64(b"FAKE-PNG-FIXTURE-BYTES-01234");
    for text in [
        format!("checksum = \"{lock_hash}\""),
        format!("commit {git_sha}"),
        format!("data:image/png;base64,{image}"),
        "ID 12345678-1234-4321-1234-123456789abc".to_owned(),
    ] {
        assert!(find(&text).is_empty());
        assert_eq!(redact(&text), text);
    }
    assert_fully_redacted(
        "before\r\n",
        "-----BEGIN RSA PRIVATE KEY-----\r\nFAKE-PEM-DATA\r\n-----END RSA PRIVATE KEY-----",
        "\r\nafter",
        Kind::PrivateKey,
    );
}

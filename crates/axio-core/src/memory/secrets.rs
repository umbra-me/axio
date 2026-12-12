//! Best-effort screening of memory text. Rules return labels only.

pub(super) fn rule(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    if lower
        .lines()
        .any(|line| line.contains("-----begin ") && line.contains("private key-----"))
    {
        return Some("private key");
    }
    if assignments(&lower) {
        return Some("credential assignment");
    }
    if lower.split("://").skip(1).any(|tail| {
        tail.split(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
            .next()
            .is_some_and(|authority| authority.contains('@'))
    }) {
        return Some("URL credentials");
    }
    let tokens =
        || text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'));
    for token in tokens() {
        let token = token.trim_matches('.');
        if token.split('.').any(api_key) || dotted_api_key(token) {
            return Some("API key");
        }
        let mut parts = token.split('.');
        if parts
            .next()
            .is_some_and(|header| header.starts_with("eyJ") && header.len() >= 8)
            && parts.next().is_some_and(|body| body.len() >= 4)
            && parts.next().is_some_and(|signature| !signature.is_empty())
            && parts.next().is_none()
        {
            return Some("JWT");
        }
    }
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '+' | '/'))
        .any(high_entropy)
        .then_some("high-entropy token")
}

fn assignments(text: &str) -> bool {
    text.match_indices(['=', ':']).any(|(end, delimiter)| {
        let key = text[..end]
            .trim_end_matches([' ', '\t', '"', '\''])
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
            .next()
            .unwrap_or_default();
        let value = text[end + delimiter.len()..].trim_start_matches([' ', '\t', '"', '\'']);
        let valued = value.starts_with(|c: char| {
            !c.is_whitespace() && !matches!(c, ',' | '}' | ']' | '"' | '\'')
        });
        valued
            && (matches!(
                key,
                "password"
                    | "passwd"
                    | "pwd"
                    | "secret"
                    | "token"
                    | "apikey"
                    | "api_key"
                    | "api-key"
                    | "authorization"
                    | "client_secret"
                    | "private_key"
                    | "access_token"
                    | "refresh_token"
                    | "id_token"
                    | "auth_token"
                    | "api_secret"
            ) || [
                "_api_key",
                "_auth_token",
                "_access_token",
                "_client_secret",
                "_password",
            ]
            .iter()
            .any(|suffix| key.ends_with(suffix)))
    })
}

fn api_key(token: &str) -> bool {
    // The hosted OpenAI-compatible providers and Anthropic use sk- keys;
    // also recognise a few common credentials that may appear in code.
    [
        ("sk-", 16),
        ("ghp_", 20),
        ("github_pat_", 20),
        ("hf_", 20),
        ("xoxb-", 16),
    ]
    .iter()
    .any(|(prefix, min)| {
        token
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.len() >= *min)
    }) || (token.len() == 20 && (token.starts_with("AKIA") || token.starts_with("ASIA")))
}

fn dotted_api_key(token: &str) -> bool {
    token.split_once('.').is_some_and(|(left, right)| {
        let hex = |part: &str| part.len() == 32 && part.bytes().all(|b| b.is_ascii_hexdigit());
        hex(left) && hex(right)
    })
}

fn high_entropy(token: &str) -> bool {
    if token.len() < 24 {
        return false;
    }
    let mut counts = [0u16; 128];
    for byte in token.bytes() {
        counts[byte as usize] += 1;
    }
    let len = token.len() as f64;
    let entropy: f64 = counts
        .into_iter()
        .filter(|count| *count != 0)
        .map(|count| {
            let p = f64::from(count) / len;
            -p * p.log2()
        })
        .sum();
    entropy >= 4.1
}

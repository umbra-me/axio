//! Sign in with ChatGPT: OpenAI's sign-in for third-party agents. The user
//! approves axio in the browser; the token it gives is used with the
//! Responses API at api.openai.com and is kept in `auth.json` under
//! `chatgpt`, refreshed before it expires.

use crate::crypto::{base64url, random, sha256};
use serde_json::{Map, Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROVIDER: &str = "chatgpt";
pub const API: &str = "https://api.openai.com/v1";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const CLIENT: &str = "dynamic_agent_client";
const PORT: u16 = 1455;
const CALLBACK: &str = "/auth/callback";
pub(crate) const DIRECT: &str = "chatgpt.tokens.use.direct";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Refresh this long before the token expires.
const MARGIN: u64 = 180;

fn redirect() -> String {
    format!("http://127.0.0.1:{PORT}{CALLBACK}")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn stored() -> Value {
    Value::Object(crate::auth::path().map_or_else(Map::new, |p| crate::auth::section(p, PROVIDER)))
}

/// Changes the stored sign-in under the store's lock, from what it holds
/// now, never from an earlier copy that may carry a spent refresh token.
fn change<T>(f: impl FnOnce(&mut Map<String, Value>) -> T) -> Result<T, String> {
    let path = crate::auth::path().ok_or("the credential store is not set up")?;
    crate::auth::update_section(path, PROVIDER, f)
}

pub fn signed_in() -> bool {
    stored()["refresh"].is_string()
}

/// This installation's id, which OpenAI shows next to the approved agent.
fn device_id() -> Result<String, String> {
    if let Some(id) = stored()["deviceId"].as_str() {
        return Ok(id.to_string());
    }
    let mut b = random(16)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex = crate::crypto::hex(&b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// A client OpenAI issued to axio on an earlier sign-in. Signing in again
/// with it asks only which account to use, not to approve axio again.
struct Returning {
    client: String,
    id_token: Option<String>,
    email: Option<String>,
}

fn returning() -> Option<Returning> {
    let entry = stored();
    Some(Returning {
        client: entry["clientId"].as_str()?.to_string(),
        id_token: entry["idToken"].as_str().map(String::from),
        email: entry["email"].as_str().map(String::from),
    })
}

/// A sign-in waiting for the browser to come back.
pub struct Pending {
    pub url: String,
    verifier: String,
    state: String,
    device: String,
    /// The client from an earlier sign-in, when there was one.
    client: Option<String>,
    listener: TcpListener,
}

fn authorize_url(
    state: &str,
    challenge: &str,
    nonce: &str,
    device: &str,
    again: Option<&Returning>,
) -> String {
    let host = format!("urn:uuid:{device}");
    let redirect = redirect();
    let mut params = vec![
        ("client_id", again.map_or(CLIENT, |r| r.client.as_str())),
        ("ext_agent_host_id", host.as_str()),
        ("response_type", "code"),
        ("redirect_uri", redirect.as_str()),
        ("resource", API),
        ("scope", SCOPE),
        ("state", state),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("nonce", nonce),
    ];
    match again {
        // The name is only offered when axio is added; a returning client keeps it.
        None => params.push(("agent_name_hint", "axio")),
        Some(r) => {
            if let Some(t) = &r.id_token {
                params.push(("id_token_hint", t));
            }
            if let Some(e) = &r.email {
                params.push(("login_hint", e));
            }
        }
    }
    format!("{AUTHORIZE}?{}", crate::oauth::form(&params))
}

/// Starts a sign-in: listens for the browser's return and builds the page
/// to open.
pub fn start() -> Result<Pending, String> {
    let listener = TcpListener::bind(("127.0.0.1", PORT)).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            format!(
                "port {PORT} is in use, probably by an unfinished sign-in in Codex or another tool; finish or cancel it and try again"
            )
        } else {
            format!("could not listen on port {PORT}: {e}")
        }
    })?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let verifier = base64url(&random(32)?);
    let state = base64url(&random(32)?);
    let nonce = base64url(&random(32)?);
    let device = device_id()?;
    // Kept from the first attempt on, so this installation keeps one id.
    change(|entry| {
        entry.entry("deviceId").or_insert_with(|| json!(device));
    })?;
    let again = returning();
    let url = authorize_url(
        &state,
        &base64url(&sha256(verifier.as_bytes())),
        &nonce,
        &device,
        again.as_ref(),
    );
    Ok(Pending {
        url,
        verifier,
        state,
        device,
        client: again.map(|r| r.client),
        listener,
    })
}

/// The code and client from the query of the page the browser returned to.
/// A returning client may be left out of the reply, but never replaced.
fn returned(
    query: &Map<String, Value>,
    state: &str,
    saved: Option<&str>,
) -> Result<(String, String), String> {
    let query = &Value::Object(query.clone());
    if let Some(e) = query["error"].as_str() {
        return Err(match e {
            "access_denied" => "axio was not allowed to use ChatGPT".to_string(),
            _ => {
                let code = crate::oauth::known_error_code(e).unwrap_or("other");
                format!("ChatGPT sign-in was not completed: {code}")
            }
        });
    }
    if query["state"].as_str() != Some(state) {
        return Err("the sign-in reply did not match this sign-in; try again".into());
    }
    let code = query["code"]
        .as_str()
        .ok_or("the sign-in reply had no code")?;
    let client = match (
        query["client_id"].as_str().filter(|c| !c.trim().is_empty()),
        saved,
    ) {
        (Some(c), Some(s)) if c != s => {
            return Err("the sign-in came back for a different client; try again".into());
        }
        (Some(c), _) | (None, Some(c)) => c,
        (None, None) => return Err("the sign-in reply had no client id".into()),
    };
    Ok((code.to_string(), client.to_string()))
}

/// The browser's reply when it belongs to this sign-in; anything else,
/// such as a stale tab from an earlier attempt, is ignored.
fn for_this_sign_in(
    query: &Map<String, Value>,
    state: &str,
    saved: Option<&str>,
) -> Option<Result<(String, String), String>> {
    (query.get("state").and_then(Value::as_str) == Some(state))
        .then(|| returned(query, state, saved))
}

/// The browser's return: the code and client, and the open request, which is
/// answered once the sign-in has finished so the page tells the outcome.
pub struct Reply {
    pub code: Result<(String, String), String>,
    browser: Option<TcpStream>,
}

impl Reply {
    /// Shows the outcome in the browser tab, when the browser is waiting.
    pub fn answer(self, outcome: &Result<Option<String>, String>) {
        if let Some(stream) = self.browser {
            respond(&stream, "200 OK", &page(outcome));
        }
    }
}

fn respond(mut stream: &TcpStream, status: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncache-control: no-store\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
}

impl Pending {
    /// Checks once for the browser's return. `None` while waiting.
    pub fn poll(&self) -> Result<Option<Reply>, String> {
        let stream = match self.listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        stream.set_nonblocking(false).map_err(|e| e.to_string())?;
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let target = line.split_whitespace().nth(1).unwrap_or("");
        let Some(q) = target
            .strip_prefix(CALLBACK)
            .and_then(|r| r.strip_prefix('?'))
        else {
            respond(&stream, "404 Not Found", "");
            return Ok(None);
        };
        match for_this_sign_in(&crate::oauth::query(q), &self.state, self.client.as_deref()) {
            None => {
                let stale = Err("This page is from an earlier sign-in. Use the newest tab, or run /login chatgpt again.".into());
                respond(&stream, "200 OK", &page(&stale));
                Ok(None)
            }
            Some(code) => Ok(Some(Reply {
                code,
                browser: Some(stream),
            })),
        }
    }

    /// The same, from the address the browser ended on, pasted in when the
    /// browser runs on another machine.
    pub fn pasted(&self, url: &str) -> Result<Reply, String> {
        let url = url.trim();
        let rest = url
            .strip_prefix(&redirect())
            .ok_or_else(|| format!("paste the whole address, starting {}", redirect()))?;
        let q = rest
            .strip_prefix('?')
            .ok_or("that address has no sign-in reply")?;
        Ok(Reply {
            code: returned(&crate::oauth::query(q), &self.state, self.client.as_deref()),
            browser: None,
        })
    }

    /// Trades the code for tokens and saves them. Returns the account's
    /// email, when OpenAI gives one, to show which account was used.
    pub fn finish(&self, code: &str, client: &str) -> Result<Option<String>, String> {
        let redirect = redirect();
        let token = crate::oauth::token_request(
            TOKEN,
            &[
                ("grant_type", "authorization_code"),
                ("client_id", client),
                ("code", code),
                ("code_verifier", &self.verifier),
                ("redirect_uri", &redirect),
                ("resource", API),
            ],
        )?;
        let fresh = credential(&token, now(), false)?;
        let email = token["id_token"].as_str().and_then(email_in);
        change(|entry| {
            entry.extend(fresh);
            entry.insert("clientId".into(), json!(client));
            entry.insert("deviceId".into(), json!(self.device));
            if let Some(t) = token["id_token"].as_str() {
                entry.insert("idToken".into(), json!(t));
            }
            if let Some(e) = &email {
                entry.insert("email".into(), json!(e));
            }
        })?;
        Ok(email)
    }
}

/// The email in an ID token, shown as a label only: axio never decides
/// anything from it, so it does not check the token's signature.
fn email_in(id_token: &str) -> Option<String> {
    let payload = id_token.split('.').nth(1)?;
    let claims: Value = serde_json::from_slice(&base64url_decode(payload)?).ok()?;
    claims["email"].as_str().map(String::from)
}

fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The page the browser lands on: whether axio can now use ChatGPT, and
/// where the plan's use by axio is managed.
fn page(outcome: &Result<Option<String>, String>) -> String {
    let (title, lead, body) = match outcome {
        Ok(email) => (
            "axio is signed in to ChatGPT",
            "You're signed in",
            format!(
                "<p>axio can now use your ChatGPT plan{}.</p><p class=\"next\">Go back to your terminal; this tab can be closed.</p><p class=\"small\">Limits for axio's use of your plan, and its access, are in <a href=\"https://chatgpt.com/settings/usage\">ChatGPT settings</a>.</p>",
                email.as_deref().map_or(String::new(), |e| format!(
                    " as <strong>{}</strong>",
                    escape(e)
                ))
            ),
        ),
        Err(e) => (
            "axio sign-in did not finish",
            "Sign-in didn't finish",
            format!(
                "<p>{}</p><p class=\"next\">Run <code>/login chatgpt</code> in axio to try again.</p>",
                escape(e)
            ),
        ),
    };
    let mark = if outcome.is_ok() { "✓" } else { "!" };
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title}</title><style>
:root{{--bg:#fafaf9;--fg:#1c1917;--dim:#57534e;--line:#e7e5e4;--ok:#15803d;--bad:#b91c1c;color-scheme:light dark}}
@media (prefers-color-scheme:dark){{:root{{--bg:#0c0a09;--fg:#fafaf9;--dim:#a8a29e;--line:#292524;--ok:#4ade80;--bad:#f87171}}}}
*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:var(--bg);color:var(--fg);font:16px/1.6 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif}}
main{{width:100%;max-width:440px}}
.brand{{font:600 15px ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.02em;color:var(--dim);margin-bottom:40px}}
.mark{{width:40px;height:40px;border-radius:50%;display:grid;place-items:center;font-weight:700;color:var(--bg);background:var(--{tone});margin-bottom:20px}}
h1{{font-size:26px;line-height:1.2;margin:0 0 12px;font-weight:650}}p{{margin:0 0 10px;color:var(--dim)}}strong{{color:var(--fg);font-weight:600}}
.next{{color:var(--fg)}}.small{{font-size:14px;margin-top:28px;padding-top:16px;border-top:1px solid var(--line)}}a{{color:inherit}}
code{{font:14px ui-monospace,SFMono-Regular,Menlo,monospace;background:var(--line);padding:1px 6px;border-radius:4px}}
</style></head><body><main><div class="brand">axio</div><div class="mark">{mark}</div><h1>{lead}</h1>{body}</main></body></html>"#,
        tone = if outcome.is_ok() { "ok" } else { "bad" },
    )
}

/// What is saved from a token reply. The grant must allow direct use; a
/// refresh may leave the refresh token out, which keeps the old one. A
/// refresh may also leave `scope` out when it is unchanged (RFC 6749 5.1),
/// so only a sign-in must show it.
fn credential(token: &Value, at: u64, refresh: bool) -> Result<Map<String, Value>, String> {
    let scopes = token["scope"].as_str();
    let granted = match scopes {
        Some(scopes) => scopes.split_whitespace().any(|s| s == DIRECT),
        None => refresh,
    };
    if !granted {
        return Err(format!(
            "this ChatGPT account did not allow axio to use its plan ({DIRECT} was not granted)"
        ));
    }
    let access = token["access_token"].as_str().ok_or("no access token")?;
    let life = token["expires_in"].as_u64().unwrap_or(3600);
    let mut m = Map::new();
    m.insert("access".into(), json!(access));
    m.insert("expires".into(), json!(at + life.saturating_sub(MARGIN)));
    if let Some(r) = token["refresh_token"].as_str().filter(|r| !r.is_empty()) {
        m.insert("refresh".into(), json!(r));
    }
    Ok(m)
}

/// Forgets the tokens but keeps the issued client, so signing in again
/// does not add axio to the account a second time.
pub fn sign_out() -> Result<bool, String> {
    change(|entry| {
        let had = entry.contains_key("refresh");
        for k in ["access", "refresh", "expires"] {
            entry.remove(k);
        }
        had
    })
}

/// A current access token, refreshed first when it is about to expire.
pub fn bearer() -> Result<String, String> {
    let path = crate::auth::path().ok_or("the credential store is not set up")?;
    bearer_at(path, TOKEN, None)
}

/// A new access token after the API refused `rejected` before its expiry.
pub fn bearer_after_rejection(rejected: &str) -> Result<String, String> {
    let path = crate::auth::path().ok_or("the credential store is not set up")?;
    bearer_at(path, TOKEN, Some(rejected))
}

fn bearer_at(path: &Path, token_url: &str, rejected: Option<&str>) -> Result<String, String> {
    let read = || Value::Object(crate::auth::section(path, PROVIDER));
    let usable = |entry: &Value| {
        entry["access"]
            .as_str()
            .filter(|a| Some(*a) != rejected)
            .filter(|_| entry["expires"].as_u64().is_some_and(|e| e > now()))
            .map(String::from)
    };
    if let Some(access) = usable(&read()) {
        return Ok(access);
    }
    // Each refresh replaces the refresh token, so two axio sessions must not
    // refresh at once: the second waits here, then finds the first one's token.
    let held = crate::auth::hold(path)?;
    let entry = read();
    if let Some(access) = usable(&entry) {
        return Ok(access);
    }
    let (Some(refresh), Some(client)) = (entry["refresh"].as_str(), entry["clientId"].as_str())
    else {
        return Err("not signed in to ChatGPT; run /login chatgpt".into());
    };
    let token = match crate::oauth::token_request_full(
        token_url,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client),
            ("refresh_token", refresh),
            ("resource", API),
        ],
    ) {
        Ok(token) => token,
        Err(r) => {
            crate::authlog::refresh(r.status, r.body.as_ref());
            return Err(format!(
                "ChatGPT token refresh failed: {}; run /login chatgpt to sign in again",
                r.message
            ));
        }
    };
    let fresh = match credential(&token, now(), true) {
        Ok(fresh) => fresh,
        // The refresh token is spent, so this sign-in cannot be used again.
        Err(e) => {
            crate::authlog::refresh(None, Some(&token));
            crate::auth::change_section(&held, path, PROVIDER, |saved| {
                for k in ["access", "refresh", "expires"] {
                    saved.remove(k);
                }
            })?;
            return Err(format!("{e}; run /login chatgpt to sign in again"));
        }
    };
    let access = fresh["access"].as_str().unwrap_or("").to_string();
    crate::auth::change_section(&held, path, PROVIDER, |saved| saved.extend(fresh))?;
    Ok(access)
}

/// A plain reason for the errors a ChatGPT plan adds to the API's own.
pub fn explain(err: &str) -> Option<String> {
    if err.contains("subscription_sharing_usage_limit_exceeded") {
        return Some("axio has reached its usage limit on your ChatGPT plan; see https://chatgpt.com/settings/usage".into());
    }
    if err.contains("subscription_sharing_user_not_eligible") {
        return Some("this ChatGPT account's plan cannot be used by other apps".into());
    }
    None
}

/// The models the account can use, from its model list.
pub fn models() -> Result<Vec<String>, String> {
    let url = format!("{API}/models");
    let get = |token: &str| {
        crate::provider::get_json(
            &url,
            &[("authorization", format!("Bearer {token}"))],
            crate::provider::ErrorDetails::ChatGpt,
        )
    };
    model_slugs(&with_retry(
        "models-401",
        bearer()?,
        &get,
        bearer_after_rejection,
    )?)
}

/// Sends with `token`; when the API refuses it before its expiry time (a
/// clock change, or a sign-in revoked and redone), sends once more with
/// the token `again` gives.
pub(crate) fn with_retry<T>(
    kind: &'static str,
    token: String,
    send: &dyn Fn(&str) -> Result<T, String>,
    again: impl FnOnce(&str) -> Result<String, String>,
) -> Result<T, String> {
    match send(&token) {
        Err(e) if e.starts_with("401 ") => {
            let token = again(&token)?;
            match send(&token) {
                // Still refused with a fresh token: a sign-in problem.
                Err(retried) if retried.starts_with("401 ") => {
                    let code = retried
                        .split_once(": ")
                        .map(|(_, code)| code)
                        .filter(|code| !code.is_empty())
                        .map(|code| crate::oauth::known_error_code(code).unwrap_or("other"));
                    crate::authlog::refused(kind, code);
                    let detail = code.map(|code| format!(": {code}")).unwrap_or_default();
                    Err(format!(
                        "401 from ChatGPT{detail}; run /login chatgpt to sign in again"
                    ))
                }
                other => other,
            }
        }
        other => other,
    }
}

fn model_slugs(list: &Value) -> Result<Vec<String>, String> {
    let models = list["models"]
        .as_array()
        .ok_or("the model list had no models")?;
    Ok(models
        .iter()
        .filter(|m| m["visibility"].as_str().is_none_or(|v| v == "list"))
        .filter_map(|m| {
            let slug = m["slug"].as_str()?;
            let levels = m["supported_reasoning_levels"].as_array();
            let field = |k: &str| -> Vec<String> {
                levels
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l[k].as_str().map(String::from))
                    .collect()
            };
            crate::provider::learn(
                &format!("{PROVIDER}/{slug}"),
                crate::provider::Info {
                    window: m["context_window"].as_u64(),
                    efforts: field("effort"),
                    notes: field("description"),
                    default_effort: m["default_reasoning_level"].as_str().map(String::from),
                    about: m["description"]
                        .as_str()
                        .or(m["display_name"].as_str())
                        .map(String::from),
                },
            );
            Some(slug.to_string())
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(pairs: &[(&str, &str)]) -> Map<String, Value> {
        crate::oauth::query(&crate::oauth::form(pairs))
    }

    fn params(url: &str) -> Map<String, Value> {
        crate::oauth::query(url.split_once('?').unwrap().1)
    }

    #[test]
    fn a_first_sign_in_adds_axio_by_name() {
        let url = authorize_url("s1", "c1", "n1", "0000-dev", None);
        let query = params(&url);
        assert!(url.starts_with(AUTHORIZE));
        assert_eq!(query["client_id"], "dynamic_agent_client");
        assert_eq!(query["agent_name_hint"], "axio");
        assert_eq!(query["ext_agent_host_id"], "urn:uuid:0000-dev");
        assert_eq!(query["redirect_uri"], "http://127.0.0.1:1455/auth/callback");
        assert_eq!(query["resource"], API);
        assert_eq!(query["code_challenge_method"], "S256");
        let scope = query["scope"].as_str().unwrap();
        for s in ["offline_access", "resource.invoke", DIRECT] {
            assert!(scope.contains(s), "{s}");
        }
    }

    #[test]
    fn signing_in_again_reuses_the_issued_client() {
        let again = Returning {
            client: "app_issued".into(),
            id_token: Some("old.id.token".into()),
            email: Some("me@example.com".into()),
        };
        let query = params(&authorize_url("s1", "c1", "n1", "0000-dev", Some(&again)));
        assert_eq!(query["client_id"], "app_issued");
        assert_eq!(query["id_token_hint"], "old.id.token");
        assert_eq!(query["login_hint"], "me@example.com");
        assert_eq!(query["ext_agent_host_id"], "urn:uuid:0000-dev");
        assert!(query.get("agent_name_hint").is_none(), "already added");
    }

    #[test]
    fn the_reply_must_match_and_carry_a_client() {
        let ok = q(&[("code", "k"), ("state", "s1"), ("client_id", "cl")]);
        assert_eq!(
            returned(&ok, "s1", None).unwrap(),
            ("k".into(), "cl".into())
        );
        assert!(
            returned(&ok, "other", None)
                .unwrap_err()
                .contains("did not match")
        );
        let no_client = q(&[("code", "k"), ("state", "s1")]);
        assert!(
            returned(&no_client, "s1", None)
                .unwrap_err()
                .contains("no client id")
        );
        assert_eq!(
            returned(&no_client, "s1", Some("saved")).unwrap().1,
            "saved",
            "a returning client may be left out"
        );
        assert!(
            returned(&ok, "s1", Some("saved"))
                .unwrap_err()
                .contains("different client")
        );
        let refused = q(&[("error", "access_denied"), ("state", "s1")]);
        assert_eq!(
            returned(&refused, "s1", None).unwrap_err(),
            "axio was not allowed to use ChatGPT"
        );
    }

    #[test]
    fn replies_for_another_sign_in_are_ignored() {
        let stale = q(&[("code", "k"), ("state", "old"), ("client_id", "cl")]);
        assert!(for_this_sign_in(&stale, "s1", None).is_none());
        let ours = q(&[("error", "access_denied"), ("state", "s1")]);
        assert!(for_this_sign_in(&ours, "s1", None).unwrap().is_err());
    }

    #[test]
    fn a_grant_without_direct_use_is_refused() {
        let token = json!({"access_token": "a", "refresh_token": "r", "expires_in": 3600,
                           "scope": "openid profile"});
        assert!(credential(&token, 100, false).unwrap_err().contains(DIRECT));
        let token = json!({"access_token": "a", "expires_in": 3600,
                           "scope": format!("openid {DIRECT}")});
        let c = credential(&token, 100, false).unwrap();
        assert_eq!(c["expires"], 100 + 3600 - MARGIN);
        assert!(
            c.get("refresh").is_none(),
            "a refresh without one keeps the old"
        );
    }

    #[test]
    fn the_email_comes_from_the_id_token() {
        let claims = base64url(br#"{"email":"me@example.com","sub":"u1"}"#);
        assert_eq!(
            email_in(&format!("eyJhbGciOiJSUzI1NiJ9.{claims}.sig")).as_deref(),
            Some("me@example.com")
        );
        assert_eq!(email_in("not-a-token"), None);
    }

    #[test]
    fn the_browser_page_tells_the_outcome() {
        let ok = page(&Ok(Some("a<b@example.com".into())));
        assert!(ok.contains("You're signed in"));
        assert!(ok.contains("a&lt;b@example.com"), "escaped");
        assert!(ok.contains("https://chatgpt.com/settings/usage"));
        let failed = page(&Err("axio was not allowed to use ChatGPT".into()));
        assert!(failed.contains("Sign-in didn't finish"));
        assert!(failed.contains("/login chatgpt"));
    }

    #[test]
    fn plan_errors_are_explained_and_not_retried() {
        let err = "429 from https://api.openai.com/v1/responses: subscription_sharing_usage_limit_exceeded: limit";
        let plain = explain(err).unwrap();
        assert!(plain.contains("chatgpt.com/settings/usage"));
        assert_eq!(crate::provider::retry_reason(&plain), None);
        assert_eq!(explain("429 from x: rate_limit_exceeded: slow"), None);
    }

    #[test]
    fn model_slugs_skip_hidden_models() {
        let list = json!({"models": [
            {"slug": "gpt-a", "visibility": "list", "context_window": 500000},
            {"slug": "gpt-b"},
            {"slug": "gpt-c", "visibility": "hide"},
        ]});
        assert_eq!(model_slugs(&list).unwrap(), vec!["gpt-a", "gpt-b"]);
        let model = crate::provider::Model::parse("chatgpt/gpt-a");
        assert_eq!(model.context_window(), 500_000, "learned from the list");
        let other = crate::provider::Model::parse("chatgpt/gpt-b");
        assert_eq!(other.context_window(), 272_000);
    }

    #[test]
    fn device_ids_are_version_4_uuids() {
        let id = device_id().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
    }

    /// A token endpoint that, like OpenAI's, replaces the refresh token on
    /// every use and refuses one that was already used.
    fn rotating_token_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        rotating_token_server_granting(Some(DIRECT))
    }

    /// [`rotating_token_server`] whose replies carry `scope`, or leave it
    /// out as RFC 6749 allows when it is the scope already granted.
    fn rotating_token_server_granting(
        scope: Option<&'static str>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        rotating_token_server_reply(scope, json!({"error": "invalid_grant"}))
    }

    fn rotating_token_server_reply(
        scope: Option<&'static str>,
        refusal: Value,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Read;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let refreshes = std::sync::Arc::new(AtomicUsize::new(0));
        let count = refreshes.clone();
        std::thread::spawn(move || {
            let mut current = "r0".to_string();
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(&stream);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let form = crate::oauth::query(&String::from_utf8(body).unwrap());
                let (status, reply) = if form["refresh_token"] == current.as_str() {
                    let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                    current = format!("r{n}");
                    // Slow enough for a second caller to arrive meanwhile.
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let mut reply = json!({"access_token": format!("a{n}"),
                                           "refresh_token": current, "expires_in": 3600});
                    if let Some(scope) = scope {
                        reply["scope"] = json!(scope);
                    }
                    ("200 OK", reply.to_string())
                } else {
                    ("400 Bad Request", refusal.to_string())
                };
                let _ = write!(
                    &stream,
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (url, refreshes)
    }

    fn signed_in_home(name: &str, expires: u64) -> std::path::PathBuf {
        signed_in_home_as(name, "r0", expires)
    }

    /// The store of an installation signed in to ChatGPT, with the refresh
    /// token `refresh` and its access token expiring at `expires`.
    fn signed_in_home_as(name: &str, refresh: &str, expires: u64) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("axio-chatgpt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        let Value::Object(entry) = json!({"access": "a0", "refresh": refresh, "expires": expires,
                                         "clientId": "cl", "email": "me@example.com"})
        else {
            unreachable!()
        };
        crate::auth::set_section(&path, PROVIDER, entry).unwrap();
        path
    }

    #[test]
    fn a_refresh_reply_without_a_scope_keeps_the_sign_in() {
        let (url, refreshes) = rotating_token_server_granting(None);
        let path = signed_in_home("no-scope", 0);
        assert_eq!(bearer_at(&path, &url, None).unwrap(), "a1");
        assert_eq!(refreshes.load(std::sync::atomic::Ordering::SeqCst), 1);
        let saved = crate::auth::section(&path, PROVIDER);
        assert_eq!(saved["refresh"], "r1", "the replaced refresh token is kept");
        assert_eq!(saved["access"], "a1");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        // A sign-in must show the grant, and a refresh that narrows it is refused.
        let bare = json!({"access_token": "a", "refresh_token": "r", "expires_in": 3600});
        assert!(credential(&bare, 100, false).unwrap_err().contains(DIRECT));
        let narrowed = json!({"access_token": "a", "expires_in": 3600, "scope": "openid"});
        assert!(
            credential(&narrowed, 100, true)
                .unwrap_err()
                .contains(DIRECT)
        );
    }

    #[test]
    fn a_refresh_that_drops_direct_use_ends_the_sign_in_and_says_so() {
        let _guard = LOG.lock().unwrap();
        clean_log();
        let (url, _) = rotating_token_server_granting(Some("openid"));
        let path = signed_in_home("narrowed", 0);
        let err = bearer_at(&path, &url, None).unwrap_err();
        assert!(err.contains("/login chatgpt"), "{err}");
        let saved = crate::auth::section(&path, PROVIDER);
        assert!(
            saved.get("refresh").is_none(),
            "the spent sign-in is forgotten"
        );
        assert_eq!(saved["clientId"], "cl", "the issued client is kept");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        clean_log();
    }

    #[test]
    fn a_rejected_token_is_replaced_once() {
        let _guard = LOG.lock().unwrap();
        clean_log();
        let sent = std::cell::RefCell::new(Vec::new());
        let send = |t: &str| {
            sent.borrow_mut().push(t.to_string());
            if t == "old" {
                Err("401 from api: expired".to_string())
            } else {
                Ok(t.len())
            }
        };
        assert_eq!(
            with_retry("models-401", "old".into(), &send, |_| Ok("new".into())),
            Ok(3)
        );
        assert_eq!(*sent.borrow(), ["old", "new"]);
        let refused =
            |_: &str| -> Result<usize, String> { Err("401 from api: invalid_token".into()) };
        assert!(
            with_retry("models-401", "a".into(), &refused, |_| Ok("b".into())).is_err(),
            "only once"
        );
        // A 401 that survives the retry is a sign-in problem worth a line.
        let text = log_text();
        assert_eq!(text.lines().count(), 1, "{text}");
        let v: Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(v["what"], "models-401");
        assert_eq!(v["status"], 401);
        assert_eq!(v["error"], "invalid_token");
        let other = |_: &str| -> Result<usize, String> { Err("500 from api".into()) };
        assert_eq!(
            with_retry("models-401", "a".into(), &other, |_| panic!(
                "not on other errors"
            )),
            Err("500 from api".into())
        );
        assert_eq!(log_text().lines().count(), 1, "other errors are not signed");
        clean_log();
    }

    #[test]
    fn sessions_refreshing_at_once_share_one_refresh() {
        let (url, refreshes) = rotating_token_server();
        let path = signed_in_home("race", 0);
        let callers: Vec<_> = (0..3)
            .map(|_| {
                let (path, url) = (path.clone(), url.clone());
                std::thread::spawn(move || bearer_at(&path, &url, None))
            })
            .collect();
        let tokens: Vec<String> = callers
            .into_iter()
            .map(|c| c.join().unwrap().unwrap())
            .collect();
        assert_eq!(tokens, vec!["a1", "a1", "a1"]);
        assert_eq!(refreshes.load(std::sync::atomic::Ordering::SeqCst), 1);
        let saved = crate::auth::section(&path, PROVIDER);
        assert_eq!(saved["refresh"], "r1", "the replaced refresh token is kept");
        assert_eq!(saved["email"], "me@example.com", "other fields survive");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn saving_another_section_never_puts_back_a_used_refresh_token() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (url, refreshes) = rotating_token_server();
        let path = signed_in_home("other-section", 0);
        let done = std::sync::Arc::new(AtomicBool::new(false));
        // Another axio saving its MCP sign-ins over and over meanwhile.
        let writer = {
            let (path, done) = (path.clone(), done.clone());
            std::thread::spawn(move || {
                let mut n = 0;
                while !done.load(Ordering::SeqCst) {
                    let Value::Object(mcp) = json!({"https://s/mcp": {"n": n}}) else {
                        unreachable!()
                    };
                    crate::auth::set_section(&path, "mcp", mcp).unwrap();
                    n += 1;
                }
            })
        };
        let mut access = bearer_at(&path, &url, None);
        for _ in 0..4 {
            let used = access.clone().unwrap();
            access = bearer_at(&path, &url, Some(&used));
        }
        done.store(true, Ordering::SeqCst);
        writer.join().unwrap();
        assert_eq!(
            access.unwrap(),
            "a5",
            "every refresh found the token the last one saved"
        );
        assert_eq!(refreshes.load(Ordering::SeqCst), 5);
        let saved = crate::auth::section(&path, PROVIDER);
        assert_eq!(saved["refresh"], "r5");
        assert_eq!(saved["email"], "me@example.com");
        assert!(crate::auth::section(&path, "mcp").contains_key("https://s/mcp"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_rejected_token_is_refreshed_once_even_before_it_expires() {
        let (url, refreshes) = rotating_token_server();
        let path = signed_in_home("rejected", now() + 3000);
        assert_eq!(bearer_at(&path, &url, None).unwrap(), "a0", "still valid");
        assert_eq!(bearer_at(&path, &url, Some("a0")).unwrap(), "a1");
        // Another session already replaced the token it was refused: use that.
        assert_eq!(bearer_at(&path, &url, Some("a0")).unwrap(), "a1");
        assert_eq!(refreshes.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The sign-in diagnostic log: one file shared by every test that can
    /// write it, so they serialize on `LOG` and each starts from empty.
    static LOG: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn log_dir() -> std::path::PathBuf {
        crate::private::logs().unwrap()
    }

    fn clean_log() {
        for f in ["auth.log", "auth.log.1"] {
            let _ = std::fs::remove_file(log_dir().join(f));
        }
    }

    fn log_text() -> String {
        std::fs::read_to_string(log_dir().join("auth.log")).unwrap_or_default()
    }

    fn log_entry() -> Value {
        serde_json::from_str(log_text().trim_end()).unwrap()
    }

    #[test]
    fn diagnostics_browser_callback_shows_only_a_known_error_code() {
        let reply = crate::oauth::query(
            "error=fixture-access&error_description=fixture-refresh+fixture-id+Authorization%3A+Bearer+fixture-bearer",
        );
        let error = returned(&reply, "s", None).unwrap_err();
        let html = page(&Err(error));
        assert!(!html.contains("fixture-"));
        assert!(!html.contains("Authorization: Bearer"));
        assert!(html.contains("ChatGPT sign-in was not completed: other"));
    }

    #[test]
    fn diagnostics_a_second_401_hides_the_body_in_the_log_and_returned_error() {
        let _guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
        clean_log();
        let raw = json!({"error": {
            "code": "fixture-access", "type": "fixture-refresh",
            "message": "fixture-id Authorization: Bearer fixture-bearer"
        }});
        let body = crate::provider::ErrorDetails::ChatGpt.body(401, &raw.to_string());
        let rejected = |_: &str| -> Result<(), String> { Err(format!("401 from api: {body}")) };
        let error =
            with_retry("api-401", "old".into(), &rejected, |_| Ok("new".into())).unwrap_err();
        let log = log_text();
        clean_log();
        assert!(!log.contains("fixture-"));
        assert!(!log.contains("Authorization: Bearer"));
        assert!(!error.contains("fixture-"));
        assert!(!error.contains("Authorization: Bearer"));
        assert_eq!(
            error,
            "401 from ChatGPT: other; run /login chatgpt to sign in again"
        );
        let record: Value = serde_json::from_str(&log).unwrap();
        assert_eq!(record["status"], 401);
        assert_eq!(record["error"], "other");
        let known_type = r#"{"error":{"code":"fixture-access","type":"invalid_request_error"}}"#;
        let details = crate::provider::ErrorDetails::ChatGpt;
        assert_eq!(details.body(401, known_type), "invalid_request_error");
        assert_eq!(
            details.body(401, r#"{"error":{"message":"invalid_token"}}"#),
            ""
        );
        assert_eq!(
            details.body(401, "Authorization: Bearer fixture-bearer"),
            ""
        );
    }

    #[test]
    fn diagnostics_refresh_error_and_log_keep_only_safe_metadata() {
        const TOKENS: &str =
            "fixture-access fixture-refresh fixture-id Authorization: Bearer fixture-bearer";
        let _guard = LOG.lock().unwrap();
        clean_log();
        let (url, _) = rotating_token_server_reply(
            Some(DIRECT),
            json!({"error": TOKENS, "error_description": TOKENS, (TOKENS): "hidden"}),
        );
        let path = signed_in_home_as("filtered-refresh", "spent", 0);
        let error = bearer_at(&path, &url, None).unwrap_err();
        let log = log_text();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        clean_log();
        for text in [&error, &log] {
            assert!(!text.contains("fixture-"));
            assert!(!text.contains("Authorization: Bearer"));
        }
        assert!(error.contains("other"));
        assert!(error.contains("run /login chatgpt to sign in again"));
        let entry: Value = serde_json::from_str(&log).unwrap();
        assert_eq!(entry["error"], "other");
        assert_eq!(entry["other_fields"], 1);
    }

    #[test]
    fn a_refused_refresh_writes_one_diagnostic_line() {
        let _guard = LOG.lock().unwrap();
        clean_log();
        let (url, _) = rotating_token_server();
        // A refresh token the server has already replaced: invalid_grant.
        let path = signed_in_home_as("refused", "spent", 0);
        let err = bearer_at(&path, &url, None).unwrap_err();
        assert!(err.contains("/login chatgpt"), "{err}");
        let text = log_text();
        assert_eq!(text.lines().count(), 1, "{text}");
        let v = log_entry();
        assert_eq!(v["what"], "refresh");
        assert_eq!(v["status"], 400);
        assert_eq!(v["error"], "invalid_grant");
        assert_eq!(v["fields"], json!(["error"]));
        assert_eq!(v["launch"], "unknown", "tests never name one");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        let time = v["time"].as_str().unwrap();
        assert_eq!(time.len(), 20, "{text}");
        assert!(time.ends_with('Z'));
        for secret in ["a0", "spent", "cl"] {
            assert!(!text.contains(secret), "the log held {secret}");
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        clean_log();
    }

    #[test]
    fn a_successful_refresh_writes_nothing() {
        let _guard = LOG.lock().unwrap();
        clean_log();
        let (url, _) = rotating_token_server();
        let path = signed_in_home("quiet", 0);
        assert_eq!(bearer_at(&path, &url, None).unwrap(), "a1");
        assert_eq!(log_text(), "", "a working sign-in is not a problem");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        clean_log();
    }

    #[test]
    fn a_narrowed_refresh_logs_field_names_and_the_scope_only() {
        let _guard = LOG.lock().unwrap();
        clean_log();
        let (url, _) = rotating_token_server_granting(Some("openid"));
        let path = signed_in_home("narrowed-log", 0);
        let err = bearer_at(&path, &url, None).unwrap_err();
        assert!(err.contains("/login chatgpt"), "{err}");
        let text = log_text();
        assert_eq!(text.lines().count(), 1, "{text}");
        let v = log_entry();
        assert_eq!(v["what"], "refresh");
        assert_eq!(v["direct"], false);
        // The names the reply had, never their values.
        assert_eq!(
            v["fields"],
            json!(["access_token", "expires_in", "refresh_token", "scope"])
        );
        for secret in ["a1", "r1"] {
            assert!(!text.contains(secret), "the log held {secret}");
        }
        assert!(v.get("error").is_none(), "OpenAI sent no error strings");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        clean_log();
    }
}

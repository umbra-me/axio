use super::{Cost, Quota, Record, Source, SourceState, Timestamp, Tokens};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct ScanLimits {
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_line_bytes: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_files: 2048,
            max_file_bytes: 16 * 1024 * 1024,
            max_total_bytes: 128 * 1024 * 1024,
            max_line_bytes: 1024 * 1024,
        }
    }
}

#[derive(Debug, Default)]
pub struct Diagnostics {
    pub files_read: usize,
    pub skipped_files: usize,
    pub unreadable_files: usize,
    pub capped_files: usize,
    pub malformed_lines: usize,
    pub oversized_lines: usize,
    pub duplicates: usize,
    pub scan_limit_reached: bool,
}

pub struct Scan {
    pub state: SourceState,
    pub diagnostics: Diagnostics,
    pub records: Vec<Record>,
    /// The newest primary Codex limit snapshot in the scanned logs.
    pub limits: Option<LimitSnapshot>,
}

#[derive(Clone, Copy, Debug)]
pub struct LimitSnapshot {
    pub state: SourceState,
    pub primary: Option<Quota>,
    pub secondary: Option<Quota>,
}

impl LimitSnapshot {
    fn keep_latest(current: &mut Option<Self>, incoming: Self) {
        if current.is_none_or(|saved| saved.state.observed_at <= incoming.state.observed_at) {
            *current = Some(incoming);
        }
    }
}

/// Scans explicit local files in caller order, sharing deduplication across
/// them. This is blocking I/O intended for a background thread.
pub fn scan(
    source: Source,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
    limits: ScanLimits,
    observed_at: Timestamp,
) -> Scan {
    let mut result = Scan {
        state: SourceState {
            source,
            observed_at,
            partial: false,
        },
        diagnostics: Diagnostics::default(),
        records: Vec::new(),
        limits: None,
    };
    let mut seen = HashMap::new();
    let mut remaining = limits.max_total_bytes;
    for (index, path) in paths.into_iter().enumerate() {
        if index >= limits.max_files || remaining == 0 {
            result.diagnostics.scan_limit_reached = true;
            break;
        }
        let path = path.as_ref();
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                result.diagnostics.skipped_files += 1;
                continue;
            }
            Err(_) => {
                result.diagnostics.unreadable_files += 1;
                continue;
            }
        }
        match File::open(path).and_then(|file| Ok((file.metadata()?, file))) {
            Ok((meta, file)) if meta.is_file() => {
                let cap = remaining.min(limits.max_file_bytes);
                remaining -= read_file(&file, cap, limits.max_line_bytes, &mut result, &mut seen);
                result.diagnostics.files_read += 1;
            }
            Ok(_) => result.diagnostics.skipped_files += 1,
            Err(_) => result.diagnostics.unreadable_files += 1,
        }
    }
    let stats = &result.diagnostics;
    result.state.partial |= stats.skipped_files != 0
        || stats.unreadable_files != 0
        || stats.capped_files != 0
        || stats.malformed_lines != 0
        || stats.oversized_lines != 0
        || stats.scan_limit_reached;
    result
}

fn read_file(
    file: &File,
    cap: u64,
    max_line_bytes: usize,
    scan: &mut Scan,
    seen: &mut HashMap<Identity, usize>,
) -> u64 {
    let mut input = BufReader::new(file.take(cap));
    let mut parser = FileState::default();
    let mut bytes = Vec::new();
    let mut capped = false;
    loop {
        let end = match next_line(&mut input, &mut bytes, max_line_bytes) {
            Ok(end) => end,
            Err(_) => {
                scan.diagnostics.unreadable_files += 1;
                break;
            }
        };
        if matches!(end, None | Some(LineEnd::Eof)) && input.get_ref().limit() == 0 {
            // Take stops at the cap even if the file grew while we read it.
            capped = file.metadata().map_or(true, |meta| meta.len() > cap);
        }
        match end {
            None => break,
            Some(LineEnd::Oversized) => scan.diagnostics.oversized_lines += 1,
            Some(LineEnd::Eof) if capped => scan.diagnostics.malformed_lines += 1,
            Some(_) if bytes.iter().all(u8::is_ascii_whitespace) => {}
            Some(_) => {
                let parsed = serde_json::from_slice::<Value>(&bytes)
                    .map_err(|_| ())
                    .and_then(|line| parser.parse(scan.state.source, &line));
                match parsed {
                    Ok(Item::Usage(row, key)) => scan.insert(row, key, seen),
                    Ok(Item::Ignore) => {}
                    Ok(Item::Partial) => scan.state.partial = true,
                    Ok(Item::Duplicate) => scan.diagnostics.duplicates += 1,
                    Err(()) => scan.diagnostics.malformed_lines += 1,
                }
            }
        }
    }
    scan.diagnostics.capped_files += usize::from(capped);
    if let Some(limits) = parser.limits {
        LimitSnapshot::keep_latest(&mut scan.limits, limits);
    }
    cap - input.get_ref().limit()
}

enum LineEnd {
    Newline,
    Eof,
    Oversized,
}

fn next_line(
    input: &mut impl BufRead,
    line: &mut Vec<u8>,
    max_line_bytes: usize,
) -> io::Result<Option<LineEnd>> {
    line.clear();
    let mut oversized = false;
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            return Ok(if oversized {
                Some(LineEnd::Oversized)
            } else {
                (!line.is_empty()).then_some(LineEnd::Eof)
            });
        }
        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let length = newline.unwrap_or(chunk.len());
        if !oversized {
            if length > max_line_bytes - line.len() {
                line.clear();
                oversized = true;
            } else {
                line.extend_from_slice(&chunk[..length]);
            }
        }
        input.consume(length + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some(if oversized {
                LineEnd::Oversized
            } else {
                LineEnd::Newline
            }));
        }
    }
}

#[derive(Debug, Eq, Hash, PartialEq)]
enum Identity {
    Message(String, String),
    CodexSnapshot {
        session: String,
        at: Timestamp,
        counters: Tokens,
    },
}

enum Item {
    Ignore,
    Partial,
    Duplicate,
    Usage(Record, Option<Identity>),
}

impl Scan {
    fn insert(&mut self, row: Record, key: Option<Identity>, seen: &mut HashMap<Identity, usize>) {
        if let Some(key) = key {
            match seen.entry(key) {
                std::collections::hash_map::Entry::Occupied(index) => {
                    self.diagnostics.duplicates += 1;
                    if self.state.source == Source::ClaudeCode {
                        let existing = &mut self.records[*index.get()];
                        // Claude writes successive snapshots of one response.
                        let detail = |row: &Record| (row.tokens.output, row.cost != Cost::Unknown);
                        if detail(&row) > detail(existing) {
                            existing.tokens = row.tokens;
                            existing.cost = row.cost;
                        }
                    }
                    return;
                }
                std::collections::hash_map::Entry::Vacant(index) => {
                    index.insert(self.records.len());
                }
            }
        }
        self.state.partial |= row.model.is_none() || row.project.is_none();
        self.records.push(row);
    }
}

#[derive(Default)]
struct FileState {
    project: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    session: Option<String>,
    total: Tokens,
    codex_ids: HashSet<String>,
    limits: Option<LimitSnapshot>,
}

impl FileState {
    fn parse(&mut self, source: Source, line: &Value) -> Result<Item, ()> {
        let kind = string(&line["type"]).ok_or(())?;
        match source {
            Source::Axio => self.axio(kind, line),
            Source::ClaudeCode => claude(kind, line),
            Source::Codex => self.codex(kind, line),
        }
    }

    fn axio(&mut self, kind: &str, line: &Value) -> Result<Item, ()> {
        match kind {
            "session" => {
                self.project = string(&line["cwd"]).map(str::to_owned);
                // The v1 writer persists messages and emits usage separately
                // to the front end. A transcript alone cannot recover usage.
                Ok(if line["version"].as_u64() == Some(1) {
                    Item::Partial
                } else {
                    Item::Ignore
                })
            }
            "usage" => {
                let usage = &line["usage"];
                let id = string(&line["message_id"]);
                let row = Record {
                    at: line["timestamp_ms"]
                        .as_i64()
                        .and_then(Timestamp::from_unix_millis)
                        .ok_or(())?,
                    provider: string(&line["provider"]).ok_or(())?.into(),
                    model: string(&line["model"]).map(str::to_owned),
                    project: self.project.clone(),
                    tokens: Tokens {
                        input: usage["input"].as_u64().ok_or(())?,
                        output: usage["output"].as_u64().ok_or(())?,
                        cache_read: counter(usage, "cache_read")?,
                        cache_write: counter(usage, "cache_write")?,
                    },
                    cost: usage["cost_nanos"].as_u64().map_or(Cost::Unknown, |nanos| {
                        Cost::Reported(nanos as f64 / 1_000_000_000.0)
                    }),
                };
                Ok(message(row, id))
            }
            _ => Ok(Item::Ignore),
        }
    }

    fn codex(&mut self, kind: &str, line: &Value) -> Result<Item, ()> {
        let payload = &line["payload"];
        match kind {
            "session_meta" => {
                self.session = string(&payload["id"]).map(str::to_owned);
                self.project = string(&payload["cwd"]).map(str::to_owned);
                self.provider = string(&payload["model_provider"]).map(str::to_owned);
                // Forks can contain anonymous snapshots copied from the parent.
                if string(&payload["forked_from_id"]).is_some() {
                    return Ok(Item::Partial);
                }
            }
            "turn_context" => {
                if let Some(model) =
                    string(&payload["model"]).or_else(|| string(&payload["model_name"]))
                {
                    self.model = Some(model.into());
                }
                if let Some(cwd) = string(&payload["cwd"]) {
                    self.project = Some(cwd.into());
                }
            }
            "event_msg" if string(&payload["type"]) == Some("token_count") => {
                if let Some(limits) = codex_limits(line, &payload["rate_limits"]) {
                    LimitSnapshot::keep_latest(&mut self.limits, limits);
                }
                return self.codex_usage(line, payload);
            }
            // A remote compaction can record usage outside token_count.
            "compacted" if string(&payload["compaction_response_id"]).is_some() => {
                return Ok(Item::Partial);
            }
            _ => {}
        }
        Ok(Item::Ignore)
    }

    fn codex_usage(&mut self, line: &Value, payload: &Value) -> Result<Item, ()> {
        let info = &payload["info"];
        if info.is_null() {
            return Ok(Item::Ignore); // A rate-limit-only update.
        }
        if !info.is_object() {
            return Err(());
        }
        let total = codex_tokens(&info["total_token_usage"])?;
        let id = string(&payload["message_id"])
            .or_else(|| string(&payload["response_id"]))
            .or_else(|| string(&line["message_id"]));
        if id.is_some_and(|id| self.codex_ids.contains(id)) || total == Some(self.total) {
            return Ok(Item::Duplicate);
        }
        let (tokens, next_total) = match total {
            Some(total) => {
                // A backwards breakdown starts a new counter sequence.
                (total.checked_sub(self.total).unwrap_or(total), total)
            }
            None => {
                let Some(last) = codex_tokens(&info["last_token_usage"])? else {
                    return Ok(Item::Ignore);
                };
                (last, self.total.add(last))
            }
        };
        let at = timestamp(line)?;
        self.total = next_total;
        if let Some(id) = id {
            self.codex_ids.insert(id.into());
        }
        if tokens == Tokens::default() {
            return Ok(Item::Ignore);
        }
        let row = Record {
            at,
            provider: self.provider.clone().unwrap_or_else(|| "openai".into()),
            model: string(&info["model"])
                .map(str::to_owned)
                .or_else(|| self.model.clone()),
            project: self.project.clone(),
            tokens,
            cost: Cost::Unknown,
        };
        if id.is_some() {
            return Ok(message(row, id));
        }
        let key = string(&payload["thread_id"])
            .or(self.session.as_deref())
            .map(|session| Identity::CodexSnapshot {
                session: session.into(),
                at,
                counters: next_total,
            });
        Ok(Item::Usage(row, key))
    }
}

fn message(row: Record, id: Option<&str>) -> Item {
    let key = id.map(|id| Identity::Message(row.provider.clone(), id.into()));
    Item::Usage(row, key)
}

fn claude(kind: &str, line: &Value) -> Result<Item, ()> {
    let msg = &line["message"];
    let usage = &msg["usage"];
    if kind != "assistant" || usage.is_null() {
        return Ok(Item::Ignore);
    }
    let tokens = claude_tokens(usage).ok_or(())?;
    let row = Record {
        at: timestamp(line)?,
        provider: string(&line["provider"]).unwrap_or("anthropic").into(),
        model: string(&msg["model"]).map(str::to_owned),
        project: string(&line["cwd"]).map(str::to_owned),
        tokens,
        cost: line["costUSD"]
            .as_f64()
            .filter(|usd| usd.is_finite() && *usd >= 0.0)
            .map_or(Cost::Unknown, Cost::Reported),
    };
    Ok(message(row, string(&msg["id"])))
}

pub(super) fn claude_tokens(usage: &Value) -> Option<Tokens> {
    let cache_write = match usage.get("cache_creation_input_tokens") {
        Some(flat) => flat.as_u64()?,
        None => {
            let split = &usage["cache_creation"];
            if !split.is_null() && !split.is_object() {
                return None;
            }
            counter(split, "ephemeral_5m_input_tokens")
                .ok()?
                .checked_add(counter(split, "ephemeral_1h_input_tokens").ok()?)?
        }
    };
    Some(Tokens {
        input: usage["input_tokens"].as_u64()?,
        output: usage["output_tokens"].as_u64()?,
        cache_read: counter(usage, "cache_read_input_tokens").ok()?,
        cache_write,
    })
}

fn codex_tokens(usage: &Value) -> Result<Option<Tokens>, ()> {
    if usage.is_null() {
        return Ok(None);
    }
    let input = usage["input_tokens"].as_u64().ok_or(())?;
    let cache_read = codex_cache_counter(usage, "cached_input_tokens", "cache_read_input_tokens")?;
    let cache_write = codex_cache_counter(
        usage,
        "cache_write_input_tokens",
        "cache_creation_input_tokens",
    )?;
    Ok(Some(Tokens {
        input: input
            .checked_sub(cache_read)
            .and_then(|input| input.checked_sub(cache_write))
            .ok_or(())?,
        output: usage["output_tokens"].as_u64().ok_or(())?,
        cache_read,
        cache_write,
    }))
}

fn codex_cache_counter(usage: &Value, key: &str, alias: &str) -> Result<u64, ()> {
    usage
        .get(key)
        .or_else(|| usage.get(alias))
        .map_or(Ok(0), |value| value.as_u64().ok_or(()))
}

fn codex_limits(line: &Value, limits: &Value) -> Option<LimitSnapshot> {
    if !limits.is_object() || string(&limits["limit_id"]).is_some_and(|id| id != "codex") {
        return None;
    }
    let primary = quota(&limits["primary"]);
    let secondary = quota(&limits["secondary"]);
    Some(LimitSnapshot {
        state: SourceState {
            source: Source::Codex,
            observed_at: timestamp(line).ok()?,
            partial: primary.is_none() || (!limits["secondary"].is_null() && secondary.is_none()),
        },
        primary,
        secondary,
    })
}

fn quota(value: &Value) -> Option<Quota> {
    Quota::from_fields(
        value["used_percent"].as_f64(),
        value["window_minutes"]
            .as_u64()
            .and_then(|minutes| minutes.checked_mul(60))
            .map(Duration::from_secs),
        value["resets_at"]
            .as_i64()
            .and_then(|seconds| seconds.checked_mul(1000))
            .and_then(Timestamp::from_unix_millis),
    )
}

fn counter(object: &Value, key: &str) -> Result<u64, ()> {
    object
        .get(key)
        .map_or(Ok(0), |value| value.as_u64().ok_or(()))
}

fn string(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn timestamp(line: &Value) -> Result<Timestamp, ()> {
    string(&line["timestamp"])
        .and_then(Timestamp::parse)
        .ok_or(())
}

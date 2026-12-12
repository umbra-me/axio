use super::read::{Scan, ScanLimits, claude_tokens, scan};
use super::*;

#[test]
fn claude_preserves_the_four_token_categories() {
    let line = include_str!("fixtures/claude-project.jsonl")
        .lines()
        .next()
        .unwrap();
    let row: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(
        claude_tokens(&row["message"]["usage"]),
        Some(Tokens {
            input: 13,
            output: 2,
            cache_read: 80,
            cache_write: 30
        }),
    );
}

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn ts(value: &str) -> Timestamp {
    Timestamp::parse(value).unwrap()
}

fn fixture(name: &str) -> &[u8] {
    match name {
        "axio-v1.jsonl" => include_bytes!("fixtures/axio-v1.jsonl"),
        "axio-usage.jsonl" => include_bytes!("fixtures/axio-usage.jsonl"),
        "claude-project.jsonl" => include_bytes!("fixtures/claude-project.jsonl"),
        "claude-copy.jsonl" => include_bytes!("fixtures/claude-copy.jsonl"),
        "claude-cache-creation.jsonl" => include_bytes!("fixtures/claude-cache-creation.jsonl"),
        "codex-limits.jsonl" => include_bytes!("fixtures/codex-limits.jsonl"),
        "codex-over-quota.jsonl" => include_bytes!("fixtures/codex-over-quota.jsonl"),
        "codex-rollout.jsonl" => include_bytes!("fixtures/codex-rollout.jsonl"),
        "codex-cumulative.jsonl" => include_bytes!("fixtures/codex-cumulative.jsonl"),
        "codex-reset.jsonl" => include_bytes!("fixtures/codex-reset.jsonl"),
        "codex-bad-timestamp.jsonl" => include_bytes!("fixtures/codex-bad-timestamp.jsonl"),
        _ => panic!("unknown synthetic fixture {name}"),
    }
}

fn scan_fixtures(source: Source, names: &[&str]) -> Scan {
    let dir = TestDir::new();
    scan(
        source,
        names.iter().map(|name| dir.write(name, fixture(name))),
        ScanLimits::default(),
        ts("2026-11-02T00:00:00Z"),
    )
}

#[test]
fn axio_reads_explicit_usage_and_marks_legacy_history_partial() {
    let scan = scan_fixtures(Source::Axio, &["axio-v1.jsonl", "axio-usage.jsonl"]);
    assert!(scan.state.partial);
    assert_eq!(scan.diagnostics.malformed_lines, 0);
    assert_eq!(scan.diagnostics.duplicates, 1);
    assert_eq!(scan.records.len(), 3);
    let row = &scan.records[0];
    assert_eq!(row.at, ts("2026-11-01T00:00:00.123Z"));
    assert_eq!(row.provider, "openrouter");
    assert_eq!(row.project.as_deref(), Some("/fixture/library"));
    assert_eq!(
        row.tokens,
        Tokens {
            input: 4,
            output: 5,
            cache_read: 6,
            cache_write: 7
        }
    );
    assert_eq!(row.cost, Cost::Reported(0.017));
    assert_eq!(scan.records[1].cost, Cost::Reported(0.0));
    assert_eq!(scan.records[2].cost, Cost::Unknown);
    assert!(
        !scan_fixtures(Source::Axio, &["axio-usage.jsonl"])
            .state
            .partial
    );
}

#[test]
fn claude_deduplicates_across_lines_and_project_files() {
    let scan = scan_fixtures(
        Source::ClaudeCode,
        &["claude-project.jsonl", "claude-copy.jsonl"],
    );
    assert_eq!(scan.diagnostics.malformed_lines, 2);
    assert_eq!(scan.diagnostics.duplicates, 2);
    assert!(scan.state.partial);
    assert_eq!(scan.records.len(), 2);
    let row = &scan.records[0];
    assert_eq!(row.at, ts("2026-11-01T05:30:00.125Z"));
    assert_eq!(row.provider, "anthropic");
    assert_eq!(row.model.as_deref(), Some("claude-fixture"));
    assert_eq!(row.project.as_deref(), Some("/fixture/library"));
    assert_eq!(
        row.tokens,
        Tokens {
            input: 13,
            output: 7,
            cache_read: 80,
            cache_write: 30
        }
    );
    assert_eq!(row.cost, Cost::Reported(0.025));
}

#[test]
fn claude_sums_the_nested_cache_write_breakdown_without_a_flat_total() {
    let scan = scan_fixtures(Source::ClaudeCode, &["claude-cache-creation.jsonl"]);
    assert_eq!(scan.diagnostics.malformed_lines, 0);
    assert_eq!(scan.records.len(), 2);
    assert_eq!(scan.records[0].tokens.cache_write, 30);
    assert_eq!(scan.records[1].tokens.cache_write, 40);
}

#[test]
fn codex_deltas_exclude_cache_and_do_not_recount_snapshots() {
    let scan = scan_fixtures(
        Source::Codex,
        &["codex-rollout.jsonl", "codex-rollout.jsonl"],
    );
    assert_eq!(scan.diagnostics.malformed_lines, 4);
    assert!(scan.state.partial);
    let rows = &scan.records;
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[0].tokens,
        Tokens {
            input: 40,
            output: 9,
            cache_read: 60,
            cache_write: 0
        }
    );
    assert_eq!(
        rows[1].tokens,
        Tokens {
            input: 34,
            output: 5,
            cache_read: 6,
            cache_write: 0
        }
    );
    assert_eq!(
        rows[2].tokens,
        Tokens {
            input: 23,
            output: 3,
            cache_read: 7,
            cache_write: 0
        }
    );
    assert_eq!(
        rows[3].tokens,
        Tokens {
            input: 24,
            output: 12,
            cache_read: 4,
            cache_write: 2
        }
    );
    assert_eq!(rows[0].model.as_deref(), Some("codex-fixture-a"));
    assert_eq!(rows[1].model.as_deref(), Some("codex-fixture-b"));
    assert_eq!(
        rows[1].project.as_deref(),
        Some("/fixture/engine/subproject")
    );
    assert!(
        rows.iter()
            .all(|row| row.provider == "openai" && row.cost == Cost::Unknown)
    );
}

#[test]
fn codex_uses_cumulative_deltas_when_last_is_zero_or_disagrees() {
    let scan = scan_fixtures(Source::Codex, &["codex-cumulative.jsonl"]);
    let tokens: Vec<_> = scan
        .records
        .iter()
        .map(|row| (row.tokens.input, row.tokens.output))
        .collect();
    assert_eq!(tokens, [(80, 5), (70, 10)]);
    let totals = aggregate(&scan.records, |_| UtcOffset::UTC, &PriceTable::new());
    let day = totals.days.values().next().unwrap();
    assert_eq!((day.tokens.input, day.tokens.output), (150, 15));
}

#[test]
fn codex_resumes_after_a_zeroed_context_window_breakdown() {
    let scan = scan_fixtures(Source::Codex, &["codex-reset.jsonl"]);
    let tokens: Vec<_> = scan
        .records
        .iter()
        .map(|row| (row.tokens.input, row.tokens.output))
        .collect();
    assert_eq!(tokens, [(80, 5), (30, 4)]);
    assert_eq!(scan.diagnostics.malformed_lines, 0);
}

#[test]
fn codex_bad_timestamp_does_not_replace_the_last_valid_baseline() {
    let scan = scan_fixtures(Source::Codex, &["codex-bad-timestamp.jsonl"]);
    let tokens: Vec<_> = scan
        .records
        .iter()
        .map(|row| (row.tokens.input, row.tokens.output))
        .collect();
    assert_eq!(tokens, [(80, 5), (70, 10)]);
    assert_eq!(scan.diagnostics.malformed_lines, 1);
    assert!(scan.state.partial);
}

#[test]
fn codex_uses_the_latest_limit_even_when_it_is_incomplete() {
    let complete = scan_fixtures(Source::Codex, &["codex-limits.jsonl"]);
    let limits = complete.limits.unwrap();
    assert_eq!(limits.state.source, Source::Codex);
    assert!(!limits.state.partial);
    assert_eq!(limits.primary.unwrap().used_percent, 35.0);
    assert_eq!(limits.primary.unwrap().window, Duration::from_secs(18_000));
    assert_eq!(
        limits.primary.unwrap().resets_at,
        ts("2026-11-01T05:00:00Z")
    );
    assert_eq!(
        limits.state.age_at(ts("2026-11-01T00:00:04Z")),
        Duration::from_secs(3)
    );
    assert!(limits.secondary.is_none());

    let latest = scan_fixtures(
        Source::Codex,
        &["codex-rollout.jsonl", "codex-limits.jsonl"],
    );
    let limits = latest.limits.unwrap();
    assert_eq!(limits.state.observed_at, ts("2026-11-01T00:00:02Z"));
    assert!(limits.state.partial);
    assert!(limits.primary.is_none());
}

#[test]
fn codex_reports_quota_usage_above_one_hundred_percent() {
    let scan = scan_fixtures(Source::Codex, &["codex-over-quota.jsonl"]);
    let limits = scan.limits.unwrap();
    assert_eq!(limits.primary.unwrap().used_percent, 120.0);
    assert!(!limits.state.partial);
}

#[test]
fn pricing_is_caller_supplied_and_preserves_reported_and_unknown_costs() {
    let scan = scan_fixtures(Source::Axio, &["axio-usage.jsonl"]);
    let mut records = scan.records;
    let mut unpriced = records[2].clone();
    unpriced.model = Some("unpriced".into());
    records.push(unpriced);
    let prices = PriceTable::from([(
        "openrouter".into(),
        [(
            "fixture-model".into(),
            TokenPrices {
                input: Some(1_000_000.0),
                output: Some(2_000_000.0),
                cache_read: None,
                cache_write: None,
            },
        )]
        .into(),
    )]);

    let zone = |_| UtcOffset::UTC;
    let empty = aggregate(&records, zone, &PriceTable::new());
    let summary = empty.days.values().next().unwrap();
    assert_eq!(summary.cost.reported_usd, Some(0.017));
    assert_eq!(summary.cost.estimated_usd, None);
    assert_eq!(summary.cost.unknown, 2);
    assert_eq!(summary.cost.total_usd(), None);

    let with_prices = aggregate(&records, zone, &prices);
    let summary = with_prices.days.values().next().unwrap();
    assert_eq!(summary.cost.reported_usd, Some(0.017));
    assert_eq!(summary.cost.estimated_usd, Some(10.0));
    assert_eq!(summary.cost.unknown, 1);
    assert_eq!(summary.cost.total_usd(), None);
    assert_eq!(with_prices.models.len(), 2);
    assert_eq!(
        with_prices.projects.values().next().unwrap().tokens,
        summary.tokens
    );
    assert_eq!(
        prices[&records[0].provider]["fixture-model"].estimate(records[0].tokens),
        Cost::Unknown
    );
}

#[test]
fn local_midnight_and_fractional_offsets_select_the_day() {
    let mut row = scan_fixtures(Source::Axio, &["axio-usage.jsonl"])
        .records
        .remove(0);
    row.at = ts("2026-12-31T18:29:59.999Z");
    let mut after = row.clone();
    after.at = ts("2026-12-31T18:30:00Z");
    let offset = UtcOffset::from_minutes(330).unwrap();
    let result = aggregate(&[row, after], |_| offset, &PriceTable::new());
    assert_eq!(
        result.days.into_keys().collect::<Vec<_>>(),
        [
            Day {
                year: 2026,
                month: 12,
                day: 31
            },
            Day {
                year: 2027,
                month: 1,
                day: 1
            },
        ]
    );
}

#[test]
fn historical_offsets_handle_dst_spring_and_fall() {
    let row = scan_fixtures(Source::Axio, &["axio-usage.jsonl"])
        .records
        .remove(0);
    let standard = UtcOffset::from_minutes(-300).unwrap();
    let daylight = UtcOffset::from_minutes(-240).unwrap();
    let spring = ts("2026-03-08T07:00:00Z");
    let fall = ts("2026-11-01T06:00:00Z");
    let offset_at = |at| {
        if (spring..fall).contains(&at) {
            daylight
        } else {
            standard
        }
    };
    let records = [
        "2026-03-08T04:30:00Z",
        "2026-03-08T05:30:00Z",
        "2026-03-08T06:59:59Z",
        "2026-03-08T07:00:00Z",
        "2026-03-09T04:30:00Z",
        "2026-11-01T04:30:00Z",
        "2026-11-01T01:30:00-04:00",
        "2026-11-01T01:30:00-05:00",
        "2026-11-02T04:30:00Z",
        "2026-11-02T05:30:00Z",
    ]
    .map(|time| Record {
        at: ts(time),
        ..row.clone()
    });
    assert_ne!(records[6].at, records[7].at);
    let result = aggregate(&records, offset_at, &PriceTable::new());
    assert_eq!(
        result
            .days
            .iter()
            .map(|(day, totals)| (day.month, day.day, totals.tokens.output))
            .collect::<Vec<_>>(),
        [(3, 7, 5), (3, 8, 15), (3, 9, 5), (11, 1, 20), (11, 2, 5)]
    );
}

#[test]
fn timestamps_validate_calendar_dates_and_the_epoch() {
    let utc = UtcOffset::UTC;
    assert_eq!(
        ts("1970-01-01T00:00:00Z"),
        Timestamp::from_unix_millis(0).unwrap()
    );
    assert_eq!(
        ts("1969-12-31T23:59:59.999Z"),
        Timestamp::from_unix_millis(-1).unwrap()
    );
    assert_eq!(
        ts("2024-02-29T23:59:59.500-01:00").day(utc),
        Day {
            year: 2024,
            month: 3,
            day: 1
        }
    );
    assert_eq!(
        ts("2024-02-29T14:07:18.123456Z"),
        ts("2024-02-29T14:07:18.123Z")
    );
    for bad in [
        "1900-02-29T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "2026-11-01T00:00:00.abcZ",
        "2026-11-01T00:00:00+01:60",
        "2026-11-01T00:00:00.+00:00",
        "2026-11-01T00:00:00",
        "🙂",
    ] {
        assert_eq!(Timestamp::parse(bad), None, "{bad}");
    }
    assert!(UtcOffset::from_minutes(1440).is_none());
}

#[test]
fn incomplete_quota_has_no_value_and_age_is_relative_to_the_caller() {
    let scan = scan_fixtures(Source::Axio, &["axio-v1.jsonl"]);
    assert_eq!(scan.state.source, Source::Axio);
    assert_eq!(
        scan.state.age_at(ts("2026-11-02T00:00:03Z")),
        Duration::from_secs(3)
    );
    assert_eq!(
        scan.state.age_at(ts("2026-11-01T23:59:59Z")),
        Duration::ZERO
    );

    let reset = ts("2026-11-02T05:00:00Z");
    let window = Duration::from_secs(5 * 3600);
    assert_eq!(Quota::from_fields(Some(0.0), Some(window), None), None);
    assert_eq!(Quota::from_fields(Some(0.0), None, Some(reset)), None);
    assert_eq!(Quota::from_fields(None, Some(window), Some(reset)), None);
    assert_eq!(
        Quota::from_fields(Some(f64::NAN), Some(window), Some(reset)),
        None
    );
    assert_eq!(
        Quota::from_fields(Some(f64::INFINITY), Some(window), Some(reset)),
        None
    );
    assert_eq!(
        Quota::from_fields(Some(-1.0), Some(window), Some(reset)),
        None
    );
    let complete = Quota::from_fields(Some(0.0), Some(window), Some(reset)).unwrap();
    assert_eq!(complete.used_percent, 0.0);
    assert_eq!(complete.resets_at, reset);
}

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("axio-usage-{}-{n}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create synthetic fixture directory: {error}"),
            }
        }
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn byte_and_file_caps_keep_only_complete_lines() {
    let dir = TestDir::new();
    let lines = include_str!("fixtures/axio-usage.jsonl");
    // Windows checkouts may turn the fixture's LF into CRLF; count real bytes.
    let first_usage_end = lines
        .split_inclusive('\n')
        .take(2)
        .map(str::len)
        .sum::<usize>();
    let path = dir.write("capped.jsonl", lines);
    let now = ts("2026-11-02T00:00:00Z");
    let result = scan(
        Source::Axio,
        [&path, &path],
        ScanLimits {
            max_files: 1,
            max_file_bytes: first_usage_end as u64 + 15,
            ..ScanLimits::default()
        },
        now,
    );
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.diagnostics.capped_files, 1);
    assert_eq!(result.diagnostics.malformed_lines, 1);
    assert!(result.diagnostics.scan_limit_reached);
    assert!(result.state.partial);

    let result = scan(
        Source::Axio,
        [&path, &path],
        ScanLimits {
            max_total_bytes: first_usage_end as u64,
            ..ScanLimits::default()
        },
        now,
    );
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.diagnostics.capped_files, 1);
    assert_eq!(result.diagnostics.malformed_lines, 0);
    assert!(result.diagnostics.scan_limit_reached);
}

#[test]
fn oversized_and_invalid_utf8_lines_do_not_block_the_next_record() {
    let dir = TestDir::new();
    let mut lines = vec![b'x'; 18_000];
    lines.extend_from_slice(b"\n\xff\n");
    lines.extend_from_slice(include_bytes!("fixtures/claude-copy.jsonl").trim_ascii_end());
    let path = dir.write("mixed.jsonl", lines);
    let result = scan(
        Source::ClaudeCode,
        [path, dir.0.clone()],
        ScanLimits {
            max_line_bytes: 1024,
            ..ScanLimits::default()
        },
        ts("2026-11-02T00:00:00Z"),
    );
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.diagnostics.oversized_lines, 1);
    assert_eq!(result.diagnostics.malformed_lines, 1);
    assert_eq!(result.diagnostics.skipped_files, 1);
    assert!(result.state.partial);
}

#[cfg(unix)]
#[test]
fn symlinks_to_regular_logs_are_skipped() {
    let dir = TestDir::new();
    let target = dir.write("target.jsonl", include_bytes!("fixtures/claude-copy.jsonl"));
    let link = dir.0.join("link.jsonl");
    std::os::unix::fs::symlink(target, &link).unwrap();
    let result = scan(
        Source::ClaudeCode,
        [link],
        ScanLimits::default(),
        ts("2026-11-02T00:00:00Z"),
    );
    assert!(result.records.is_empty());
    assert_eq!(result.diagnostics.skipped_files, 1);
}

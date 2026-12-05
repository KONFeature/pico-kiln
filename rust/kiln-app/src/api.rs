//! Request validation for the REST API — the exactness-critical guards from
//! `server/web_server.py`, lifted out of the async handlers so they are pure and
//! host-tested. The picoserve routes in `server.rs` call these and render the
//! responses; the predicates, the inclusive/strict boundaries, the verbatim
//! error strings, and the connection/upload limits all live here.
//!
//! Also a minimal, panic-safe extractor for the tiny flat-object JSON command
//! bodies (`{"profile": "...", "start_time": ...}`), replacing `json.loads` +
//! `data.get(...)`. It is deliberately not a full parser: it scans for a quoted
//! key followed by `:` and reads the immediate string/number value, returning
//! `None` on anything unexpected so malformed input fails validation cleanly.

use kiln_core::protocol::Command;
use kiln_core::tuner::TuningMode;

/// Max simultaneous TCP connections (`MAX_CONCURRENT_CONNECTIONS`), and thus the
/// picoserve worker-pool size — **the single biggest static-RAM lever** on the
/// device. A worker is one `web_task` pool slot, dominated by picoserve's own
/// `select` serve loop (it holds the request-reader, dispatch, and response-writer
/// branches concurrently); that floor is not reducible from handler code. The
/// response layer keeps `ApiResponse` tiny (render inputs only, buffered once in
/// `write_to`), which makes new routes cheap but does not move that floor.
///
/// ONE worker, deliberately. picoserve's combined-router serve future polls with a
/// very deep stack frame (the whole nested-`Router` type), and each pool slot is
/// `.bss` taken straight out of the Core 0 stack region. Numbers, with their age:
/// - DEVICE, picoserve 0.18-0.20 era (superseded): pool slot ~84 KB, a 3-worker
///   image overflowed a ~161 KB stack, a 1-worker image peaked at 271 KB of 331 KB.
/// - STATIC, picoserve 0.21, host build 2026-12-05 (nightly-2026-12-04, release,
///   `-Zemit-stack-sizes`): pool slot 21,016 B, stack region 384,232 B, deepest
///   direct-call chain of the web poll 119,280 B (lower bound; vtable calls are not
///   followed).
/// - The DEVICE peak at 0.21 has NOT been measured yet; `scripts/stack_probe.sh`
///   on a `--debug` image produces it (PICOSERVE_RAM.md, "How to measure"). Until
///   then the static chain is not a safe estimate of the peak.
///
/// The cost of one worker is serialised connections (a browser's parallel requests
/// queue in the TCP backlog) — fine for a single-user kiln UI. Raising this
/// REQUIRES a device high-water measurement of the exact build first.
pub const MAX_CONCURRENT_CONNECTIONS: usize = 1;
/// Max upload size in bytes (`MAX_UPLOAD_SIZE`, 500 KB).
pub const MAX_UPLOAD_SIZE: u32 = 512_000;
/// Max buffered non-upload request body (`MAX_JSON_BODY`). Command/config JSON
/// bodies are small (a config POST is ~1 KB); profile uploads take the separate
/// streamed `Upload` path (`MAX_UPLOAD_SIZE`), not this buffer. 2 KiB keeps ample
/// headroom while halving the `JsonBody` extractor that sits in every POST
/// handler's future (web-worker RAM).
pub const MAX_JSON_BODY: usize = 2048;
/// File streaming chunk size (`FILE_CHUNK_SIZE`).
pub const FILE_CHUNK_SIZE: usize = 1024;
/// Minimum free flash (bytes) required before a firing may start. The CSV logger
/// appends rows for the whole run; starting near-full risks exhausting flash
/// mid-firing. 200 KB is generous headroom for a long run's log on the ~1.5 MB
/// littlefs partition. Enforced by the `/api/run` and `/api/schedule` gate.
pub const MIN_FREE_BYTES_FOR_RUN: u64 = 200 * 1024;

/// `", ".join(VALID_TUNING_MODES)` — the order is SAFE, STANDARD, THOROUGH,
/// HIGH_TEMP, embedded in the invalid-mode message.
pub const INVALID_MODE_MESSAGE: &str =
    "Invalid mode. Must be one of: SAFE, STANDARD, THOROUGH, HIGH_TEMP";
/// The out-of-range max-temp message (note the degree signs, as in the source).
pub const MAX_TEMP_RANGE_MESSAGE: &str =
    "Maximum temperature must be between 50\u{b0}C and 500\u{b0}C";
/// Returned (503) when a run/tuning/schedule is requested before the wall clock
/// has synced. Run-triggers are gated on NTP so every log gets a dated filename.
pub const CLOCK_NOT_SYNCED_MESSAGE: &str =
    "Clock not synced yet (waiting for NTP) — please retry in a moment";

/// A file-operation target directory — `VALID_DIRECTORIES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Directory {
    Profiles,
    Logs,
    Diag,
}

impl Directory {
    /// Parse the path segment, `None` for anything but `profiles`/`logs`/`diag`
    /// (`validate_directory`).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "profiles" => Some(Directory::Profiles),
            "logs" => Some(Directory::Logs),
            "diag" => Some(Directory::Diag),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Directory::Profiles => "profiles",
            Directory::Logs => "logs",
            Directory::Diag => "diag",
        }
    }
}

/// Whether a filename is safe (`safe_filename`). An allowlist: only ASCII
/// alphanumerics plus `.`, `-`, `_`; non-empty; not a dotfile; no `..`. This
/// blocks directory traversal (`/`, `\`, `..`) *and* any byte that would corrupt
/// the JSON/HTML the name is echoed into (`"`, `<`, `>`, control chars, spaces).
pub fn safe_filename(filename: &str) -> bool {
    if filename.is_empty() || filename.starts_with('.') || filename.contains("..") {
        return false;
    }
    filename
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Whether file operations are permitted — only while IDLE (`check_idle_state`).
pub fn file_ops_allowed(state: kiln_core::state::KilnState) -> bool {
    state == kiln_core::state::KilnState::Idle
}

/// Parse + validate a tuning mode string against `VALID_TUNING_MODES`.
pub fn parse_tuning_mode(s: &str) -> Option<TuningMode> {
    match s {
        "SAFE" => Some(TuningMode::Safe),
        "STANDARD" => Some(TuningMode::Standard),
        "THOROUGH" => Some(TuningMode::Thorough),
        "HIGH_TEMP" => Some(TuningMode::HighTemp),
        _ => None,
    }
}

/// Map a `POST /api/cmd/{action}` path segment to its [`Command`] and the success
/// message the web app shows. `None` for an unknown action (the handler turns that
/// into a 404). These are the five fire-and-forget commands that used to be served
/// as individual `/api/*` routes; collapsing them onto one path removes ~9
/// monomorphised handler futures from picoserve's per-worker serve future. The
/// messages are verbatim from the old per-route handlers so the toast text is
/// unchanged.
pub fn parse_command_action(action: &str) -> Option<(Command, &'static str)> {
    Some(match action {
        "stop" => (Command::Stop, "Profile stopped"),
        "clear-error" => (Command::ClearError, "Error cleared, returned to idle"),
        "shutdown" => (Command::Shutdown, "System shutdown: SSR off, program stopped"),
        "scheduled-cancel" => (Command::CancelScheduled, "Cancelled scheduled profile"),
        "tuning-stop" => (Command::StopTuning, "Tuning stopped"),
        _ => return None,
    })
}

/// Validate an optional max-temp: `None` keeps the mode default; otherwise it
/// must be within `[50, 500]` °C inclusive (`handle_api_tuning_start`).
pub fn max_temp_valid(max_temp: Option<f64>) -> bool {
    match max_temp {
        None => true,
        Some(t) => (50.0..=500.0).contains(&t),
    }
}

/// Whether `profile` is present and non-empty — Python's `not profile_name`
/// truthiness test (run + schedule).
pub fn profile_present(profile: Option<&str>) -> bool {
    matches!(profile, Some(p) if !p.is_empty())
}

/// Whether both schedule fields are present and truthy: `not profile_name or
/// not start_time`, where `start_time` of `0` is also "missing".
pub fn schedule_fields_present(profile: Option<&str>, start_time: Option<f64>) -> bool {
    profile_present(profile) && matches!(start_time, Some(t) if t != 0.0)
}

/// Whether a scheduled start is in the future — strict `>` so a start at exactly
/// `now` is rejected, matching `start_time <= time.time()` (`handle_api_schedule`).
/// Both are Unix seconds (`i64`); the request's `start_time` is narrowed from the
/// parsed JSON number at the call site.
pub fn start_time_in_future(start_time: i64, now: i64) -> bool {
    start_time > now
}

/// The outcome of validating an upload's `Content-Length`
/// (`handle_api_files_upload`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadSize {
    /// Valid: within `(0, MAX_UPLOAD_SIZE]`.
    Ok,
    /// `<= 0`: 400 "Missing or invalid Content-Length".
    Missing,
    /// `> MAX_UPLOAD_SIZE`: 413 (dynamic message at the boundary).
    TooLarge,
}

/// Classify an upload `Content-Length`.
pub fn validate_upload_size(content_length: i64) -> UploadSize {
    if content_length <= 0 {
        UploadSize::Missing
    } else if content_length as u64 > MAX_UPLOAD_SIZE as u64 {
        UploadSize::TooLarge
    } else {
        UploadSize::Ok
    }
}

fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

/// The byte index just past `"key"`, found anywhere in `body`.
fn find_key_end(body: &str, key: &str) -> Option<usize> {
    let b = body.as_bytes();
    let k = key.as_bytes();
    let needle = k.len() + 2;
    let mut i = 0;
    while i + needle <= b.len() {
        if b[i] == b'"' && &b[i + 1..i + 1 + k.len()] == k && b[i + 1 + k.len()] == b'"' {
            return Some(i + needle);
        }
        i += 1;
    }
    None
}

/// The byte index of the value following `"key":`, skipping whitespace.
fn value_start(body: &str, key: &str) -> Option<usize> {
    let b = body.as_bytes();
    let mut i = find_key_end(body, key)?;
    while i < b.len() && is_ws(b[i]) {
        i += 1;
    }
    if i >= b.len() || b[i] != b':' {
        return None;
    }
    i += 1;
    while i < b.len() && is_ws(b[i]) {
        i += 1;
    }
    if i >= b.len() {
        None
    } else {
        Some(i)
    }
}

/// Extract a string field's value (without unescaping), or `None` if the key is
/// absent or its value is not a string.
pub fn json_get_str<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let b = body.as_bytes();
    let start = value_start(body, key)?;
    if b[start] != b'"' {
        return None;
    }
    let s = start + 1;
    let mut i = s;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return body.get(s..i),
            _ => i += 1,
        }
    }
    None
}

/// Extract a numeric field's raw token, or `None` if absent/non-numeric. Parse
/// with [`json_get_f64`].
pub fn json_get_number<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let b = body.as_bytes();
    let start = value_start(body, key)?;
    let mut i = start;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E') {
            i += 1;
        } else {
            break;
        }
    }
    if i == start {
        None
    } else {
        body.get(start..i)
    }
}

/// Extract a numeric field as `f64`.
pub fn json_get_f64(body: &str, key: &str) -> Option<f64> {
    json_get_number(body, key)?.parse().ok()
}

/// The unsigned value of `key` in a raw query string (`a=1&since=42`), or `None`
/// when the key is absent or its value is not a plain number. Used for the
/// `?offset=` / `?since=` parameters; digits need no percent-decoding.
pub fn query_u64(query: &str, key: &str) -> Option<u64> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            v.parse::<u64>().ok()
        } else {
            None
        }
    })
}

// === Paged directory listing (`GET /api/files/{dir}[?offset=N]`) ===========
//
// The listing used to be rendered into a 2 KiB arena, which held only ~19-25 log
// entries and dropped the rest with no indicator. It is now streamed: a page is
// the entries at directory positions `[offset, offset + FILE_PAGE)` in the
// filesystem's own iteration order (littlefs keeps a directory sorted by name, so
// the order is stable between pages while nothing is created or deleted), read
// `FILE_BATCH` at a time with one scan per batch so only a batch is ever held in
// RAM. The response says where the next page starts, or that the listing is
// complete.

/// Longest file name a listing entry can carry; a longer one (impossible for
/// names the firmware wrote) is left out of the listing but still occupies its
/// position, so offsets stay consistent.
pub const FILE_NAME_CAP: usize = 64;
/// Directory positions covered by one page. The first page of a directory with
/// fewer entries than this is complete and identical to the old response (which
/// topped out at 19-25 entries), so clients that ignore paging lose nothing.
pub const FILE_PAGE: usize = 32;
/// Entries held in RAM at once while a page streams out.
pub const FILE_BATCH: usize = 8;

/// One directory entry, copied out of the filesystem iterator.
#[derive(Clone, Copy)]
pub struct FileEntry {
    name: [u8; FILE_NAME_CAP],
    name_len: u8,
    pub size: u64,
    pub modified: u64,
}

impl FileEntry {
    const EMPTY: Self = Self {
        name: [0; FILE_NAME_CAP],
        name_len: 0,
        size: 0,
        modified: 0,
    };

    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("")
    }
}

/// The entries of one batch.
pub struct FileBatch {
    entries: [FileEntry; FILE_BATCH],
    len: usize,
}

impl FileBatch {
    pub const fn new() -> Self {
        Self {
            entries: [FileEntry::EMPTY; FILE_BATCH],
            len: 0,
        }
    }

    pub fn entries(&self) -> &[FileEntry] {
        &self.entries[..self.len]
    }
}

impl Default for FileBatch {
    fn default() -> Self {
        Self::new()
    }
}

/// Walks one page of a directory listing batch by batch.
///
/// ```text
/// let mut pager = FilePager::new(offset);
/// loop {
///     pager.fill(|f| storage.for_each(dir, f), &mut batch);
///     /* emit batch.entries() */
///     if let Some(next_offset) = pager.finished() { break next_offset }
/// }
/// ```
pub struct FilePager {
    offset: usize,
    /// Directory position of the next batch.
    pos: usize,
    /// `Some(next_offset)` once the page is done (`None` inside = listing complete).
    end: Option<Option<usize>>,
}

impl FilePager {
    pub fn new(offset: usize) -> Self {
        Self {
            offset,
            pos: offset,
            end: None,
        }
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Scan the directory once and keep the next batch of this page in `batch`.
    /// The scan always visits every entry (the storage iterator cannot stop
    /// early), which is also how the directory's size becomes known: the page is
    /// complete when its end reaches that size, otherwise the listing continues at
    /// the page's end.
    pub fn fill(
        &mut self,
        for_each: impl FnOnce(&mut dyn FnMut(&str, u64, u64)),
        batch: &mut FileBatch,
    ) {
        let page_end = self.offset.saturating_add(FILE_PAGE);
        let lo = self.pos;
        let hi = lo.saturating_add(FILE_BATCH).min(page_end);
        batch.len = 0;
        let mut seen = 0usize;
        for_each(&mut |name, size, modified| {
            let i = seen;
            seen += 1;
            if i < lo || i >= hi || name.len() > FILE_NAME_CAP {
                return;
            }
            let slot = &mut batch.entries[batch.len];
            slot.name[..name.len()].copy_from_slice(name.as_bytes());
            slot.name_len = name.len() as u8;
            slot.size = size;
            slot.modified = modified;
            batch.len += 1;
        });
        if hi >= seen {
            self.end = Some(None);
        } else if hi >= page_end {
            self.end = Some(Some(hi));
        } else {
            self.pos = hi;
        }
    }

    /// `None` while more batches remain; `Some(next_offset)` once the page is
    /// done, with `next_offset == None` meaning the listing is complete.
    pub fn finished(&self) -> Option<Option<usize>> {
        self.end
    }
}

/// `{"directory":"<dir>","files":[` — the head of the listing body.
pub fn write_file_list_head(w: &mut impl core::fmt::Write, dir: Directory) -> core::fmt::Result {
    write!(w, "{{\"directory\":\"{}\",\"files\":[", dir.as_str())
}

/// One `{"name":..,"size":..,"modified":..}` object (the pre-paging format).
pub fn write_file_entry(w: &mut impl core::fmt::Write, e: &FileEntry) -> core::fmt::Result {
    write!(
        w,
        "{{\"name\":\"{}\",\"size\":{},\"modified\":{}}}",
        e.name(),
        e.size,
        e.modified
    )
}

/// The tail of the listing body. `count` stays "entries in THIS response" (the old
/// meaning); `offset`, `next_offset` (`null` when complete) and `complete` are new.
pub fn write_file_list_tail(
    w: &mut impl core::fmt::Write,
    count: usize,
    offset: usize,
    next_offset: Option<usize>,
) -> core::fmt::Result {
    write!(w, "],\"count\":{},\"offset\":{},\"next_offset\":", count, offset)?;
    match next_offset {
        Some(n) => write!(w, "{},\"complete\":false}}", n),
        None => w.write_str("null,\"complete\":true}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::state::KilnState;

    #[test]
    fn safe_filename_blocks_traversal() {
        assert!(safe_filename("cone6.json"));
        assert!(safe_filename("my-profile_v2.json"));
        assert!(!safe_filename("../etc/passwd"));
        assert!(!safe_filename("a/b.json"));
        assert!(!safe_filename("a\\b.json"));
        assert!(!safe_filename(""));
        assert!(!safe_filename(".hidden"));
    }

    #[test]
    fn safe_filename_rejects_injection_chars() {
        // Allowlist: anything outside [A-Za-z0-9._-] is rejected so the name can
        // never corrupt the JSON/HTML it is echoed into.
        assert!(!safe_filename("a\".json")); // double quote (JSON breakout)
        assert!(!safe_filename("x\"><script>")); // HTML/JS injection
        assert!(!safe_filename("has space.json"));
        assert!(!safe_filename("bell\x07.json")); // control char
        assert!(!safe_filename("emoji🔥.json")); // non-ASCII
        assert!(!safe_filename("a..b")); // embedded ..
    }

    #[test]
    fn directory_parsing() {
        assert_eq!(Directory::parse("profiles"), Some(Directory::Profiles));
        assert_eq!(Directory::parse("logs"), Some(Directory::Logs));
        assert_eq!(Directory::parse("etc"), None);
    }

    #[test]
    fn file_ops_only_when_idle() {
        assert!(file_ops_allowed(KilnState::Idle));
        for s in [
            KilnState::Running,
            KilnState::Tuning,
            KilnState::Complete,
            KilnState::Error,
        ] {
            assert!(!file_ops_allowed(s));
        }
    }

    #[test]
    fn tuning_mode_validation() {
        assert_eq!(parse_tuning_mode("SAFE"), Some(TuningMode::Safe));
        assert_eq!(parse_tuning_mode("HIGH_TEMP"), Some(TuningMode::HighTemp));
        assert_eq!(parse_tuning_mode("safe"), None);
        assert_eq!(parse_tuning_mode("BOGUS"), None);
    }

    #[test]
    fn command_action_mapping() {
        assert_eq!(
            parse_command_action("stop"),
            Some((Command::Stop, "Profile stopped"))
        );
        assert_eq!(
            parse_command_action("scheduled-cancel").map(|(c, _)| c),
            Some(Command::CancelScheduled)
        );
        // "scheduled-cancel" is the longest action (16 chars) — must fit the
        // server's `String<16>` path-param type.
        assert_eq!("scheduled-cancel".len(), 16);
        assert!(parse_command_action("bogus").is_none());
        assert!(parse_command_action("STOP").is_none()); // case-sensitive
    }

    #[test]
    fn max_temp_inclusive_bounds() {
        assert!(max_temp_valid(None));
        assert!(max_temp_valid(Some(50.0)));
        assert!(max_temp_valid(Some(500.0)));
        assert!(max_temp_valid(Some(275.0)));
        assert!(!max_temp_valid(Some(49.9)));
        assert!(!max_temp_valid(Some(500.1)));
    }

    #[test]
    fn presence_and_future_checks() {
        assert!(profile_present(Some("cone6")));
        assert!(!profile_present(Some("")));
        assert!(!profile_present(None));

        assert!(schedule_fields_present(
            Some("cone6"),
            Some(1_700_000_000.0)
        ));
        assert!(!schedule_fields_present(Some("cone6"), Some(0.0)));
        assert!(!schedule_fields_present(None, Some(1.0)));

        assert!(start_time_in_future(1000, 999));
        assert!(!start_time_in_future(1000, 1000));
        assert!(!start_time_in_future(1000, 1001));
    }

    #[test]
    fn upload_size_classification() {
        assert_eq!(validate_upload_size(0), UploadSize::Missing);
        assert_eq!(validate_upload_size(-5), UploadSize::Missing);
        assert_eq!(validate_upload_size(1024), UploadSize::Ok);
        assert_eq!(validate_upload_size(MAX_UPLOAD_SIZE as i64), UploadSize::Ok);
        assert_eq!(
            validate_upload_size(MAX_UPLOAD_SIZE as i64 + 1),
            UploadSize::TooLarge
        );
    }

    #[test]
    fn json_extracts_string_and_number() {
        let body = r#"{"profile": "cone6_glaze", "start_time": 1700000000}"#;
        assert_eq!(json_get_str(body, "profile"), Some("cone6_glaze"));
        assert_eq!(json_get_str(body, "missing"), None);

        let tuning = r#"{ "mode":"SAFE" , "max_temp" : 200.5 }"#;
        assert_eq!(json_get_str(tuning, "mode"), Some("SAFE"));
        assert_eq!(json_get_f64(tuning, "max_temp"), Some(200.5));
    }

    #[test]
    fn json_extractor_is_panic_safe_on_garbage() {
        for body in [
            "",
            "{",
            "\"profile\"",
            "{\"profile\":",
            "{\"profile\": \"unterminated",
            "{\"max_temp\": }",
            "not json at all",
            "{\"profile\":\"\\",
        ] {
            // Must not panic; just returns None.
            let _ = json_get_str(body, "profile");
            let _ = json_get_f64(body, "max_temp");
        }
        assert_eq!(
            json_get_str("{\"profile\": \"unterminated", "profile"),
            None
        );
        assert_eq!(json_get_str("{\"a\":\"b\"}", "profile"), None);
    }

    #[test]
    fn json_number_without_value_is_none() {
        assert_eq!(json_get_f64(r#"{"max_temp": }"#, "max_temp"), None);
        assert_eq!(json_get_str(r#"{"max_temp": 5}"#, "max_temp"), None);
    }
}

#[cfg(test)]
mod paging_tests {
    use super::*;
    use std::string::{String, ToString};
    use std::vec::Vec;

    /// A fake directory: `(name, size, modified)` in iteration order.
    type Dir = Vec<(String, u64, u64)>;

    fn dir_of(n: usize) -> Dir {
        (0..n)
            .map(|i| (std::format!("log_{i:04}.csv"), 100 + i as u64, 1_000 + i as u64))
            .collect()
    }

    /// Render one page exactly as the handler does: the same pager loop, the same
    /// writers; also counts the directory scans it cost.
    fn render_page(dir: &Dir, offset: usize) -> (String, usize) {
        let mut pager = FilePager::new(offset);
        let mut batch = FileBatch::new();
        let mut body = String::new();
        write_file_list_head(&mut body, Directory::Logs).unwrap();
        let mut count = 0;
        let mut scans = 0;
        let next = loop {
            pager.fill(
                |f| {
                    scans += 1;
                    for (n, s, m) in dir {
                        f(n, *s, *m);
                    }
                },
                &mut batch,
            );
            for e in batch.entries() {
                if count > 0 {
                    body.push(',');
                }
                write_file_entry(&mut body, e).unwrap();
                count += 1;
            }
            if let Some(next) = pager.finished() {
                break next;
            }
        };
        write_file_list_tail(&mut body, count, pager.offset(), next).unwrap();
        (body, scans)
    }

    /// Pull every name out of a rendered body.
    fn names(body: &str) -> Vec<String> {
        body.split("\"name\":\"")
            .skip(1)
            .map(|s| s.split('"').next().unwrap().to_string())
            .collect()
    }

    /// Follow `next_offset` like the web client until `complete`.
    fn walk(dir: &Dir) -> (Vec<String>, usize) {
        let mut all = Vec::new();
        let mut offset = 0;
        let mut pages = 0;
        loop {
            let (body, _) = render_page(dir, offset);
            pages += 1;
            all.extend(names(&body));
            match json_get_number(&body, "next_offset") {
                Some(n) => offset = n.parse().unwrap(),
                None => {
                    assert!(body.contains("\"complete\":true"), "{body}");
                    return (all, pages);
                }
            }
            assert!(pages < 100, "paging must terminate");
        }
    }

    #[test]
    fn small_directory_is_one_complete_page_in_the_old_format() {
        let (body, scans) = render_page(&dir_of(2), 0);
        assert_eq!(
            body,
            "{\"directory\":\"logs\",\"files\":[\
{\"name\":\"log_0000.csv\",\"size\":100,\"modified\":1000},\
{\"name\":\"log_0001.csv\",\"size\":101,\"modified\":1001}],\
\"count\":2,\"offset\":0,\"next_offset\":null,\"complete\":true}"
        );
        assert_eq!(scans, 1);
    }

    #[test]
    fn empty_directory_is_a_complete_empty_page() {
        let (body, _) = render_page(&Dir::new(), 0);
        assert!(body.contains("\"files\":[]"));
        assert!(body.contains("\"count\":0"));
        assert!(body.contains("\"complete\":true"));
    }

    #[test]
    fn every_size_pages_back_to_the_full_listing_in_order() {
        // Boundaries around one batch, one page and several pages.
        for n in [
            0, 1, 7, 8, 9, 31, 32, 33, 40, 63, 64, 65, 96, 97, 200,
        ] {
            let dir = dir_of(n);
            let want: Vec<String> = dir.iter().map(|e| e.0.clone()).collect();
            let (got, pages) = walk(&dir);
            assert_eq!(got, want, "n={n}");
            // No phantom trailing page: ceil(n / FILE_PAGE), minimum one.
            assert_eq!(pages, n.div_ceil(FILE_PAGE).max(1), "n={n}");
        }
    }

    #[test]
    fn the_old_truncation_size_is_now_complete() {
        // 19-25 logs used to be the arena's ceiling; 30 must come back whole.
        let (got, _) = walk(&dir_of(30));
        assert_eq!(got.len(), 30);
    }

    #[test]
    fn full_page_says_where_the_next_one_starts() {
        let (body, _) = render_page(&dir_of(40), 0);
        assert!(body.contains("\"count\":32"));
        assert!(body.contains("\"next_offset\":32,\"complete\":false"));
        let (body, _) = render_page(&dir_of(40), 32);
        assert!(body.contains("\"count\":8"));
        assert!(body.contains("\"offset\":32"));
        assert!(body.contains("\"next_offset\":null,\"complete\":true"));
    }

    #[test]
    fn page_costs_one_scan_per_batch() {
        let (_, scans) = render_page(&dir_of(100), 0);
        assert_eq!(scans, FILE_PAGE / FILE_BATCH);
    }

    #[test]
    fn offset_past_the_end_is_an_empty_complete_page() {
        let (body, _) = render_page(&dir_of(5), 50);
        assert!(body.contains("\"files\":[]"));
        assert!(body.contains("\"next_offset\":null,\"complete\":true"));
        // usize::MAX must not overflow the window arithmetic.
        let (body, _) = render_page(&dir_of(5), usize::MAX);
        assert!(body.contains("\"complete\":true"));
    }

    #[test]
    fn over_long_name_is_skipped_but_keeps_its_position() {
        let mut dir = dir_of(3);
        dir[1].0 = "x".repeat(FILE_NAME_CAP + 1);
        let (got, _) = walk(&dir);
        assert_eq!(got, ["log_0000.csv", "log_0002.csv"]);
        // The name that exactly fits is kept.
        dir[1].0 = "y".repeat(FILE_NAME_CAP);
        assert_eq!(walk(&dir).0.len(), 3);
    }

    #[test]
    fn query_u64_reads_the_named_number() {
        assert_eq!(query_u64("offset=32", "offset"), Some(32));
        assert_eq!(query_u64("a=1&since=18446744073709551615", "since"), Some(u64::MAX));
        assert_eq!(query_u64("since=7&since=9", "since"), Some(7));
        assert_eq!(query_u64("since=x&since=9", "since"), Some(9));
        assert_eq!(query_u64("since=", "since"), None);
        assert_eq!(query_u64("since=-1", "since"), None);
        assert_eq!(query_u64("since=1.5", "since"), None);
        assert_eq!(query_u64("sincere=5", "since"), None);
        assert_eq!(query_u64("", "since"), None);
        assert_eq!(query_u64("since", "since"), None);
    }
}

#[cfg(test)]
mod diag_dir_tests {
    use super::*;

    #[test]
    fn parses_diag_directory() {
        assert_eq!(Directory::parse("diag"), Some(Directory::Diag));
        assert_eq!(Directory::Diag.as_str(), "diag");
    }
}

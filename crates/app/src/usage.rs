//! Agent usage statistics built from the agents' own local transcripts.
//!
//! Claude Code writes `~/.claude/projects/**/*.jsonl` and Codex writes
//! `~/.codex/sessions/**/*.jsonl`. [`scan`] reads them line by line and keeps
//! only compact hour buckets and session spans; [`Store::summary`] turns those
//! into what the dashboard shows for one range. Nothing here runs unless the
//! caller asks for it.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

/// Claude gaps longer than this between two transcript lines are idle time.
const MAX_GAP_MS: i64 = 5 * 60 * 1000;
/// Bumped whenever the cached aggregate format or its meaning changes.
/// Bumped whenever parsing changes, so cached files are read again.
const CACHE_VERSION: u32 = 2;
const DAY_SECS: i64 = 86_400;

/// Which coding agent produced a transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AgentKind {
    Claude,
    Codex,
}

impl AgentKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// The company behind a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Anthropic,
    OpenAI,
    Google,
    Other,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic",
            Self::OpenAI => "OpenAI",
            Self::Google => "Google",
            Self::Other => "Other",
        }
    }
}

/// The dashboard's range picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Days7,
    Days30,
    Days90,
    All,
}

impl Range {
    fn days(self) -> Option<i64> {
        match self {
            Self::Days7 => Some(7),
            Self::Days30 => Some(30),
            Self::Days90 => Some(90),
            Self::All => None,
        }
    }
}

/// The four card totals of a period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub input: u64,
    pub output: u64,
    pub tasks: u64,
    pub agent_secs: u64,
}

/// One local day of the range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DayPoint {
    /// Days since the epoch, in local time.
    pub day: i64,
    pub input: u64,
    pub output: u64,
    pub turns: u64,
    pub tasks: u64,
    pub agent_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRow {
    /// Display name, e.g. "Opus 5.5".
    pub name: String,
    pub provider: Provider,
    pub input: u64,
    pub output: u64,
    pub tasks: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRow {
    pub agent: AgentKind,
    pub input: u64,
    pub output: u64,
    pub agent_secs: u64,
}

/// Everything the dashboard shows for one range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Input tokens, cache writes and reads included.
    pub input: u64,
    /// The part of `input` read from the cache.
    pub cached: u64,
    pub output: u64,
    pub turns: u64,
    pub tasks: u64,
    pub agent_secs: u64,
    /// Most sessions whose first-to-last line spans overlap at one moment.
    pub max_concurrent: u32,
    /// The previous period of the same length; `None` for [`Range::All`].
    pub previous: Option<Totals>,
    /// One point per local day of the range, oldest first, empty days included.
    pub daily: Vec<DayPoint>,
    /// Turns by local weekday (0 = Monday) and hour.
    pub heat: [[u32; 24]; 7],
    /// Sorted by input, largest first.
    pub models: Vec<ModelRow>,
    /// Sorted by input, largest first.
    pub agents: Vec<AgentRow>,
    /// The oldest local day of the range that has any activity.
    pub first_day: Option<i64>,
    pub days_with_activity: u32,
}

/// Usage of one model in one UTC hour of one transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Bucket {
    /// Hours since the epoch, UTC.
    hour: i64,
    /// Raw model id; empty when the line came before any model was known.
    model: String,
    input: u64,
    cached: u64,
    output: u64,
    turns: u64,
    tasks: u64,
    agent_ms: u64,
}

/// The aggregate of one transcript file, as kept in memory and in the cache.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileAgg {
    path: String,
    size: u64,
    mtime_ns: u64,
    agent: AgentKind,
    buckets: Vec<Bucket>,
    /// First and last timestamp in the file, milliseconds since the epoch.
    span: Option<(i64, i64)>,
}

#[derive(Debug, Deserialize)]
struct CacheFile {
    version: u32,
    files: Vec<FileAgg>,
}

#[derive(Serialize)]
struct CacheRef<'a> {
    version: u32,
    files: &'a [FileAgg],
}

/// Compact per-file aggregates of every transcript found by [`scan`].
#[derive(Debug, Default)]
pub struct Store {
    utc_offset_secs: i64,
    files: Vec<FileAgg>,
    files_read: usize,
}

#[derive(Default)]
struct Acc {
    input: u64,
    cached: u64,
    output: u64,
    turns: u64,
    tasks: u64,
    agent_ms: u64,
}

impl Acc {
    fn add(&mut self, b: &Bucket) {
        self.input += b.input;
        self.cached += b.cached;
        self.output += b.output;
        self.turns += b.turns;
        self.tasks += b.tasks;
        self.agent_ms += b.agent_ms;
    }

    fn is_active(&self) -> bool {
        self.input + self.output + self.turns + self.tasks + self.agent_ms > 0
    }
}

impl Store {
    /// How many transcript files the scan had to read (the rest came from the cache).
    #[allow(dead_code, reason = "used by the cache tests; handy for diagnostics")]
    pub fn files_read(&self) -> usize {
        self.files_read
    }

    pub fn summary(&self, range: Range, now_utc_secs: i64) -> Summary {
        let offset = self.utc_offset_secs;
        let local_day = |hour: i64| (hour * 3600 + offset).div_euclid(DAY_SECS);
        let today = (now_utc_secs + offset).div_euclid(DAY_SECS);
        let oldest = self
            .buckets()
            .map(|(_, b)| local_day(b.hour))
            .min()
            .unwrap_or(today)
            .min(today);
        let start = range.days().map_or(oldest, |n| today - n + 1);
        let len = usize::try_from(today - start + 1).unwrap_or(1);
        let prev_start = range.days().map(|n| start - n);

        let mut summary = Summary {
            daily: (start..=today)
                .map(|day| DayPoint {
                    day,
                    ..DayPoint::default()
                })
                .collect(),
            ..Summary::default()
        };
        let mut days: Vec<Acc> = (0..len).map(|_| Acc::default()).collect();
        let mut total = Acc::default();
        let mut prev = Acc::default();
        let mut models: HashMap<String, (Provider, Acc)> = HashMap::new();
        let mut agents: BTreeMap<AgentKind, Acc> = BTreeMap::new();

        for (agent, b) in self.buckets() {
            let day = local_day(b.hour);
            if prev_start.is_some_and(|p| (p..start).contains(&day)) {
                prev.add(b);
            }
            let Some(index) = day
                .checked_sub(start)
                .and_then(|i| usize::try_from(i).ok())
                .filter(|&i| i < len)
            else {
                continue;
            };
            days[index].add(b);
            total.add(b);
            agents.entry(agent).or_default().add(b);
            if !b.model.is_empty() {
                models
                    .entry(display_model(&b.model))
                    .or_insert_with(|| (provider_of(&b.model), Acc::default()))
                    .1
                    .add(b);
            }
            // Day 0 of the epoch was a Thursday (weekday 3 when Monday is 0).
            let weekday = to_index((day + 3).rem_euclid(7));
            let hour = to_index((b.hour * 3600 + offset).rem_euclid(DAY_SECS) / 3600);
            let cell = &mut summary.heat[weekday][hour];
            *cell = cell.saturating_add(u32::try_from(b.turns).unwrap_or(u32::MAX));
        }

        for (point, acc) in summary.daily.iter_mut().zip(&days) {
            point.input = acc.input;
            point.output = acc.output;
            point.turns = acc.turns;
            point.tasks = acc.tasks;
            point.agent_secs = acc.agent_ms / 1000;
        }
        summary.first_day = summary
            .daily
            .iter()
            .zip(&days)
            .find(|(_, acc)| acc.is_active())
            .map(|(point, _)| point.day);
        summary.days_with_activity =
            u32::try_from(days.iter().filter(|acc| acc.is_active()).count()).unwrap_or(u32::MAX);

        summary.input = total.input;
        summary.cached = total.cached;
        summary.output = total.output;
        summary.turns = total.turns;
        summary.tasks = total.tasks;
        summary.agent_secs = total.agent_ms / 1000;
        summary.previous = prev_start.map(|_| Totals {
            input: prev.input,
            output: prev.output,
            tasks: prev.tasks,
            agent_secs: prev.agent_ms / 1000,
        });

        summary.models = model_rows(models);
        summary.agents = agent_rows(agents);

        let first_hour = (start * DAY_SECS - offset).div_euclid(3600);
        let end_hour = ((today + 1) * DAY_SECS - offset).div_euclid(3600);
        summary.max_concurrent = max_in_one_hour(&self.files, first_hour, end_hour);
        summary
    }

    fn buckets(&self) -> impl Iterator<Item = (AgentKind, &Bucket)> {
        self.files
            .iter()
            .flat_map(|f| f.buckets.iter().map(move |b| (f.agent, b)))
    }
}

fn model_rows(models: HashMap<String, (Provider, Acc)>) -> Vec<ModelRow> {
    let mut rows: Vec<ModelRow> = models
        .into_iter()
        .filter(|(_, (_, acc))| acc.input + acc.output + acc.tasks > 0)
        .map(|(name, (provider, acc))| ModelRow {
            name,
            provider,
            input: acc.input,
            output: acc.output,
            tasks: acc.tasks,
        })
        .collect();
    rows.sort_by(|a, b| b.input.cmp(&a.input).then_with(|| a.name.cmp(&b.name)));
    rows
}

fn agent_rows(agents: BTreeMap<AgentKind, Acc>) -> Vec<AgentRow> {
    let mut rows: Vec<AgentRow> = agents
        .into_iter()
        .filter(|(_, acc)| acc.is_active())
        .map(|(agent, acc)| AgentRow {
            agent,
            input: acc.input,
            output: acc.output,
            agent_secs: acc.agent_ms / 1000,
        })
        .collect();
    rows.sort_by(|a, b| b.input.cmp(&a.input).then_with(|| a.agent.cmp(&b.agent)));
    rows
}

fn to_index(n: i64) -> usize {
    usize::try_from(n).unwrap_or(0)
}

/// Most sessions (files) with activity inside one same hour of the window
/// `[first_hour, end_hour)`. A session's first..last span is not used: long
/// transcripts would overlap everything.
fn max_in_one_hour(files: &[FileAgg], first_hour: i64, end_hour: i64) -> u32 {
    let mut per_hour: HashMap<i64, u32> = HashMap::new();
    for file in files {
        let mut hours: Vec<i64> = file
            .buckets
            .iter()
            .filter(|b| {
                (first_hour..end_hour).contains(&b.hour)
                    && (b.turns > 0 || b.tasks > 0 || b.input > 0 || b.output > 0)
            })
            .map(|b| b.hour)
            .collect();
        hours.sort_unstable();
        hours.dedup();
        for hour in hours {
            *per_hour.entry(hour).or_default() += 1;
        }
    }
    per_hour.into_values().max().unwrap_or(0)
}

/// Reads every transcript under `home`, reusing cached aggregates of files whose
/// path, size and modification time did not change. Blocking.
pub fn scan(home: &Path, cache_path: Option<&Path>, utc_offset_secs: i64) -> Store {
    let loaded = cache_path.and_then(read_cache);
    let cache_was_valid = loaded.is_some();
    let mut cached: HashMap<String, FileAgg> = loaded
        .map(|files| files.into_iter().map(|f| (f.path.clone(), f)).collect())
        .unwrap_or_default();

    let mut store = Store {
        utc_offset_secs,
        ..Store::default()
    };
    let roots = [
        (home.join(".claude").join("projects"), AgentKind::Claude),
        (home.join(".codex").join("sessions"), AgentKind::Codex),
    ];
    for (root, agent) in roots {
        let mut paths = Vec::new();
        collect_jsonl(&root, &mut paths);
        paths.sort();
        for path in paths {
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let key = path.to_string_lossy().into_owned();
            let size = meta.len();
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
            if let Some(hit) = cached.remove(&key)
                && hit.size == size
                && hit.mtime_ns == mtime_ns
                && hit.agent == agent
            {
                store.files.push(hit);
                continue;
            }
            let Ok(file) = File::open(&path) else {
                continue;
            };
            let reader = BufReader::new(file);
            let (buckets, span) = match agent {
                AgentKind::Claude => parse_claude(reader),
                AgentKind::Codex => parse_codex(reader),
            };
            store.files_read += 1;
            store.files.push(FileAgg {
                path: key,
                size,
                mtime_ns,
                agent,
                buckets,
                span,
            });
        }
    }

    let stale = !cached.is_empty();
    if let Some(cache_path) = cache_path
        && (store.files_read > 0 || stale || !cache_was_valid)
    {
        // A failed write only costs a re-read next time.
        let _ = write_cache(cache_path, &store.files);
    }
    store
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // `file_type` does not follow symlinks, so link loops cannot recurse.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            collect_jsonl(&path, out);
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
            out.push(path);
        }
    }
}

fn read_cache(path: &Path) -> Option<Vec<FileAgg>> {
    let text = fs::read_to_string(path).ok()?;
    let cache: CacheFile = serde_json::from_str(&text).ok()?;
    (cache.version == CACHE_VERSION).then_some(cache.files)
}

fn write_cache(path: &Path, files: &[FileAgg]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(&CacheRef {
        version: CACHE_VERSION,
        files,
    })?;
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp.{}", std::process::id()));
    let tmp = path.with_file_name(name);
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = options.open(&tmp).and_then(|mut file| {
        file.write_all(&json)?;
        file.sync_all()
    });
    if let Err(err) = result.and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Hour buckets of one file, keyed by UTC hour and raw model id.
#[derive(Default)]
struct Buckets {
    map: HashMap<(i64, String), Bucket>,
    span: Option<(i64, i64)>,
}

impl Buckets {
    fn at(&mut self, ms: i64, model: &str) -> &mut Bucket {
        let hour = ms.div_euclid(3_600_000);
        self.map
            .entry((hour, model.to_owned()))
            .or_insert_with(|| Bucket {
                hour,
                model: model.to_owned(),
                ..Bucket::default()
            })
    }

    fn seen(&mut self, ms: i64) {
        self.span = Some(self.span.map_or((ms, ms), |(a, b)| (a.min(ms), b.max(ms))));
    }

    fn finish(self) -> (Vec<Bucket>, Option<(i64, i64)>) {
        let mut buckets: Vec<Bucket> = self.map.into_values().collect();
        buckets.sort_by(|a, b| a.hour.cmp(&b.hour).then_with(|| a.model.cmp(&b.model)));
        (buckets, self.span)
    }
}

/// What a message's `content` says about the line: a typed prompt or anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Content {
    Prompt,
    Other,
}

impl<'de> Deserialize<'de> for Content {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ContentVisitor)
    }
}

struct ContentVisitor;

#[derive(Deserialize)]
struct ContentItem {
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl<'de> Visitor<'de> for ContentVisitor {
    type Value = Content;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("message content")
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Content, E> {
        Ok(Content::Prompt)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Content, A::Error> {
        let (mut text, mut tool_result) = (false, false);
        while let Some(item) = seq.next_element::<ContentItem>()? {
            match item.kind.as_deref() {
                Some("text") => text = true,
                Some("tool_result") => tool_result = true,
                _ => {}
            }
        }
        Ok(if text && !tool_result {
            Content::Prompt
        } else {
            Content::Other
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Content, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Content::Other)
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Content, E> {
        Ok(Content::Other)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Content, E> {
        Ok(Content::Other)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Content, E> {
        Ok(Content::Other)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Content, E> {
        Ok(Content::Other)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Content, E> {
        Ok(Content::Other)
    }
}

#[derive(Deserialize)]
struct ClaudeLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    id: Option<String>,
    model: Option<String>,
    usage: Option<ClaudeUsage>,
    content: Option<Content>,
}

// Field names mirror the transcript JSON.
#[allow(clippy::struct_field_names)]
#[derive(Clone, Copy, Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

/// Claude Code transcript: assistant usage deduplicated by message id, prompts
/// as tasks, and the short gaps between lines as agent time.
fn parse_claude(reader: impl BufRead) -> (Vec<Bucket>, Option<(i64, i64)>) {
    let mut out = Buckets::default();
    // Message id to (timestamp, model, usage); the last line of an id wins.
    let mut messages: HashMap<String, (i64, String, ClaudeUsage)> = HashMap::new();
    let mut anonymous: Vec<(i64, String, ClaudeUsage)> = Vec::new();
    let mut pending_tasks: Vec<i64> = Vec::new();
    let mut model = String::new();
    let mut last_ms: Option<i64> = None;

    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        if !line.contains("\"timestamp\"") {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<ClaudeLine>(&line) else {
            continue;
        };
        let Some(ms) = parsed.timestamp.as_deref().and_then(parse_rfc3339_ms) else {
            continue;
        };
        out.seen(ms);
        if let Some(prev) = last_ms {
            let gap = ms - prev;
            if gap > 0 && gap <= MAX_GAP_MS {
                out.at(ms, &model).agent_ms += gap.unsigned_abs();
            }
        }
        last_ms = Some(ms);

        let Some(message) = parsed.message else {
            continue;
        };
        match parsed.kind.as_deref() {
            Some("user") if message.content == Some(Content::Prompt) => pending_tasks.push(ms),
            Some("assistant") => {
                let (Some(name), Some(usage)) = (message.model, message.usage) else {
                    continue;
                };
                // Claude Code writes local notices as "<synthetic>" messages.
                if name == "<synthetic>" {
                    continue;
                }
                for task in pending_tasks.drain(..) {
                    out.at(task, &name).tasks += 1;
                }
                model.clone_from(&name);
                match message.id {
                    Some(id) => {
                        messages.insert(id, (ms, name, usage));
                    }
                    None => anonymous.push((ms, name, usage)),
                }
            }
            _ => {}
        }
    }
    for task in pending_tasks {
        out.at(task, &model).tasks += 1;
    }
    for (ms, name, usage) in messages.into_values().chain(anonymous) {
        let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
        let bucket = out.at(ms, &name);
        bucket.input += usage.input_tokens.unwrap_or(0)
            + usage.cache_creation_input_tokens.unwrap_or(0)
            + cache_read;
        bucket.cached += cache_read;
        bucket.output += usage.output_tokens.unwrap_or(0);
        bucket.turns += 1;
    }
    out.finish()
}

#[derive(Deserialize)]
struct CodexLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    payload: Option<CodexPayload>,
}

#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    model: Option<String>,
    info: Option<CodexInfo>,
    duration_ms: Option<u64>,
    /// Newer Codex versions log prompts as completed `UserMessage` items.
    item: Option<CodexItem>,
}

#[derive(Deserialize)]
struct CodexItem {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct CodexInfo {
    last_token_usage: Option<CodexUsage>,
}

// Field names mirror the transcript JSON.
#[allow(clippy::struct_field_names)]
#[derive(Deserialize)]
struct CodexUsage {
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

const CODEX_MARKERS: [&str; 6] = [
    "\"item_completed\"",
    "\"turn_context\"",
    "\"token_count\"",
    "\"user_message\"",
    "\"task_complete\"",
    "\"turn_aborted\"",
];

/// Codex rollout: one turn per `token_count` event, the model from the latest
/// `turn_context`, tasks from `user_message` (or, in newer versions that do
/// not write it, from completed `UserMessage` items) and time from turn
/// durations.
fn parse_codex(reader: impl BufRead) -> (Vec<Bucket>, Option<(i64, i64)>) {
    let mut out = Buckets::default();
    let mut model = String::new();
    let mut user_messages = 0u64;
    let mut item_prompts: Vec<(i64, String)> = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        if !CODEX_MARKERS.iter().any(|marker| line.contains(marker)) {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<CodexLine>(&line) else {
            continue;
        };
        let (Some(ms), Some(payload)) = (
            parsed.timestamp.as_deref().and_then(parse_rfc3339_ms),
            parsed.payload,
        ) else {
            continue;
        };
        out.seen(ms);
        match (parsed.kind.as_deref(), payload.kind.as_deref()) {
            (Some("turn_context"), _) => {
                if let Some(name) = payload.model {
                    model = name;
                }
            }
            (Some("event_msg"), Some("token_count")) => {
                let Some(usage) = payload.info.and_then(|i| i.last_token_usage) else {
                    continue;
                };
                let bucket = out.at(ms, &model);
                bucket.input += usage.input_tokens.unwrap_or(0);
                bucket.cached += usage.cached_input_tokens.unwrap_or(0);
                bucket.output += usage.output_tokens.unwrap_or(0);
                bucket.turns += 1;
            }
            (Some("event_msg"), Some("user_message")) => {
                user_messages += 1;
                out.at(ms, &model).tasks += 1;
            }
            (Some("event_msg"), Some("item_completed")) => {
                if payload.item.and_then(|item| item.kind).as_deref() == Some("UserMessage") {
                    item_prompts.push((ms, model.clone()));
                }
            }
            (Some("event_msg"), Some("task_complete" | "turn_aborted")) => {
                out.at(ms, &model).agent_ms += payload.duration_ms.unwrap_or(0);
            }
            _ => {}
        }
    }
    // Only one of the two prompt records counts, so a file never doubles.
    if user_messages == 0 {
        for (ms, model) in item_prompts {
            out.at(ms, &model).tasks += 1;
        }
    }
    out.finish()
}

/// The local UTC offset in seconds, from `date +%z`; 0 when that fails.
/// DST changes after this call are ignored.
pub fn local_utc_offset() -> i64 {
    std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| parse_offset(&text))
        .unwrap_or(0)
}

/// Parses `+HHMM`, `-HHMM` or `+HH:MM` into seconds east of UTC.
fn parse_offset(s: &str) -> Option<i64> {
    let s = s.trim();
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = s[1..].chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// Parses an RFC 3339 timestamp (`Z` or `±HH:MM`, optional fraction) into
/// milliseconds since the epoch.
fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    if !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(range)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut i = 19;
    let mut millis = 0;
    if b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            if i - start < 3 {
                millis = millis * 10 + i64::from(b[i] - b'0');
            }
            i += 1;
        }
        let digits = i - start;
        if digits == 0 {
            return None;
        }
        for _ in digits..3 {
            millis *= 10;
        }
    }
    let offset = match s.get(i..)? {
        "Z" | "z" => 0,
        rest => parse_offset(rest).filter(|_| rest.len() == 6)?,
    };
    let days = days_from_civil(year, month, day);
    Some(((days * DAY_SECS + hour * 3600 + minute * 60 + second - offset) * 1000) + millis)
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// "claude-opus-5-5" reads "Opus 5.5"; other ids are shown as they are.
fn display_model(raw: &str) -> String {
    let Some(rest) = raw.strip_prefix("claude-") else {
        return raw.to_owned();
    };
    let mut words = Vec::new();
    let mut numbers = Vec::new();
    for part in rest.split('-') {
        if part.bytes().all(|c| c.is_ascii_digit()) && part.len() <= 2 {
            numbers.push(part);
        } else if part.len() == 8 && part.bytes().all(|c| c.is_ascii_digit()) {
            // Release date suffix.
        } else if !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphabetic()) {
            let mut chars = part.chars();
            let first = chars.next().map(|c| c.to_ascii_uppercase());
            words.push(first.into_iter().chain(chars).collect::<String>());
        } else {
            return raw.to_owned();
        }
    }
    if words.is_empty() || numbers.is_empty() {
        return raw.to_owned();
    }
    format!("{} {}", words.join(" "), numbers.join("."))
}

fn provider_of(raw: &str) -> Provider {
    let id = raw.to_ascii_lowercase();
    let b = id.as_bytes();
    if id.starts_with("claude") || ["opus", "sonnet", "haiku"].iter().any(|w| id.contains(w)) {
        Provider::Anthropic
    } else if id.starts_with("gpt")
        || id.starts_with("codex")
        || (b.first() == Some(&b'o') && b.get(1).is_some_and(u8::is_ascii_digit))
    {
        Provider::OpenAI
    } else if id.starts_with("gemini") || id.starts_with("gemma") {
        Provider::Google
    } else {
        Provider::Other
    }
}

/// Short token counts: "999", "22.9K", "61.3M", "402M", "11.6B". One decimal
/// below 100 of a unit, none above, and a trailing ".0" dropped.
pub fn compact(n: u64) -> String {
    let n = u128::from(n);
    if n < 1000 {
        return n.to_string();
    }
    for (unit, suffix) in [
        (1_000_u128, "K"),
        (1_000_000, "M"),
        (1_000_000_000, "B"),
        (1_000_000_000_000, "T"),
    ] {
        let tenths = (n * 10 + unit / 2) / unit;
        if tenths < 1000 {
            return with_tenths(tenths, suffix);
        }
        let whole = (n + unit / 2) / unit;
        if whole < 1000 || suffix == "T" {
            return format!("{whole}{suffix}");
        }
    }
    unreachable!("the last unit always returns")
}

/// Agent time: "23 min" under an hour, "9.2 h" under ten hours, "347 h" above.
pub fn hours(secs: u64) -> String {
    let secs = u128::from(secs);
    let minutes = (secs + 30) / 60;
    if minutes < 60 {
        return format!("{minutes} min");
    }
    let tenths = (secs + 180) / 360;
    if tenths < 100 {
        return with_tenths(tenths, " h");
    }
    format!("{} h", (secs + 1800) / 3600)
}

fn with_tenths(tenths: u128, suffix: &str) -> String {
    if tenths.is_multiple_of(10) {
        format!("{}{suffix}", tenths / 10)
    } else {
        format!("{}.{}{suffix}", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::PathBuf;

    /// 2026-11-20T10:00:00Z, a Friday.
    const BASE: i64 = 1_795_168_800;
    /// Local day of 2026-11-20 with a zero offset.
    const BASE_DAY: i64 = 20_777;
    /// 2026-11-28T12:00:00Z.
    const NOW: i64 = 1_795_867_200;

    struct TempHome(PathBuf);

    impl TempHome {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("my-terminal-usage-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, rel: &str, lines: &[Value]) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut text = String::new();
            for line in lines {
                text.push_str(&line.to_string());
                text.push('\n');
            }
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn ts(secs: i64) -> String {
        // Seconds since BASE, rendered without chrono for the fixtures.
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.123Z",
            rem / 3600,
            rem % 3600 / 60,
            rem % 60
        )
    }

    fn civil_from_days(z: i64) -> (i64, i64, i64) {
        let z = z + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (if m <= 2 { y + 1 } else { y }, m, d)
    }

    fn assistant(at: i64, id: &str, model: &str, usage: [u64; 4]) -> Value {
        json!({
            "type": "assistant",
            "timestamp": ts(at),
            "message": {
                "id": id,
                "model": model,
                "role": "assistant",
                "content": [{"type": "text", "text": "ok"}],
                "usage": {
                    "input_tokens": usage[0],
                    "cache_creation_input_tokens": usage[1],
                    "cache_read_input_tokens": usage[2],
                    "output_tokens": usage[3]
                }
            }
        })
    }

    fn user(at: i64, content: &Value) -> Value {
        json!({
            "type": "user",
            "timestamp": ts(at),
            "message": {"role": "user", "content": content}
        })
    }

    fn codex_context(at: i64, model: &str) -> Value {
        json!({"timestamp": ts(at), "type": "turn_context", "payload": {"model": model, "cwd": "/x"}})
    }

    fn codex_event(at: i64, payload: &Value) -> Value {
        json!({"timestamp": ts(at), "type": "event_msg", "payload": payload})
    }

    fn codex_tokens(at: i64, input: u64, cached: u64, output: u64) -> Value {
        codex_event(
            at,
            &json!({
                "type": "token_count",
                "info": {
                    "total_token_usage": {"input_tokens": 999_999, "cached_input_tokens": 0, "output_tokens": 999_999},
                    "last_token_usage": {"input_tokens": input, "cached_input_tokens": cached, "output_tokens": output}
                }
            }),
        )
    }

    fn summary_of(home: &TempHome, range: Range) -> Summary {
        scan(&home.0, None, 0).summary(range, NOW)
    }

    #[test]
    fn claude_counts_each_message_once_and_sums_input() {
        let home = TempHome::new("claude-dedupe");
        home.write(
            ".claude/projects/p/a.jsonl",
            &[
                assistant(BASE, "m1", "claude-opus-5-5", [1, 1, 1, 1]),
                assistant(BASE + 1, "m1", "claude-opus-5-5", [2, 10, 100, 7]),
                assistant(BASE + 2, "m2", "claude-opus-5-5", [3, 0, 0, 5]),
            ],
        );
        let s = summary_of(&home, Range::Days30);
        assert_eq!(s.input, 2 + 10 + 100 + 3);
        assert_eq!(s.cached, 100);
        assert_eq!(s.output, 12);
        assert_eq!(s.turns, 2);
        assert_eq!(
            s.models,
            vec![ModelRow {
                name: "Opus 5.5".into(),
                provider: Provider::Anthropic,
                input: 115,
                output: 12,
                tasks: 0
            }]
        );
    }

    #[test]
    fn claude_tasks_are_real_prompts_only() {
        let home = TempHome::new("claude-tasks");
        home.write(
            ".claude/projects/p/a.jsonl",
            &[
                user(BASE, &json!("fix the bug")),
                user(BASE + 1, &json!([{"type": "text", "text": "look"}, {"type": "image"}])),
                user(
                    BASE + 2,
                    &json!([{"type": "tool_result", "content": "x"}, {"type": "text", "text": "y"}]),
                ),
                user(BASE + 3, &json!([{"type": "tool_result", "content": "x"}])),
                assistant(BASE + 4, "m1", "claude-sonnet-4-5-20250929", [1, 0, 0, 1]),
            ],
        );
        let s = summary_of(&home, Range::Days30);
        assert_eq!(s.tasks, 2);
        assert_eq!(s.models[0].name, "Sonnet 4.5");
        assert_eq!(s.models[0].tasks, 2);
    }

    #[test]
    fn claude_agent_time_skips_long_idle_gaps_and_reads_subagents() {
        let home = TempHome::new("claude-time");
        home.write(
            ".claude/projects/p/a.jsonl",
            &[
                user(BASE, &json!("go")),
                assistant(BASE + 60, "m1", "claude-opus-5-5", [1, 0, 0, 1]),
                assistant(BASE + 120, "m2", "claude-opus-5-5", [1, 0, 0, 1]),
                user(BASE + 120 + 7200, &json!("again")),
                assistant(BASE + 180 + 7200, "m3", "claude-opus-5-5", [1, 0, 0, 1]),
            ],
        );
        home.write(
            ".claude/projects/p/s/subagents/agent-1.jsonl",
            &[
                user(BASE, &json!("sub task")),
                assistant(BASE + 300, "s1", "claude-haiku-4-5", [5, 0, 0, 1]),
            ],
        );
        let s = summary_of(&home, Range::Days30);
        assert_eq!(s.agent_secs, 180 + 300);
        assert_eq!(s.turns, 4);
        assert_eq!(s.input, 3 + 5);
        assert_eq!(s.tasks, 3);
        assert_eq!(s.agents.len(), 1);
        assert_eq!(s.agents[0].agent, AgentKind::Claude);
        assert_eq!(s.agents[0].agent_secs, 480);
    }

    #[test]
    fn newer_codex_prompts_come_from_completed_user_message_items() {
        let home = TempHome::new("codex-items");
        let prompt = |at: i64| {
            codex_event(
                at,
                &json!({"type": "item_completed", "item": {"type": "UserMessage", "id": "u", "content": []}}),
            )
        };
        let agent_item = codex_event(
            BASE + 3,
            &json!({"type": "item_completed", "item": {"type": "AgentMessage", "id": "a"}}),
        );
        home.write(
            ".codex/sessions/2026/11/20/rollout-new.jsonl",
            &[
                codex_context(BASE, "gpt-6-sol"),
                prompt(BASE + 1),
                codex_tokens(BASE + 2, 10, 0, 1),
                agent_item,
                prompt(BASE + 4),
            ],
        );
        // A rollout with both kinds counts its `user_message` events only.
        home.write(
            ".codex/sessions/2026/11/20/rollout-both.jsonl",
            &[
                codex_context(BASE, "gpt-6-sol"),
                codex_event(BASE + 1, &json!({"type": "user_message", "message": "hi"})),
                prompt(BASE + 1),
            ],
        );
        let s = summary_of(&home, Range::Days30);
        assert_eq!(s.tasks, 3);
    }

    #[test]
    fn codex_turns_tasks_models_and_time() {
        let home = TempHome::new("codex");
        home.write(
            ".codex/sessions/2026/11/20/rollout-a.jsonl",
            &[
                json!({"timestamp": ts(BASE), "type": "session_meta", "payload": {"id": "x"}}),
                codex_context(BASE, "gpt-6-sol"),
                codex_event(BASE + 1, &json!({"type": "user_message", "message": "hi"})),
                codex_event(BASE + 2, &json!({"type": "token_count", "info": null})),
                codex_tokens(BASE + 3, 100, 80, 7),
                codex_event(
                    BASE + 4,
                    &json!({"type": "task_complete", "duration_ms": 4_000}),
                ),
                codex_context(BASE + 10, "o4-mini"),
                codex_event(
                    BASE + 11,
                    &json!({"type": "user_message", "message": "more"}),
                ),
                codex_tokens(BASE + 12, 50, 0, 3),
                codex_event(
                    BASE + 13,
                    &json!({"type": "turn_aborted", "duration_ms": 6_500}),
                ),
            ],
        );
        let s = summary_of(&home, Range::Days30);
        assert_eq!((s.input, s.cached, s.output), (150, 80, 10));
        assert_eq!((s.turns, s.tasks, s.agent_secs), (2, 2, 10));
        assert_eq!(
            s.models,
            vec![
                ModelRow {
                    name: "gpt-6-sol".into(),
                    provider: Provider::OpenAI,
                    input: 100,
                    output: 7,
                    tasks: 1
                },
                ModelRow {
                    name: "o4-mini".into(),
                    provider: Provider::OpenAI,
                    input: 50,
                    output: 3,
                    tasks: 1
                },
            ]
        );
        assert_eq!(
            s.agents,
            vec![AgentRow {
                agent: AgentKind::Codex,
                input: 150,
                output: 10,
                agent_secs: 10
            }]
        );
    }

    #[test]
    fn models_without_tokens_or_tasks_are_not_listed() {
        let home = TempHome::new("idle-model");
        home.write(
            ".codex/sessions/a.jsonl",
            &[
                codex_context(BASE, "gpt-idle"),
                codex_event(
                    BASE + 1,
                    &json!({"type": "task_complete", "duration_ms": 60_000}),
                ),
            ],
        );
        let s = summary_of(&home, Range::Days30);
        assert_eq!(s.models, Vec::new());
        assert_eq!(s.agent_secs, 60);
        assert_eq!(s.agents.len(), 1);
    }

    #[test]
    fn daily_points_cover_the_whole_range_with_previous_totals() {
        let home = TempHome::new("ranges");
        let day = 86_400;
        home.write(
            ".claude/projects/p/a.jsonl",
            &[
                // Previous 7-day period (2026-11-15).
                user(BASE - 5 * day, &json!("old")),
                assistant(BASE - 5 * day + 1, "old", "claude-opus-5-5", [40, 0, 0, 4]),
                // Current period: 2026-11-22 and 2026-11-24.
                user(BASE + 2 * day, &json!("a")),
                assistant(BASE + 2 * day + 1, "a", "claude-opus-5-5", [10, 0, 0, 1]),
                assistant(BASE + 4 * day, "b", "claude-opus-5-5", [20, 0, 0, 2]),
            ],
        );
        let store = scan(&home.0, None, 0);
        let s = store.summary(Range::Days7, NOW);
        assert_eq!(s.daily.len(), 7);
        assert_eq!(s.daily[0].day, BASE_DAY + 2);
        assert_eq!(s.daily[6].day, BASE_DAY + 8);
        assert_eq!(s.daily[0].input, 10);
        assert_eq!(s.daily[1].input, 0);
        assert_eq!(s.daily[2].input, 20);
        assert_eq!(s.days_with_activity, 2);
        assert_eq!(s.first_day, Some(BASE_DAY + 2));
        assert_eq!((s.input, s.tasks), (30, 1));
        assert_eq!(
            s.previous,
            Some(Totals {
                input: 40,
                output: 4,
                tasks: 1,
                agent_secs: 1
            })
        );

        let all = store.summary(Range::All, NOW);
        assert_eq!(all.previous, None);
        assert_eq!(all.first_day, Some(BASE_DAY - 5));
        assert_eq!(all.daily.len(), 14);
        assert_eq!(all.input, 70);

        assert_eq!(store.summary(Range::Days30, NOW).daily.len(), 30);
        assert_eq!(store.summary(Range::Days90, NOW).daily.len(), 90);
    }

    #[test]
    fn heatmap_and_days_use_the_local_offset() {
        let home = TempHome::new("heat");
        // 2026-11-23T02:30Z is Monday in UTC and Sunday 21:30 at -05:00.
        let at = 1_795_401_000;
        home.write(
            ".claude/projects/p/a.jsonl",
            &[assistant(at, "m", "claude-opus-5-5", [1, 0, 0, 1])],
        );
        let s = scan(&home.0, None, -5 * 3600).summary(Range::Days7, NOW);
        assert_eq!(s.heat[6][21], 1);
        assert_eq!(s.heat.iter().flatten().sum::<u32>(), 1);
        assert_eq!(s.first_day, Some(BASE_DAY + 2));

        let utc = summary_of(&home, Range::Days7);
        assert_eq!(utc.heat[0][2], 1);
        assert_eq!(utc.first_day, Some(BASE_DAY + 3));
    }

    #[test]
    fn concurrency_counts_sessions_active_in_the_same_hour() {
        let home = TempHome::new("concurrency-hours");
        // Their first..last spans overlap, but they never work in the same hour.
        home.write(
            ".claude/projects/p/x.jsonl",
            &[
                assistant(BASE, "x1", "claude-opus-5-5", [1, 0, 0, 1]),
                assistant(BASE + 3 * 3600, "x2", "claude-opus-5-5", [1, 0, 0, 1]),
            ],
        );
        home.write(
            ".claude/projects/p/y.jsonl",
            &[
                assistant(BASE + 3600, "y1", "claude-opus-5-5", [1, 0, 0, 1]),
                assistant(BASE + 5 * 3600, "y2", "claude-opus-5-5", [1, 0, 0, 1]),
            ],
        );
        let s = summary_of(&home, Range::Days30);
        assert_eq!(s.max_concurrent, 1);
    }

    #[test]
    fn concurrency_and_sorting() {
        let home = TempHome::new("concurrency");
        home.write(
            ".claude/projects/p/a.jsonl",
            &[
                assistant(BASE, "a1", "claude-opus-5-5", [10, 0, 0, 1]),
                assistant(BASE + 600, "a2", "claude-opus-5-5", [10, 0, 0, 1]),
            ],
        );
        home.write(
            ".claude/projects/p/b.jsonl",
            &[
                assistant(BASE + 300, "b1", "gemini-3-pro", [500, 0, 0, 1]),
                assistant(BASE + 900, "b2", "gemini-3-pro", [500, 0, 0, 1]),
            ],
        );
        home.write(
            ".codex/sessions/c.jsonl",
            &[
                codex_context(BASE + 400, "gpt-6-sol"),
                codex_tokens(BASE + 400, 5, 0, 1),
                codex_tokens(BASE + 2000, 5, 0, 1),
            ],
        );
        home.write(
            ".claude/projects/p/later.jsonl",
            &[assistant(BASE + 5000, "l1", "mystery-model", [1, 0, 0, 1])],
        );
        let s = summary_of(&home, Range::Days30);
        assert_eq!(s.max_concurrent, 3);
        let names: Vec<_> = s.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            ["gemini-3-pro", "Opus 5.5", "gpt-6-sol", "mystery-model"]
        );
        let providers: Vec<_> = s.models.iter().map(|m| m.provider).collect();
        assert_eq!(
            providers,
            [
                Provider::Google,
                Provider::Anthropic,
                Provider::OpenAI,
                Provider::Other
            ]
        );
        let agents: Vec<_> = s.agents.iter().map(|a| a.agent).collect();
        assert_eq!(agents, [AgentKind::Claude, AgentKind::Codex]);
    }

    #[test]
    fn cache_reuses_unchanged_files_and_rereads_changed_ones() {
        let home = TempHome::new("cache");
        let cache = home.0.join("cache/usage.json");
        let a = home.write(
            ".claude/projects/p/a.jsonl",
            &[assistant(BASE, "m1", "claude-opus-5-5", [10, 0, 0, 1])],
        );
        home.write(
            ".codex/sessions/b.jsonl",
            &[
                codex_context(BASE, "gpt-6-sol"),
                codex_tokens(BASE, 5, 0, 1),
            ],
        );

        let first = scan(&home.0, Some(&cache), 0);
        assert_eq!(first.files_read(), 2);
        assert!(cache.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&cache).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let second = scan(&home.0, Some(&cache), 0);
        assert_eq!(second.files_read(), 0);
        assert_eq!(
            second.summary(Range::Days30, NOW),
            first.summary(Range::Days30, NOW)
        );

        home.write(
            ".claude/projects/p/a.jsonl",
            &[
                assistant(BASE, "m1", "claude-opus-5-5", [10, 0, 0, 1]),
                assistant(BASE + 1, "m2", "claude-opus-5-5", [20, 0, 0, 1]),
            ],
        );
        let third = scan(&home.0, Some(&cache), 0);
        assert_eq!(third.files_read(), 1);
        assert_eq!(third.summary(Range::Days30, NOW).input, 35);

        fs::remove_file(&a).unwrap();
        let fourth = scan(&home.0, Some(&cache), 0);
        assert_eq!(fourth.files_read(), 0);
        assert_eq!(fourth.summary(Range::Days30, NOW).input, 5);
    }

    #[test]
    fn corrupt_cache_is_ignored_and_rebuilt() {
        let home = TempHome::new("cache-corrupt");
        let cache = home.0.join("usage.json");
        home.write(
            ".claude/projects/p/a.jsonl",
            &[assistant(BASE, "m1", "claude-opus-5-5", [10, 0, 0, 1])],
        );
        fs::write(&cache, "{ not json").unwrap();
        let first = scan(&home.0, Some(&cache), 0);
        assert_eq!(first.files_read(), 1);
        assert_eq!(first.summary(Range::Days30, NOW).input, 10);
        assert_eq!(scan(&home.0, Some(&cache), 0).files_read(), 0);
    }

    #[test]
    fn missing_dirs_and_bad_lines_are_harmless() {
        let home = TempHome::new("empty");
        let s = summary_of(&home, Range::All);
        assert_eq!(s.daily.len(), 1);
        assert_eq!(s.first_day, None);
        assert_eq!(s.max_concurrent, 0);

        let path = home.0.join(".claude/projects/p/bad.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let good = assistant(BASE, "m1", "claude-opus-5-5", [10, 0, 0, 1]);
        fs::write(
            &path,
            format!("not json \"timestamp\"\n\n{good}\n{{\"usage\""),
        )
        .unwrap();
        assert_eq!(summary_of(&home, Range::Days30).input, 10);
    }

    #[test]
    fn timestamps_and_offsets_parse() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("2026-11-20T10:00:00.5Z"),
            Some(BASE * 1000 + 500)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-11-20T10:00:00.123456789+00:00"),
            Some(BASE * 1000 + 123)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-11-20T05:00:00-05:00"),
            Some(BASE * 1000)
        );
        assert_eq!(parse_rfc3339_ms("2026-11-20"), None);
        assert_eq!(parse_rfc3339_ms("garbage"), None);
        assert_eq!(parse_offset("-0300\n"), Some(-3 * 3600));
        assert_eq!(parse_offset("+0530"), Some(5 * 3600 + 30 * 60));
        assert_eq!(parse_offset("x"), None);
    }

    #[test]
    fn model_names_and_providers() {
        assert_eq!(display_model("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(display_model("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(display_model("claude-opus-4"), "Opus 4");
        assert_eq!(display_model("gpt-6-sol"), "gpt-6-sol");
        assert_eq!(provider_of("claude-opus-5-5"), Provider::Anthropic);
        assert_eq!(provider_of("gpt-6-sol"), Provider::OpenAI);
        assert_eq!(provider_of("o3"), Provider::OpenAI);
        assert_eq!(provider_of("gemini-3-pro"), Provider::Google);
        assert_eq!(provider_of("llama"), Provider::Other);
        assert_eq!(Provider::OpenAI.name(), "OpenAI");
        assert_eq!(AgentKind::Claude.name(), "Claude Code");
        assert_eq!(AgentKind::Codex.name(), "Codex");
    }

    #[test]
    fn number_formatting() {
        assert_eq!(compact(0), "0");
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1_000), "1K");
        assert_eq!(compact(22_940), "22.9K");
        assert_eq!(compact(402_300_000), "402M");
        assert_eq!(compact(61_340_000), "61.3M");
        assert_eq!(compact(999_960), "1M");
        assert_eq!(compact(11_600_000_000), "11.6B");
        assert_eq!(hours(0), "0 min");
        assert_eq!(hours(23 * 60 + 10), "23 min");
        assert_eq!(hours(3599), "1 h");
        assert_eq!(hours(9 * 3600 + 720), "9.2 h");
        assert_eq!(hours(347 * 3600 + 100), "347 h");
    }
}

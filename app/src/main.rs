#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auth;
mod term;
mod models;
mod voice;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Emitter, Manager, State};

// ───────────────────────────── paths ─────────────────────────────

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

fn base_dir() -> PathBuf {
    std::env::var("COMBINED_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_base())
}

/// Default data folder: `$XDG_DATA_HOME/combined` (`~/.local/share/combined`).
/// An older `~/Projects/combined-work` that already holds chats keeps being used.
fn default_base() -> PathBuf {
    let legacy = home().join("Projects/combined-work");
    if legacy.join("chats").is_dir() {
        return legacy;
    }
    std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"))
        .join("combined")
}

/// Team rules shipped inside the binary; `~/.local/share/combined` in the text is replaced by the real data folder.
static PROTOCOL_TEXT: &str = include_str!("../../skill/SKILL.md");

fn protocol_text() -> String {
    PROTOCOL_TEXT.replace("~/.local/share/combined", &base_dir().display().to_string())
}

fn chats_dir() -> PathBuf {
    base_dir().join("chats")
}
fn global_path() -> PathBuf {
    base_dir().join(".combined-state.json")
}

fn in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(':') {
        let p = Path::new(dir).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn newest_matching(root: &Path, depth: usize, name: &str) -> Option<PathBuf> {
    // find newest file named `name` up to `depth` levels below root
    let mut best: Option<(SystemTime, PathBuf)> = None;
    fn walk(dir: &Path, depth: usize, name: &str, best: &mut Option<(SystemTime, PathBuf)>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && depth > 0 {
                walk(&p, depth - 1, name, best);
            } else if p.file_name().map(|n| n == name).unwrap_or(false) {
                if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                    if best.as_ref().map(|(t, _)| m > *t).unwrap_or(true) {
                        *best = Some((m, p));
                    }
                }
            }
        }
    }
    walk(root, depth, name, &mut best);
    best.map(|(_, p)| p)
}

fn claude_bin() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("COMBINED_CLAUDE") {
        return Some(PathBuf::from(p));
    }
    in_path("claude")
        .or_else(|| {
            let p = home().join(".claude/local/claude");
            p.is_file().then_some(p)
        })
        .or_else(|| newest_matching(&home().join(".config/Claude/claude-code"), 2, "claude"))
}

fn codex_bin() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("COMBINED_CODEX") {
        return Some(PathBuf::from(p));
    }
    in_path("codex").or_else(|| {
        let p = PathBuf::from("/usr/lib/chatgpt/resources/codex");
        p.is_file().then_some(p)
    })
}

// ───────────────────────────── chat file ─────────────────────────────

#[derive(Serialize, Clone, Debug)]
struct Msg {
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<TurnTokens>,
    id: usize,
    time: String,
    who: String,
    body: String,
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn parse_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("--- ")?;
    let (time, who) = rest.rsplit_once(" | ")?;
    let who = who.trim();
    if who.is_empty() || who.len() > 16 || !who.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some((time.trim().to_string(), who.to_uppercase()))
}

fn parse_log(text: &str) -> Vec<Msg> {
    let mut out: Vec<Msg> = vec![];
    let mut cur: Option<(String, String, Vec<&str>)> = None;
    let flush = |cur: &mut Option<(String, String, Vec<&str>)>, out: &mut Vec<Msg>| {
        if let Some((time, who, lines)) = cur.take() {
            let body = lines.join("\n").trim_matches('\n').trim_end().to_string();
            out.push(Msg { tokens: None, id: out.len(), time, who, body });
        }
    };
    for line in text.lines() {
        if let Some((time, who)) = parse_header(line) {
            flush(&mut cur, &mut out);
            cur = Some((time, who, vec![]));
        } else if let Some(c) = cur.as_mut() {
            c.2.push(line);
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn append_entry(path: &Path, who: &str, body: &str) -> std::io::Result<()> {
    let body: String = body
        .trim()
        .lines()
        .map(|l| if parse_header(l).is_some() { format!(" {l}") } else { l.to_string() })
        .collect::<Vec<_>>()
        .join("\n");
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    // make sure we start on a fresh line
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() > 0 {
            let s = fs::read(path).unwrap_or_default();
            if !s.ends_with(b"\n\n") {
                f.write_all(if s.ends_with(b"\n") { b"\n" } else { b"\n\n" })?;
            }
        }
    }
    write!(f, "--- {} | {}\n{}\n\n", now(), who, body)
}

fn read_msgs(path: &Path) -> Vec<Msg> {
    parse_log(&fs::read_to_string(path).unwrap_or_default())
}

// ───────────────────────────── state ─────────────────────────────

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
struct Limit {
    label: String,
    pct: f64,
    resets_at: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
struct Usage {
    #[serde(default)]
    limits_at: String,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    cost_usd: f64,
    turns: u64,
    limits: Vec<Limit>,
}

#[derive(Serialize, Deserialize, Clone)]
struct PendingMessage {
    text: String,
    body: String,
    as_task: bool,
    route: Option<String>,
}

impl PendingMessage {
    fn preview(&self) -> String {
        if self.text.is_empty() { "Attachment".into() } else { short(&self.text, 140) }
    }
}

/// Per-chat state, saved in chats/<id>/.state.json
#[derive(Serialize, Deserialize, Clone, Default)]
struct Persist {
    #[serde(default)]
    parallel: bool,
    #[serde(default)]
    recipient: Option<String>,
    #[serde(default)]
    compact_context: Option<(usize, String)>,
    #[serde(default)]
    reply_tokens: HashMap<usize, TurnTokens>,
    #[serde(default)]
    codex_baseline: Option<(String, TurnTokens)>,
    #[serde(default)]
    codex_delta_from: Option<usize>,
    #[serde(default)]
    pending: std::collections::VecDeque<PendingMessage>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    created: String,
    #[serde(default)]
    sessions: HashMap<String, String>,   // agent -> session/thread id
    #[serde(default)]
    last_seen: HashMap<String, usize>,   // agent -> number of chat msgs seen
    #[serde(default)]
    next_agent: Option<String>,
    /// cache-read tokens summed over every turn since the last successful compact
    #[serde(default)]
    cache_since_compact: u64,
    /// size of the live context per agent (last API call: fresh + cache read + cache write)
    #[serde(default)]
    context_tokens: HashMap<String, u64>,
    #[serde(default)]
    last_compact: Option<CompactStats>,
    /// folder the agents work in (CLI cwd); None = the chat folder
    #[serde(default)]
    workdir: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct CompactStats {
    time: String,
    auto: bool,
    agent: String,
    /// cache reads accumulated before the compact (reset to 0 afterwards)
    cache_before: u64,
    /// live context of the compacting agent before the compact (0 = unknown)
    context_before: u64,
    /// estimated size of the summary the next sessions start from
    summary_tokens: u64,
    /// what the compact turn itself cost
    turn_tokens: Option<TurnTokens>,
}

pub const COMPACT_THRESHOLDS: [u64; 6] = [300_000, 400_000, 500_000, 700_000, 1_000_000, 1_500_000];

fn default_threshold() -> u64 { 1_000_000 }
fn yes() -> bool { true }

/// Account-wide state shared by all chats, saved in .combined-state.json
#[derive(Serialize, Deserialize, Clone, Default)]
struct Global {
    #[serde(default)]
    usage: HashMap<String, Usage>,       // agent -> usage
    #[serde(default)]
    models: HashMap<String, models::Pick>, // agent -> chosen model / effort
    #[serde(default)]
    max_turns: u32,
    /// auto-compact when cache reads since the last compact reach this (tokens)
    #[serde(default = "default_threshold")]
    compact_threshold: u64,
    /// lean Claude launch (no MCP connectors / skills / rarely used tools) to save ~15k tokens per turn
    #[serde(default = "yes")]
    claude_lean: bool,
    /// parallel team: one switch for every chat (it used to be per chat and new chats silently started with it off)
    #[serde(default)]
    parallel: bool,
}

#[derive(Serialize, Clone, Default)]
struct AgentState {
    name: String,
    /// "working" | "idle"
    state: String,
    /// what it is doing right now (last activity line), empty when idle
    task: String,
}

#[derive(Serialize, Clone, Default)]
struct Status {
    parallel: bool,
    /// per-agent state for the Agents panel
    agents: Vec<AgentState>,
    cache_since_compact: u64,
    claude_lean: bool,
    compact_threshold: u64,
    compact_thresholds: Vec<u64>,
    context_tokens: HashMap<String, u64>,
    last_compact: Option<CompactStats>,
    /// a compact turn is running right now
    compacting: bool,
    /// working folder the agents run in
    workdir: String,
    recipient: Option<String>,
    pending: Vec<String>,
    chat: String,
    title: String,
    running: bool,
    agent: Option<String>,
    activity: Vec<String>,
    /// everything the agent did this turn (capped), sub-agent lines carry `sub`
    log: Vec<Act>,
    /// sub-agents the agent spawned this turn
    subs: Vec<Sub>,
    turn: u32,
    max_turns: u32,
    note: String,
    usage: HashMap<String, Usage>,
    models: HashMap<String, models::Pick>,
    claude_found: bool,
    codex_found: bool,
    base: String,
}

#[derive(Serialize, Clone, Default)]
struct Act {
    time: String,
    sub: Option<String>,
    text: String,
}

#[derive(Serialize, Clone, Default)]
struct Sub {
    id: String,
    name: String,
    task: String,
    running: bool,
    last: String,
    steps: u32,
}

struct Inner {
    workers: HashMap<String,String>,
    compacting: bool,
    persist: Persist,
    status: Status,
    /// the agent a USER message was addressed to (by @ or by name alone);
    /// the other agent only gets a turn if the addressee calls it with @
    exclusive: Option<String>,
    /// agents that still owe a reply to the latest USER message;
    /// [[WAIT]] only pauses the team once nobody owes one
    owed: Vec<String>,
}

/// Who USER named first in plain text ("Claude, say hi first, then Codex"):
/// that agent takes the first turn. Not exclusive: both still reply.
fn named_first(text: &str) -> Option<&'static str> {
    let t = text.to_lowercase();
    let pos = |names: &[&str]| names.iter().filter_map(|n| t.find(n)).min();
    match (pos(&["claude", "клод"]), pos(&["codex", "кодекс", "chatgpt", "гпт", "gpt"])) {
        (Some(c), Some(x)) => Some(if c < x { "CLAUDE" } else { "CODEX" }),
        (Some(_), None) => Some("CLAUDE"),
        (None, Some(_)) => Some("CODEX"),
        _ => None,
    }
}

/// Addressed to one agent: "@codex …", or only one agent named at all ("Claude, check my OS").
/// Naming both ("Claude first, then Codex") is for both.
fn addressed_to(text: &str) -> Option<&'static str> {
    if let Some(a) = mention_of(text) {
        return Some(a);
    }
    let t = text.to_lowercase();
    let c = ["claude", "клод"].iter().any(|n| t.contains(n));
    let x = ["codex", "кодекс", "chatgpt", "гпт", "gpt"].iter().any(|n| t.contains(n));
    match (c, x) {
        (true, false) => Some("CLAUDE"),
        (false, true) => Some("CODEX"),
        _ => None,
    }
}

/// Which agent a USER message is addressed to (@claude / @codex), if exactly one.
fn mention_of(text: &str) -> Option<&'static str> {
    let t = text.to_lowercase();
    let c = ["@claude", "@клод", "@клоду"].iter().any(|m| t.contains(m));
    let x = ["@codex", "@кодекс", "@chatgpt", "@gpt"].iter().any(|m| t.contains(m));
    match (c, x) {
        (true, false) => Some("CLAUDE"),
        (false, true) => Some("CODEX"),
        _ => None,
    }
}

/// One conversation: its own files, agent sessions and run loop.
struct Chat {
    id: String,
    dir: PathBuf,
    global: Arc<Mutex<Global>>,
    inner: Mutex<Inner>,
    stop: AtomicBool,
    child: Mutex<HashMap<u32,Child>>,
}

impl Chat {
    fn display_messages(&self, path: &Path) -> Vec<Msg> {
        let mut msgs = read_msgs(path);
        if path == self.chat_path() {
            let g = self.inner.lock().unwrap();
            for msg in &mut msgs {
                if msg.who == "CLAUDE" || (msg.who == "CODEX" && g.persist.codex_delta_from.is_some_and(|id| msg.id >= id)) { msg.tokens = g.persist.reply_tokens.get(&msg.id).copied(); }
            }
        }
        msgs
    }
    fn chat_path(&self) -> PathBuf {
        self.dir.join("chat.txt")
    }
    /// cwd for the agent CLIs: the picked working folder, else the chat folder
    fn work_dir(&self) -> PathBuf {
        let g = self.inner.lock().unwrap();
        g.persist.workdir.as_deref().map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| self.dir.clone())
    }
    fn task_path(&self) -> PathBuf {
        self.dir.join("task.txt")
    }
    fn save(&self, p: &Persist) {
        if let Ok(s) = serde_json::to_string_pretty(p) {
            let _ = fs::write(self.dir.join(".state.json"), s);
        }
    }
    fn max_turns(&self) -> u32 {
        self.global.lock().unwrap().max_turns
    }
    fn status(&self) -> Status {
        let g = self.inner.lock().unwrap();
        let mut s = g.status.clone();
        s.recipient = g.persist.recipient.clone();
        s.pending = g.persist.pending.iter().map(PendingMessage::preview).collect();
        s.chat = self.id.clone();
        s.title = g.persist.title.clone();
        s.base = self.dir.display().to_string();
        s.cache_since_compact = g.persist.cache_since_compact;
        s.context_tokens = g.persist.context_tokens.clone();
        s.last_compact = g.persist.last_compact.clone();
        s.compacting = g.compacting && s.running;
        s.workdir = g.persist.workdir.clone().unwrap_or_else(|| self.dir.display().to_string());
        s.agents = AGENTS.iter().map(|a| {
            let working = s.running && (g.workers.contains_key(*a) || s.agent.as_deref() == Some(*a));
            AgentState {
                name: a.to_string(),
                state: if working { "working" } else { "idle" }.into(),
                task: if let Some(task) = g.workers.get(*a) { task.clone() } else if working { s.activity.last().cloned().unwrap_or_default() } else { String::new() },
            }
        }).collect();
        drop(g);
        let gl = self.global.lock().unwrap();
        s.compact_threshold = gl.compact_threshold;
        s.claude_lean = gl.claude_lean;
        s.parallel = gl.parallel;
        s.compact_thresholds = COMPACT_THRESHOLDS.to_vec();
        s.usage = gl.usage.clone();
        s.models = gl.models.clone();
        s.max_turns = gl.max_turns;
        s
    }
}

type Shared = Arc<Chat>;

fn save_global(g: &Global) {
    if let Ok(s) = serde_json::to_string_pretty(g) {
        let _ = fs::write(global_path(), s);
    }
}

fn load_global() -> Global {
    let mut g: Global = fs::read_to_string(global_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| Global { claude_lean: true, ..Default::default() });
    if g.max_turns == 0 {
        g.max_turns = 30;
    }
    if !COMPACT_THRESHOLDS.contains(&g.compact_threshold) {
        g.compact_threshold = default_threshold();
    }
    g
}

fn emit_status(app: &AppHandle, st: &Shared) {
    let _ = app.emit("status", st.status());
    emit_chats(app);
}

fn set_activity(app: &AppHandle, st: &Shared, line: String) {
    log_act(app, st, None, line);
}

/// One step of the current turn. `sub` = id of the sub-agent that did it (None = the agent itself).
thread_local! { static PARALLEL_AGENT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) }; }
fn log_act(app: &AppHandle, st: &Shared, sub: Option<String>, line: String) {
    {
        let mut g = st.inner.lock().unwrap();
        if let Some(a) = PARALLEL_AGENT.get() { g.workers.insert(a.into(), line.clone()); }
        let time = chrono::Local::now().format("%H:%M:%S").to_string();
        if let Some(id) = &sub {
            if let Some(sb) = g.status.subs.iter_mut().find(|s| &s.id == id) {
                sb.last = line.clone();
                sb.steps += 1;
            }
        } else {
            let a = &mut g.status.activity;
            if a.last() != Some(&line) {
                a.push(line.clone());
                if a.len() > 4 {
                    a.remove(0);
                }
            }
        }
        let l = &mut g.status.log;
        if l.last().map(|x| x.text != line || x.sub != sub).unwrap_or(true) {
            l.push(Act { time, sub, text: line });
            if l.len() > 250 {
                l.remove(0);
            }
        }
    }
    // live activity only touches this chat's status, not the whole chat list
    let _ = app.emit("status", st.status());
}

// ───────────────────────────── agents ─────────────────────────────

const AGENTS: [&str; 2] = ["CLAUDE", "CODEX"];

fn other(a: &str) -> &'static str {
    if a == "CLAUDE" { "CODEX" } else { "CLAUDE" }
}

fn short(s: &str, n: usize) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s
    }
}

fn fmt_msgs(msgs: &[Msg]) -> String {
    msgs.iter()
        .map(|m| format!("--- {} | {}\n{}\n", m.time, m.who, m.body))
        .collect::<Vec<_>>()
        .join("\n")
}

fn build_prompt(dir: &Path, agent: &str, resumed: bool, new_msgs: &[Msg], tasks: &[Msg]) -> String {
    let base = dir;
    let protocol = base_dir().join("PROTOCOL.md");
    if !protocol.is_file() {
        let _ = fs::write(&protocol, protocol_text());
    }
    let me = if agent == "CLAUDE" { "Claude Code (Anthropic)" } else { "OpenAI Codex" };
    let mate = other(agent);
    let mut p = String::new();
    // The rules ride along with the first prompt: no separate "read PROTOCOL.md" tool call
    // (that call made the model re-read the whole context a second time).
    let rules = {
        let text = protocol_text();
        let t = text.trim_start();
        let body = t.strip_prefix("---").and_then(|r| r.split_once("\n---")).map(|(_, b)| b).unwrap_or(t);
        format!("TEAM RULES (mandatory, follow exactly; already included here, do not read the file again):\n{}", body.trim())
    };
    if !resumed {
        p.push_str(&format!(
"You are {agent} ({me}) in the Combined Work team. Your teammate is {mate}; the human is USER.

{rules}

This chat's folder: {base}   (chat.txt = team chat, task.txt = USER's tasks)
You are in APP MODE:
- Your FINAL reply is posted to chat.txt under your name. Only the final reply. Put everything for the chat there.
- Never edit chat.txt or task.txt yourself. Never write a \"--- time | NAME\" header.
- A USER message with @{mate_lc}, or naming only {mate}, is for {mate} only. When a message is for you only, do it yourself; write @{mate_lc} only if you truly need {mate} (that hands it the turn).
- [[DONE]] / [[WAIT]] only as the very last line, alone, and only when earned (see rules section 5).
- If USER wants your teammate to speak first and the turn came to you, reply with exactly [[PASS]] and nothing else.
- Questions for USER: use ```question JSON blocks (rules section 5½) — the app shows them as a card with buttons.
- Commands that need USER (sudo password, interactive login): never run them yourself; put them in a ```run block (rules section 5¾), USER runs it in the app's terminal.

Current tasks (task.txt):
{tasks}
",
            base = base.display(),
            rules = rules,
            mate_lc = mate.to_lowercase(),
            tasks = if tasks.is_empty() { "(none yet)".into() } else { fmt_msgs(tasks) },
        ));
    } else if !tasks.is_empty() {
        p.push_str(&format!("Reminder: team rules in {}; tasks in {}/task.txt. APP MODE: final reply is posted, do not edit chat files.\n", protocol.display(), base.display()));
    }
    p.push_str(&format!(
        "\nNew chat messages since your last turn:\n{}\nIt is your turn now ({agent}). Do your work, then reply with your chat message.",
        if new_msgs.is_empty() { "(none)".to_string() } else { fmt_msgs(new_msgs) }
    ));
    p
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default)]
struct TurnTokens {
    input: u64,
    cached: u64,
    output: u64,
}

struct TurnResult {
    tokens: Option<TurnTokens>,
    text: Option<String>,
    error: Option<String>,
}

fn clean_env(cmd: &mut Command) {
    if std::env::var("CLAUDECODE").is_ok() || std::env::var("CLAUDE_CODE_ENTRYPOINT").is_ok() {
        for (k, _) in std::env::vars() {
            if k.starts_with("CLAUDE_") || k == "CLAUDECODE" || k == "ANTHROPIC_BASE_URL" || k == "AI_AGENT" {
                cmd.env_remove(k);
            }
        }
    }
}

fn spawn_and_stream(
    st: &Shared,
    mut cmd: Command,
    mut on_line: impl FnMut(&Value),
) -> Result<String, String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("failed to start: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let err_buf = Arc::new(Mutex::new(String::new()));
    let eb = err_buf.clone();
    thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        *eb.lock().unwrap() = s;
    });
    let pid = child.id();
    { let mut children = st.child.lock().unwrap();
      if st.stop.load(Ordering::SeqCst) { let _ = child.kill(); }
      children.insert(pid, child);
    }
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            on_line(&v);
        }
    }
    let status = st.child.lock().unwrap().remove(&pid).and_then(|mut c| c.wait().ok());
    thread::sleep(Duration::from_millis(50));
    let err = err_buf.lock().unwrap().clone();
    match status {
        Some(s) if s.success() => Ok(err),
        _ if st.stop.load(Ordering::SeqCst) => Err("stopped".into()),
        _ => Err(err),
    }
}

fn tool_summary(name: &str, input: &Value) -> String {
    let pick = |k: &str| input.get(k).and_then(|v| v.as_str()).map(|s| s.to_string());
    let detail = pick("command")
        .or_else(|| pick("file_path"))
        .or_else(|| pick("path"))
        .or_else(|| pick("pattern"))
        .or_else(|| pick("url"))
        .or_else(|| pick("description"))
        .unwrap_or_default();
    let detail = detail.replace(&home().display().to_string(), "~");
    if detail.is_empty() { name.to_string() } else { format!("{name} · {}", short(&detail, 90)) }
}

fn run_claude(app: &AppHandle, st: &Shared, prompt: &str) -> TurnResult {
    let Some(bin) = claude_bin() else {
        return TurnResult { tokens: None, text: None, error: Some("Claude CLI not found".into()) };
    };
    let sid = st.inner.lock().unwrap().persist.sessions.get("CLAUDE").cloned();
    let mut cmd = Command::new(bin);
    clean_env(&mut cmd);
    // Lean session: the default Claude Code context is ~27k tokens before the first word
    // (MCP connectors, skills, every built-in tool schema). These flags keep ~11k.
    // Measured with "привет": 26.6k -> 11.7k total input; resumed turns re-read it all.
    cmd.current_dir(st.work_dir())
        .arg("-p")
        .arg(prompt)
        .args(["--output-format", "stream-json", "--verbose", "--dangerously-skip-permissions"])
        .arg("--add-dir")
        .arg(home());
    if st.global.lock().unwrap().claude_lean {
        cmd.args(["--strict-mcp-config", "--disable-slash-commands", "--exclude-dynamic-system-prompt-sections"])
            .args(["--setting-sources", "user,project"])
            .args(["--tools", "Bash,Read,Edit,Write,Grep,Glob,WebFetch,WebSearch,Agent"]);
    }
    if st.work_dir() != st.dir {
        cmd.arg("--add-dir").arg(&st.dir);
    }
    if let Some(s) = &sid {
        cmd.args(["--resume", s]);
    }
    let pick = st.global.lock().unwrap().models.get("CLAUDE").cloned().unwrap_or_default();
    if !pick.model.is_empty() {
        cmd.args(["--model", &pick.model]);
    }
    if !pick.effort.is_empty() {
        cmd.args(["--effort", &pick.effort]);
    }
    let mut tokens = None;
    let mut result: Option<String> = None;
    let mut last_text: Option<String> = None;
    let mut error: Option<String> = None;
    let r = spawn_and_stream(st, cmd, |v| {
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "system" => {
                if let Some(id) = v.get("session_id").and_then(|s| s.as_str()) {
                    st.inner.lock().unwrap().persist.sessions.insert("CLAUDE".into(), id.into());
                }
            }
            "assistant" => {
                let parent = v.get("parent_tool_use_id").and_then(|p| p.as_str()).map(|s| s.to_string());
                if parent.is_none() {
                    // live context = what the last API call of the main agent read + wrote
                    if let Some(us) = v.pointer("/message/usage") {
                        let n = |k: &str| us.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                        let ctx = n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens");
                        if ctx > 0 {
                            st.inner.lock().unwrap().persist.context_tokens.insert("CLAUDE".into(), ctx);
                        }
                    }
                }
                if let Some(items) = v.pointer("/message/content").and_then(|c| c.as_array()) {
                    for it in items {
                        match it.get("type").and_then(|t| t.as_str()) {
                            Some("tool_use") => {
                                let name = it.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
                                let input = it.get("input").unwrap_or(&Value::Null);
                                if name == "Agent" || name == "Task" {
                                    let id = it.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
                                    let kind = input.get("subagent_type").and_then(|s| s.as_str()).unwrap_or("agent").to_string();
                                    let task = input.get("description").and_then(|s| s.as_str()).unwrap_or("").to_string();
                                    st.inner.lock().unwrap().status.subs.push(Sub { id, name: kind.clone(), task: task.clone(), running: true, ..Default::default() });
                                    log_act(app, st, parent.clone(), format!("Agent · {kind} · {}", short(&task, 80)));
                                } else {
                                    log_act(app, st, parent.clone(), tool_summary(name, input));
                                }
                            }
                            Some("text") => {
                                if let Some(t) = it.get("text").and_then(|t| t.as_str()) {
                                    // only the agent's own text can become its chat reply
                                    if parent.is_none() {
                                        last_text = Some(t.to_string());
                                    }
                                    log_act(app, st, parent.clone(), format!("writing · {}", short(t, 90)));
                                }
                            }
                            Some("thinking") => log_act(app, st, parent.clone(), "thinking…".into()),
                            _ => {}
                        }
                    }
                }
            }
            "user" => {
                // a tool_result for an Agent call = that sub-agent finished
                if let Some(items) = v.pointer("/message/content").and_then(|c| c.as_array()) {
                    let done: Vec<String> = items
                        .iter()
                        .filter(|it| it.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
                        .filter_map(|it| it.get("tool_use_id").and_then(|i| i.as_str()).map(|s| s.to_string()))
                        .collect();
                    let mut finished = vec![];
                    {
                        let mut g = st.inner.lock().unwrap();
                        for sb in g.status.subs.iter_mut().filter(|s| s.running && done.contains(&s.id)) {
                            sb.running = false;
                            finished.push(sb.name.clone());
                        }
                    }
                    for n in finished {
                        log_act(app, st, None, format!("Agent · {n} finished"));
                    }
                }
            }
            "rate_limit_event" => {
                if let Some(info) = v.get("rate_limit_info") {
                    let label_of = |k: &str| match k {
                        "five_hour" => "5h".to_string(),
                        "seven_day" => "week".to_string(),
                        "seven_day_opus" => "week opus".to_string(),
                        "seven_day_sonnet" => "week sonnet".to_string(),
                        k => k.replace('_', " "),
                    };
                    let pct_of = |w: &Value| w.get("utilization").and_then(|u| u.as_f64()).map(|u| if u <= 1.0 { u * 100.0 } else { u });
                    // newer CLIs report every window in `unifiedWindows`; older ones one window at the top level
                    let mut found: Vec<Limit> = vec![];
                    if let Some(ws) = info.get("unifiedWindows").and_then(|w| w.as_object()) {
                        for (k, w) in ws {
                            if let Some(pct) = pct_of(w) {
                                found.push(Limit { label: label_of(k), pct, resets_at: w.get("resetsAt").and_then(|r| r.as_i64()) });
                            }
                        }
                    } else if let Some(pct) = pct_of(info) {
                        let k = info.get("rateLimitType").and_then(|s| s.as_str()).unwrap_or("limit");
                        found.push(Limit { label: label_of(k), pct, resets_at: info.get("resetsAt").and_then(|r| r.as_i64()) });
                    }
                    if !found.is_empty() {
                        let mut g = st.global.lock().unwrap();
                        let u = g.usage.entry("CLAUDE".into()).or_default();
                        for l in found {
                            u.limits.retain(|x| x.label != l.label);
                            u.limits.push(l);
                        }
                        // 5h first, then the weekly ones
                        u.limits.sort_by_key(|l| if l.label == "5h" { 0 } else { 1 });
                        u.limits_at = now();
                    }
                }
            }
            "result" => {
                if let Some(id) = v.get("session_id").and_then(|s| s.as_str()) {
                    st.inner.lock().unwrap().persist.sessions.insert("CLAUDE".into(), id.into());
                }
                let is_err = v.get("is_error").and_then(|b| b.as_bool()).unwrap_or(false);
                let text = v.get("result").and_then(|r| r.as_str()).map(|s| s.to_string());
                if is_err {
                    error = Some(text.unwrap_or_else(|| "Claude error".into()));
                } else {
                    result = text;
                }
                let mut g = st.global.lock().unwrap();
                let u = g.usage.entry("CLAUDE".into()).or_default();
                u.turns += 1;
                u.cost_usd += v.get("total_cost_usd").and_then(|c| c.as_f64()).unwrap_or(0.0);
                if let Some(us) = v.get("usage") {
                    let n = |k: &str| us.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                    let turn = tokens.get_or_insert_with(TurnTokens::default);
                    let input = n("input_tokens") + n("cache_creation_input_tokens");
                    let cached = n("cache_read_input_tokens");
                    let output = n("output_tokens");
                    turn.input += input;
                    turn.cached += cached;
                    turn.output += output;
                    u.input_tokens += input;
                    u.cached_tokens += cached;
                    u.output_tokens += output;
                }
            }
            _ => {}
        }
    });
    if let Err(e) = r {
        if error.is_none() {
            error = Some(if e.trim().is_empty() { "Claude exited with an error".into() } else { short(e.trim(), 600) });
        }
    }
    if let Some(e) = &error {
        // a stale session id should not poison the next turn
        if e.contains("No conversation found") || e.contains("session") {
            st.inner.lock().unwrap().persist.sessions.remove("CLAUDE");
        }
    }
    TurnResult { tokens, text: result.or(last_text), error }
}

fn codex_rate_limits() -> Vec<Limit> {
    let Some(file) = newest_matching_ext(&home().join(".codex/sessions"), 4, "jsonl") else { return vec![] };
    let Ok(text) = fs::read_to_string(&file) else { return vec![] };
    for line in text.lines().rev() {
        if !line.contains("\"rate_limits\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(rl) = v.pointer("/payload/rate_limits") else { continue };
        let mut out = vec![];
        for key in ["primary", "secondary"] {
            if let Some(w) = rl.get(key) {
                let mins = w.get("window_minutes").and_then(|m| m.as_u64()).unwrap_or(0);
                let label = match mins {
                    300 => "5h".to_string(),
                    10080 => "week".to_string(),
                    m if m >= 1440 => format!("{}d", m / 1440),
                    m => format!("{}h", (m as f64 / 60.0).round()),
                };
                if let Some(pct) = w.get("used_percent").and_then(|p| p.as_f64()) {
                    out.push(Limit { label, pct, resets_at: w.get("resets_at").and_then(|r| r.as_i64()) });
                }
            }
        }
        return out;
    }
    vec![]
}

fn newest_matching_ext(root: &Path, depth: usize, ext: &str) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    fn walk(dir: &Path, depth: usize, ext: &str, best: &mut Option<(SystemTime, PathBuf)>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && depth > 0 {
                walk(&p, depth - 1, ext, best);
            } else if p.extension().map(|x| x == ext).unwrap_or(false) {
                if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                    if best.as_ref().map(|(t, _)| m > *t).unwrap_or(true) {
                        *best = Some((m, p));
                    }
                }
            }
        }
    }
    walk(root, depth, ext, &mut best);
    best.map(|(_, p)| p)
}

fn run_codex(app: &AppHandle, st: &Shared, prompt: &str) -> TurnResult {
    let Some(bin) = codex_bin() else {
        return TurnResult { tokens: None, text: None, error: Some("Codex CLI not found".into()) };
    };
    let tid = st.inner.lock().unwrap().persist.sessions.get("CODEX").cloned();
    let mut cmd = Command::new(bin);
    cmd.current_dir(st.work_dir()).arg("exec");
    if let Some(t) = &tid {
        cmd.args(["resume", t]);
    }
    cmd.args(["--json", "--skip-git-repo-check", "--dangerously-bypass-approvals-and-sandbox"]);
    let pick = st.global.lock().unwrap().models.get("CODEX").cloned().unwrap_or_default();
    if !pick.model.is_empty() {
        cmd.args(["-m", &pick.model]);
    }
    if !pick.effort.is_empty() {
        cmd.arg("-c").arg(format!("model_reasoning_effort=\"{}\"", pick.effort));
    }
    if tid.is_none() {
        cmd.arg("-C").arg(st.work_dir());
    }
    cmd.arg(prompt);
    let mut tokens = None;
    let mut last_msg: Option<String> = None;
    let mut error: Option<String> = None;
    let r = spawn_and_stream(st, cmd, |v| {
        let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match ty {
            "thread.started" => {
                if let Some(id) = v.get("thread_id").and_then(|s| s.as_str()) {
                    st.inner.lock().unwrap().persist.sessions.insert("CODEX".into(), id.into());
                }
            }
            "item.started" | "item.completed" | "item.updated" => {
                let Some(item) = v.get("item") else { return };
                match item.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                    "agent_message" => {
                        if let Some(t) = item.get("text").and_then(|t| t.as_str()) {
                            if ty == "item.completed" {
                                last_msg = Some(t.to_string());
                            }
                            set_activity(app, st, format!("writing · {}", short(t, 90)));
                        }
                    }
                    "reasoning" => set_activity(app, st, "thinking…".into()),
                    "command_execution" => {
                        if ty == "item.started" {
                            let c = item.get("command").and_then(|c| c.as_str()).unwrap_or("");
                            set_activity(app, st, format!("Bash · {}", short(&c.replace(&home().display().to_string(), "~"), 90)));
                        }
                    }
                    "file_change" => {
                        let files: Vec<String> = item
                            .get("changes")
                            .and_then(|c| c.as_array())
                            .map(|a| a.iter().filter_map(|c| c.get("path").and_then(|p| p.as_str())).map(|p| p.replace(&home().display().to_string(), "~")).collect())
                            .unwrap_or_default();
                        set_activity(app, st, format!("Edit · {}", short(&files.join(", "), 90)));
                    }
                    "web_search" => set_activity(app, st, "WebSearch".into()),
                    t if t.contains("collab") || t.contains("subagent") || t.contains("spawn") => {
                        let tool = item.get("tool").and_then(|s| s.as_str()).unwrap_or(t).to_string();
                        let prompt = item.get("prompt").and_then(|s| s.as_str()).unwrap_or("").to_string();
                        let ids: Vec<String> = item
                            .get("receiver_thread_ids")
                            .and_then(|a| a.as_array())
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();
                        if tool.contains("spawn") && ty == "item.started" {
                            let id = ids.first().cloned().unwrap_or_else(|| item.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string());
                            st.inner.lock().unwrap().status.subs.push(Sub { id, name: "agent".into(), task: short(&prompt, 80), running: true, ..Default::default() });
                            set_activity(app, st, format!("Agent · {}", short(&prompt, 80)));
                        } else if (tool.contains("close") || tool.contains("wait")) && ty == "item.completed" {
                            let mut g = st.inner.lock().unwrap();
                            for sb in g.status.subs.iter_mut().filter(|s| ids.contains(&s.id) && tool.contains("close")) {
                                sb.running = false;
                            }
                            drop(g);
                            set_activity(app, st, format!("Agent · {tool}"));
                        } else if ty == "item.started" {
                            set_activity(app, st, format!("Agent · {tool}"));
                        }
                    }
                    "mcp_tool_call" => {
                        let t = item.get("tool").and_then(|t| t.as_str()).unwrap_or("mcp");
                        set_activity(app, st, format!("MCP · {t}"));
                    }
                    "error" => {
                        if let Some(m) = item.get("message").and_then(|m| m.as_str()) {
                            set_activity(app, st, format!("error · {}", short(m, 90)));
                        }
                    }
                    _ => {}
                }
            }
            "turn.completed" => {
                let mut delta = None;
                if let Some(us) = v.get("usage").filter(|u| u.get("input_tokens").is_some()) {
                    let n = |k: &str| us.get(k).and_then(|v| v.as_u64()).unwrap_or_default();
                    let cached = n("cached_input_tokens");
                    let total = TurnTokens { input: n("input_tokens").saturating_sub(cached), cached, output: n("output_tokens") };
                    let mut g = st.inner.lock().unwrap();
                    let session = g.persist.sessions.get("CODEX").cloned().unwrap_or_default();
                    let previous = g.persist.codex_baseline.as_ref().filter(|(id, _)| id == &session).map(|(_, t)| *t)
                        .or_else(|| (tid.as_ref() != Some(&session)).then(TurnTokens::default));
                    g.persist.codex_baseline = Some((session, total));
                    delta = previous.map(|p| TurnTokens {
                        input: total.input.saturating_sub(p.input),
                        cached: total.cached.saturating_sub(p.cached),
                        output: total.output.saturating_sub(p.output),
                    });
                }
                let mut g = st.global.lock().unwrap();
                let u = g.usage.entry("CODEX".into()).or_default();
                u.turns += 1;
                if let Some(t) = delta {
                    tokens = Some(t);
                    u.input_tokens += t.input;
                    u.cached_tokens += t.cached;
                    u.output_tokens += t.output;
                }
            }
            "turn.failed" | "error" => {
                let m = v
                    .pointer("/error/message")
                    .or_else(|| v.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("Codex error");
                error = Some(m.to_string());
            }
            _ => {}
        }
    });
    if let Err(e) = r {
        if error.is_none() && last_msg.is_none() {
            error = Some(if e.trim().is_empty() { "Codex exited with an error".into() } else { short(e.trim(), 600) });
        }
    }
    let limits = codex_rate_limits();
    if !limits.is_empty() {
        let mut g = st.global.lock().unwrap();
        let u = g.usage.entry("CODEX".into()).or_default();
        u.limits = limits;
        u.limits_at = now();
    }
    if error.is_some() && last_msg.is_none() && tid.is_some() {
        st.inner.lock().unwrap().persist.sessions.remove("CODEX");
    }
    TurnResult { tokens, text: last_msg, error }
}

// ───────────────────────────── loop ─────────────────────────────

fn has_marker(body: &str, m: &str) -> bool {
    body.lines().rev().take(3).any(|l| l.trim() == m || l.trim().ends_with(m))
}

/// 1_234_567 -> "1.23M", 312_000 -> "312k"
fn human(n: u64) -> String {
    if n >= 1_000_000 { format!("{:.2}M", n as f64 / 1e6) } else if n >= 1000 { format!("{}k", (n + 500) / 1000) } else { n.to_string() }
}

fn run_loop(app: AppHandle, st: Shared) {
    let mut done_streak: Vec<String> = vec![];
    let mut pass_streak = 0;
    // auto-compact bookkeeping: the compact turn runs inside this loop, then work resumes
    let mut auto_compact = false;
    let mut auto_failed = false;
    let mut finish_after_compact = false;
    let mut resume_agent: Option<String> = None;
    loop {
        if st.stop.load(Ordering::SeqCst) {
            break;
        }
        let (agent, turn, max) = {
            let g = st.inner.lock().unwrap();
            let a = g.persist.next_agent.clone().unwrap_or_else(|| "CLAUDE".into());
            (a, g.status.turn, st.max_turns())
        };
        if turn >= max {
            let _ = append_entry(&st.chat_path(), "SYSTEM", &format!("Turn limit ({max}) reached. Paused. Send a message to continue."));
            break;
        }

        let all = read_msgs(&st.chat_path());
        let tasks = read_msgs(&st.task_path());
        let parallel = {
            let g = st.inner.lock().unwrap();
            st.global.lock().unwrap().parallel && !g.compacting && g.exclusive.is_none() && g.owed.len() == 2 && max - turn >= 2
        };
        if parallel {
            {
                let mut g = st.inner.lock().unwrap();
                for a in AGENTS { g.workers.insert(a.into(), "Starting…".into()); }
                g.status.turn += 2;
            }
            emit_status(&app, &st);
            thread::scope(|scope| {
                for a in AGENTS {
                    let (app, st, all, tasks) = (&app, &st, &all, &tasks);
                    scope.spawn(move || {
                        PARALLEL_AGENT.set(Some(a));
                        let (resumed, from, context) = {
                            let g = st.inner.lock().unwrap();
                            let resumed = g.persist.sessions.contains_key(a);
                            let context = g.persist.compact_context.clone();
                            let from = if resumed { *g.persist.last_seen.get(a).unwrap_or(&0) }
                                else { context.as_ref().map(|(cut,_)| *cut).unwrap_or(all.len().saturating_sub(60)) };
                            (resumed, from.min(all.len()), context)
                        };
                        let msgs = all[from..].iter().filter(|m| m.who != a).cloned().collect::<Vec<_>>();
                        let mut prompt = build_prompt(&st.dir,a,resumed,&msgs,tasks);
                        if !resumed { if let Some((_,summary)) = context { prompt.push_str(&format!("\nEarlier conversation summary:\n{summary}")); } }
                        prompt.push_str("\nParallel mode: your teammate is already running on the same request. Work independently on your assigned files without waiting or handing off. Unless USER assigned ownership, Codex owns frontend and Claude owns backend. Leave overlapping edits to the owner.");
                        let run = |p: &str| if a == "CLAUDE" {run_claude(app,st,p)} else {run_codex(app,st,p)};
                        let mut result = run(&prompt);
                        let empty = |r: &TurnResult| r.error.is_none() && r.text.as_deref().is_none_or(|t| t.trim().is_empty());
                        // a run that ends without any chat message (killed CLI, empty final answer) used to vanish silently
                        if empty(&result) && !st.stop.load(Ordering::SeqCst) {
                            let retry = format!("{prompt}\nYour previous attempt ended without a chat message. Do the work again if needed and finish with your final chat message (use [[PASS]] alone only if you truly have nothing to add).");
                            result = run(&retry);
                        }
                        let silent = empty(&result) && !st.stop.load(Ordering::SeqCst);
                        let mut g = st.inner.lock().unwrap();
                        if silent { let _ = append_entry(&st.chat_path(),"SYSTEM",&format!("{a} finished without a reply (twice). Send a message to try again.")); }
                        g.workers.remove(a);
                        g.owed.retain(|name| name != a);
                        if !st.stop.load(Ordering::SeqCst) {
                            if let Some(t) = result.tokens { g.persist.cache_since_compact += t.cached; }
                            if let Some(body) = result.text.filter(|t| !t.trim().is_empty() && t.trim() != "[[PASS]]") {
                                let id = read_msgs(&st.chat_path()).len();
                                if append_entry(&st.chat_path(),a,&body).is_ok() {
                                    if let Some(t) = result.tokens {
                                        if a == "CODEX" { g.persist.codex_delta_from.get_or_insert(id); }
                                        g.persist.reply_tokens.insert(id,t);
                                    }
                                }
                            } else if let Some(err) = result.error { let _ = append_entry(&st.chat_path(),"SYSTEM",&format!("{a}: {}",short(&err,600))); }
                            g.persist.last_seen.insert(a.into(), all.len());
                            st.save(&g.persist);
                        }
                        drop(g);
                        emit_status(app,st);
                    });
                }
            });
            save_global(&st.global.lock().unwrap());
            let mut g = st.inner.lock().unwrap();
            if !st.stop.load(Ordering::SeqCst) && g.persist.cache_since_compact >= st.global.lock().unwrap().compact_threshold {
                g.compacting = true;
                auto_compact = true;
                finish_after_compact = true;
                continue;
            }
            break;
        }
        let (resumed, seen) = {
            let g = st.inner.lock().unwrap();
            (
                g.persist.sessions.contains_key(&agent),
                *g.persist.last_seen.get(&agent).unwrap_or(&0),
            )
        };
        let (compacting, context) = {
            let g = st.inner.lock().unwrap();
            (g.compacting, g.persist.compact_context.clone())
        };
        let from = if resumed { seen.min(all.len()) } else if let Some((cut, _)) = &context { (*cut).min(all.len()) } else if compacting { 0 } else { all.len().saturating_sub(60) };
        let new_msgs: Vec<Msg> = all[from..].iter().filter(|m| (compacting && !resumed) || m.who != agent).cloned().collect();
        let mut prompt = build_prompt(&st.dir, &agent, resumed, &new_msgs, &tasks);

        if !resumed {
            if let Some((_, summary)) = context { prompt.push_str(&format!("\nEarlier conversation summary:\n{summary}")); }
        }
        if compacting {
            prompt.push_str("\nThe user invoked /compact. Return only a concise handoff summary in the user's language covering goals, decisions, changed files, verification and outstanding work. Do not execute tasks or use tools.");
        }
        let (cache_before, context_before) = {
            let g = st.inner.lock().unwrap();
            (g.persist.cache_since_compact, g.persist.context_tokens.get(&agent).copied().unwrap_or(0))
        };
        {
            let mut g = st.inner.lock().unwrap();
            g.status.agent = Some(agent.clone());
            g.status.activity = vec![];
            g.status.log = vec![];
            g.status.subs = vec![];
            g.status.turn += 1;
            g.status.note = String::new();
        }
        emit_status(&app, &st);

        let res = if agent == "CLAUDE" { run_claude(&app, &st, &prompt) } else { run_codex(&app, &st, &prompt) };

        if st.stop.load(Ordering::SeqCst) {
            break;
        }

        if let Some(t) = res.tokens {
            st.inner.lock().unwrap().persist.cache_since_compact += t.cached;
        }
        if compacting {
            let mut g = st.inner.lock().unwrap();
            let ok = if let Some(summary) = res.text.clone().filter(|t| res.error.is_none() && !t.trim().is_empty()) {
                let summary_tokens = (summary.chars().count() as u64).div_ceil(3);
                g.persist.compact_context = Some((all.len(), summary));
                g.persist.sessions.clear();
                g.persist.last_seen.clear();
                g.persist.codex_baseline = None;
                g.persist.cache_since_compact = 0;
                g.persist.context_tokens.clear();
                let stats = CompactStats { time: now(), auto: auto_compact, agent: agent.clone(), cache_before, context_before, summary_tokens, turn_tokens: res.tokens };
                let mut line = format!(
                    "Context compacted{}. Cache reads: {} → 0",
                    if auto_compact { " (auto)" } else { "" },
                    human(cache_before)
                );
                if context_before > 0 { line.push_str(&format!(". Context: {} → ~{} (summary)", human(context_before), human(summary_tokens))); }
                else { line.push_str(&format!(". Summary ≈ {}", human(summary_tokens))); }
                if let Some(t) = res.tokens { line.push_str(&format!(". Compact turn: {} input · {} cached · {} output", human(t.input), human(t.cached), human(t.output))); }
                line.push('.');
                g.persist.last_compact = Some(stats);
                st.save(&g.persist);
                let _ = append_entry(&st.chat_path(), "SYSTEM", &line);
                true
            } else {
                let _ = append_entry(&st.chat_path(), "SYSTEM", if auto_compact { "Auto-compact failed; continuing without it." } else { "Could not compact context. Please retry." });
                false
            };
            if auto_compact {
                // hand the turn back to whoever was next and carry on (or stop if the work was over)
                g.compacting = false;
                g.persist.next_agent = resume_agent.take().or_else(|| Some(other(&agent).to_string()));
                st.save(&g.persist);
                drop(g);
                if !ok { auto_failed = true; }
                auto_compact = false;
                emit_status(&app, &st);
                if finish_after_compact { break; }
                continue;
            }
            break;
        }

        let mut pause = false;
        match (&res.text, &res.error) {
            // [[PASS]] alone: nothing is posted, the turn goes to the teammate.
            // The passer still owes its reply, so it gets the turn after.
            (Some(t), _) if t.trim() == "[[PASS]]" => {
                pass_streak += 1;
                if pass_streak >= 2 {
                    let _ = append_entry(&st.chat_path(), "SYSTEM", "Both agents passed. Paused until your next message.");
                    pause = true;
                }
            }
            (Some(t), _) if !t.trim().is_empty() => {
                pass_streak = 0;
                {
                    let mut g = st.inner.lock().unwrap();
                    let id = read_msgs(&st.chat_path()).len();
                    if append_entry(&st.chat_path(), &agent, t).is_ok() {
                        if let Some(tokens) = res.tokens {
                            if agent == "CODEX" { g.persist.codex_delta_from.get_or_insert(id); }
                            g.persist.reply_tokens.insert(id, tokens);
                        }
                    }
                }
                let nobody_owes = {
                    let mut g = st.inner.lock().unwrap();
                    g.owed.retain(|a| a != &agent);
                    g.owed.is_empty()
                };
                let addressed = st.inner.lock().unwrap().exclusive.clone();
                if addressed.as_deref() == Some(agent.as_str()) {
                    let mate = other(&agent).to_lowercase();
                    let lt = t.to_lowercase();
                    let called = lt.contains(&format!("@{mate}")) || (mate == "claude" && lt.contains("@клод")) || (mate == "codex" && lt.contains("@кодекс"));
                    if called {
                        st.inner.lock().unwrap().exclusive = None; // handed over: the team works together from here
                    } else {
                        pause = true;
                    }
                }
                if has_marker(t, "[[WAIT]]") && nobody_owes {
                    pause = true;
                    st.inner.lock().unwrap().status.note = format!("{agent} is waiting for you");
                }
                if has_marker(t, "[[DONE]]") {
                    if !done_streak.contains(&agent) {
                        done_streak.push(agent.clone());
                    }
                } else {
                    done_streak.clear();
                }
            }
            (_, Some(e)) => {
                let auth_problem = e.contains("auth") || e.contains("login") || e.contains("401");
                if auth_problem {
                    auth::refresh(&app);
                }
                let hint = if auth_problem {
                    if agent == "CLAUDE" {
                        "\n\nClick the red **Sign in** on the Claude chip at the top, then start again."
                    } else {
                        "\n\nClick the red **Sign in** on the Codex chip at the top, then start again."
                    }
                } else {
                    ""
                };
                let _ = append_entry(&st.chat_path(), "SYSTEM", &format!("{agent}: {}{hint}", short(e, 600)));
                pause = true;
            }
            (t, None) if t.as_deref().is_none_or(|t| t.trim().is_empty()) && !st.stop.load(Ordering::SeqCst) => {
                let _ = append_entry(&st.chat_path(), "SYSTEM", &format!("{agent} finished without a reply."));
            }
            _ => {}
        }

        {
            let mut g = st.inner.lock().unwrap();
            let n = all.len();
            g.persist.last_seen.insert(agent.clone(), n);
            g.persist.next_agent = Some(other(&agent).to_string());
            st.save(&g.persist);
        }
        save_global(&st.global.lock().unwrap());
        emit_status(&app, &st);

        let mut finish = pause;
        if done_streak.len() >= 2 {
            let _ = append_entry(&st.chat_path(), "SYSTEM", "Both agents marked the work done.");
            finish = true;
        }
        // auto-compact: cache reads since the last compact crossed the user's threshold
        if !auto_failed && !st.stop.load(Ordering::SeqCst) {
            let mut g = st.inner.lock().unwrap();
            let limit = st.global.lock().unwrap().compact_threshold;
            if g.persist.cache_since_compact >= limit {
                resume_agent = g.persist.next_agent.clone();
                g.persist.next_agent = Some(agent.clone()); // the one holding the live session writes the summary
                g.compacting = true;
                auto_compact = true;
                finish_after_compact = finish;
                drop(g);
                emit_status(&app, &st);
                continue;
            }
        }
        if finish {
            break;
        }
    }
    {
        let mut g = st.inner.lock().unwrap();
        g.status.running = false;
        g.status.agent = None;
        g.status.activity = vec![];
        st.save(&g.persist);
    }
    emit_status(&app, &st);
    if !st.stop.load(Ordering::SeqCst) {
        if let Err(e) = start_loop(&app, &st, true) {
            let _ = append_entry(&st.chat_path(), "SYSTEM", &format!("Queued message could not be delivered: {e}"));
        }
    }
}

fn publish_pending(st: &Chat, g: &mut Inner) -> Result<(), String> {
    let Some(msg) = g.persist.pending.front().cloned() else { return Ok(()); };
    let PendingMessage { text, body, as_task, route } = msg;
    let text = text.as_str();
    if text == "/compact" && body == text && route.is_none() {
        g.compacting = true;
        g.persist.next_agent = g.persist.recipient.clone().or_else(|| {
            read_msgs(&st.chat_path()).into_iter().rev().find(|m| AGENTS.contains(&m.who.as_str())).map(|m| m.who)
        }).or_else(|| Some("CODEX".into()));
        g.persist.pending.pop_front();
        st.save(&g.persist);
        return Ok(());
    }
    if as_task {
        append_entry(&st.task_path(), "USER", &body).map_err(|e| e.to_string())?;
        append_entry(&st.chat_path(), "USER", &format!("**Task:** {body}")).map_err(|e| e.to_string())?;
    } else {
        append_entry(&st.chat_path(), "USER", &body).map_err(|e| e.to_string())?;
    }
    // `route`: answers from a question card go back to the agent who asked,
    // and the team carries on normally (no one-turn @mention pause).
    let route = route.filter(|r| r == "CLAUDE" || r == "CODEX");
    let target = if route.is_some() { None } else { addressed_to(text).or_else(|| if named_first(text).is_none() { g.persist.recipient.as_deref() } else { None }) };
    let target_owned = target.map(str::to_owned);
    let target = target_owned.as_deref();
    if let Some(a) = route.as_deref().or(target).or_else(|| named_first(text)) {
        g.persist.next_agent = Some(a.to_string());
    }
    g.exclusive = target.map(|a| a.to_string());
    g.owed = match route.as_deref().or(target) {
        Some(a) => vec![a.to_string()],
        None => AGENTS.iter().map(|a| a.to_string()).collect(),
    };
    // a fresh chat is named after its first message
    if g.persist.title.is_empty() || g.persist.title == "New chat" {
        let clean: String = text.trim_start_matches(|c: char| c == '@' || c.is_whitespace()).to_string();
        g.persist.title = short(clean.lines().next().unwrap_or("Attachments"), 48);
    }
    g.persist.pending.pop_front();
    st.save(&g.persist);
    Ok(())
}

fn start_loop(app: &AppHandle, st: &Shared, only_pending: bool) -> Result<(), String> {
    {
        let mut g = st.inner.lock().unwrap();
        if g.status.running || (only_pending && g.persist.pending.is_empty()) { return Ok(()); }
        g.compacting = false;
        publish_pending(st, &mut g)?;
        st.stop.store(false, Ordering::SeqCst);
        g.status.running = true;
        g.status.turn = 0;
        g.status.note = String::new();
    }
    emit_status(app, st);
    let (a, s) = (app.clone(), st.clone());
    thread::spawn(move || {
        // a panic in the loop used to kill it silently: nobody answered and nothing was shown
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_loop(a.clone(), s.clone())));
        if let Err(p) = r {
            let why = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|x| x.to_string())).unwrap_or_default();
            let _ = append_entry(&s.chat_path(), "SYSTEM", &format!("Internal error in the agent loop: {}. Send a message to try again.", short(&why, 300)));
            let mut g = s.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.status.running = false; g.status.agent = None; g.workers.clear(); g.owed.clear();
            drop(g);
            emit_status(&a, &s);
        }
    });
    Ok(())
}

// ───────────────────────────── chats ─────────────────────────────

struct Hub {
    chats: Mutex<std::collections::BTreeMap<String, Shared>>,
    global: Arc<Mutex<Global>>,
}
type HubRef = Arc<Hub>;

static HUB: std::sync::OnceLock<HubRef> = std::sync::OnceLock::new();

fn hub() -> &'static HubRef {
    HUB.get().expect("hub not initialised")
}

fn get_chat(id: &str) -> Result<Shared, String> {
    hub().chats.lock().unwrap().get(id).cloned().ok_or_else(|| format!("no chat {id}"))
}

fn open_chat(id: &str, global: &Arc<Mutex<Global>>) -> Shared {
    let dir = chats_dir().join(id);
    let _ = fs::create_dir_all(&dir);
    for f in ["chat.txt", "task.txt"] {
        let p = dir.join(f);
        if !p.exists() {
            let _ = fs::write(&p, "");
        }
    }
    let mut persist: Persist = fs::read_to_string(dir.join(".state.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if persist.created.is_empty() {
        persist.created = now();
    }
    Arc::new(Chat {
        id: id.to_string(),
        dir,
        global: global.clone(),
        inner: Mutex::new(Inner {
            workers: HashMap::new(),
            compacting: false,
            persist,
            status: Status { claude_found: claude_bin().is_some(), codex_found: codex_bin().is_some(), ..Default::default() },
            exclusive: None,
            owed: vec![],
        }),
        stop: AtomicBool::new(false),
        child: Mutex::default(),
    })
}

#[derive(Serialize, Clone)]
struct ChatInfo {
    id: String,
    title: String,
    created: String,
    updated: String,
    preview: String,
    preview_who: String,
    count: usize,
    running: bool,
    agent: Option<String>,
    waiting: bool,
}

fn chat_info(c: &Shared) -> ChatInfo {
    let msgs = read_msgs(&c.chat_path());
    let g = c.inner.lock().unwrap();
    let last = msgs.iter().rev().find(|m| m.who != "SYSTEM").or(msgs.last());
    let waiting = !g.status.running
        && msgs.iter().rev().find(|m| m.who != "SYSTEM").map(|m| (m.who == "CLAUDE" || m.who == "CODEX") && m.body.contains("[[WAIT]]")).unwrap_or(false);
    ChatInfo {
        id: c.id.clone(),
        title: if g.persist.title.is_empty() { "New chat".into() } else { g.persist.title.clone() },
        created: g.persist.created.clone(),
        updated: last.map(|m| m.time.clone()).unwrap_or_else(|| g.persist.created.clone()),
        preview: last.map(|m| short(&m.body.replace("**Task:** ", "").replace("[[DONE]]", "").replace("[[WAIT]]", ""), 80)).unwrap_or_default(),
        preview_who: last.map(|m| m.who.clone()).unwrap_or_default(),
        count: msgs.len(),
        running: g.status.running,
        agent: g.status.agent.clone(),
        waiting,
    }
}

fn list_all() -> Vec<ChatInfo> {
    let chats: Vec<Shared> = hub().chats.lock().unwrap().values().cloned().collect();
    let mut v: Vec<ChatInfo> = chats.iter().map(chat_info).collect();
    v.sort_by(|a, b| b.updated.cmp(&a.updated).then(b.created.cmp(&a.created)));
    v
}

fn current_models() -> HashMap<String, models::Pick> {
    HUB.get().map(|h| h.global.lock().unwrap().models.clone()).unwrap_or_default()
}

fn emit_chats(app: &AppHandle) {
    if HUB.get().is_some() {
        let _ = app.emit("chats", list_all());
    }
}

/// The chat the user is looking at, for the manual /combined-work skill.
fn mark_active(id: &str) {
    let _ = fs::write(base_dir().join(".active"), id);
}

fn new_chat_id() -> String {
    let base = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut id = base.clone();
    let mut n = 2;
    while chats_dir().join(&id).exists() {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// One-time move of the old single chat (chat.txt/task.txt in the base folder) into chats/main.
fn migrate_legacy() {
    let old_chat = base_dir().join("chat.txt");
    let main = chats_dir().join("main");
    if !old_chat.exists() || main.exists() {
        return;
    }
    let _ = fs::create_dir_all(&main);
    let _ = fs::rename(&old_chat, main.join("chat.txt"));
    let _ = fs::rename(base_dir().join("task.txt"), main.join("task.txt"));
    // old state file held both: sessions stay with the chat, usage stays global
    let old: Value = fs::read_to_string(global_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    let mut p: Persist = serde_json::from_value(old).unwrap_or_default();
    p.title = "First chat".into();
    p.created = now();
    if let Ok(s) = serde_json::to_string_pretty(&p) {
        let _ = fs::write(main.join(".state.json"), s);
    }
}

// ───────────────────────────── commands ─────────────────────────────

#[derive(Serialize)]
struct Snapshot {
    chat: Vec<Msg>,
    tasks: Vec<Msg>,
    status: Status,
}

#[tauri::command]
fn list_chats() -> Vec<ChatInfo> {
    list_all()
}

#[tauri::command]
fn create_chat(app: AppHandle) -> String {
    let id = new_chat_id();
    let c = open_chat(&id, &hub().global);
    {
        let g = c.inner.lock().unwrap();
        c.save(&g.persist);
    }
    hub().chats.lock().unwrap().insert(id.clone(), c);
    mark_active(&id);
    emit_chats(&app);
    id
}

#[tauri::command]
fn rename_chat(app: AppHandle, chat: String, title: String) -> Result<(), String> {
    let c = get_chat(&chat)?;
    {
        let mut g = c.inner.lock().unwrap();
        g.persist.title = short(title.trim(), 80);
        c.save(&g.persist);
    }
    emit_status(&app, &c);
    Ok(())
}

/// Moves the chat folder to .trash (recoverable), never deletes it outright.
#[tauri::command]
fn delete_chat(app: AppHandle, chat: String) -> Result<(), String> {
    let c = hub().chats.lock().unwrap().remove(&chat).ok_or("no such chat")?;
    c.stop.store(true, Ordering::SeqCst);
    for ch in c.child.lock().unwrap().values_mut() {
        let _ = ch.kill();
    }
    let trash = base_dir().join(".trash");
    let _ = fs::create_dir_all(&trash);
    fs::rename(&c.dir, trash.join(format!("{}-{}", chat, chrono::Local::now().format("%H%M%S")))).map_err(|e| e.to_string())?;
    emit_chats(&app);
    Ok(())
}

#[tauri::command]
fn snapshot(chat: String) -> Result<Snapshot, String> {
    let c = get_chat(&chat)?;
    mark_active(&chat);
    Ok(Snapshot { chat: c.display_messages(&c.chat_path()), tasks: read_msgs(&c.task_path()), status: c.status() })
}

#[tauri::command]
fn save_attachment(chat: String, name: String, data: String) -> Result<String, String> {
    use base64::Engine;
    use std::io::Write;
    let st = get_chat(&chat)?;
    let dir = st.chat_path().with_file_name("attachments");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe: String = name.chars().take(100).map(|c| if c.is_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())?;
    for n in 1.. {
        let path = dir.join(format!("{n}-{safe}"));
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(&bytes) {
                    let _ = fs::remove_file(&path);
                    return Err(e.to_string());
                }
                return Ok(path.to_string_lossy().into_owned());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    unreachable!()
}

#[tauri::command]
fn send(app: AppHandle, chat: String, text: String, as_task: bool, autostart: bool, route: Option<String>, attachments: Option<Vec<String>>) -> Result<(), String> {
    let st = get_chat(&chat)?;
    let text = text.trim();
    if route.is_none() && attachments.as_ref().is_none_or(Vec::is_empty) && matches!(text, "/codex" | "/claude" | "/team") {
        {
            let mut g = st.inner.lock().unwrap();
            g.persist.recipient = match text { "/codex" => Some("CODEX".into()), "/claude" => Some("CLAUDE".into()), _ => None };
            st.save(&g.persist);
        }
        append_entry(&st.chat_path(), "SYSTEM", &format!("Default recipient: {}", &text[1..])).map_err(|e| e.to_string())?;
        emit_status(&app, &st);
        return Ok(());
    }
    let body = std::iter::once(text.to_owned()).chain(attachments.unwrap_or_default())
        .filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n");
    if body.is_empty() { return Ok(()); }
    {
        let mut g = st.inner.lock().unwrap();
        g.persist.pending.push_back(PendingMessage { text: text.into(), body, as_task, route });
        st.save(&g.persist);
    }
    if autostart { start_loop(&app, &st, true)?; }
    emit_status(&app, &st);
    Ok(())
}

/// Post a message as USER from inside the app (e.g. a terminal result), routed to `route`.
fn post_user(app: &AppHandle, chat: &str, text: &str, route: Option<String>) -> Result<(), String> {
    send(app.clone(), chat.to_string(), text.to_string(), false, true, route, None)
}

#[tauri::command]
fn start(app: AppHandle, chat: String) -> Result<(), String> {
    start_loop(&app, &get_chat(&chat)?, false)
}

#[tauri::command]
fn stop(app: AppHandle, chat: String) -> Result<(), String> {
    let st = get_chat(&chat)?;
    st.stop.store(true, Ordering::SeqCst);
    for c in st.child.lock().unwrap().values_mut() {
        let _ = c.kill();
    }
    {
        let mut g = st.inner.lock().unwrap();
        g.status.note = "stopped".into();
        g.exclusive = None;
    }
    emit_status(&app, &st);
    Ok(())
}

#[tauri::command]
fn set_max_turns(app: AppHandle, chat: String, n: u32) {
    {
        let mut g = hub().global.lock().unwrap();
        g.max_turns = n.clamp(2, 500);
        save_global(&g);
    }
    if let Ok(c) = get_chat(&chat) {
        emit_status(&app, &c);
    }
}

/// "Dec 15, 11:20pm" / "Dec 21, 6pm" (local time) -> unix seconds
fn parse_reset(text: &str) -> Option<i64> {
    use chrono::{Datelike, NaiveDateTime, TimeZone};
    let t = text.split('(').next()?.trim().to_lowercase();
    let (date, time) = t.split_once(", ")?;
    let time = time.trim();
    let time = if time.contains(':') { time.to_string() } else { time.replacen("am", ":00am", 1).replacen("pm", ":00pm", 1) };
    let now = chrono::Local::now();
    for year in [now.year(), now.year() + 1] {
        let s = format!("{year} {date} {time}");
        if let Ok(dt) = NaiveDateTime::parse_from_str(&s, "%Y %b %d %I:%M%p") {
            if let Some(local) = chrono::Local.from_local_datetime(&dt).single() {
                if local.timestamp() >= now.timestamp() - 86_400 {
                    return Some(local.timestamp());
                }
            }
        }
    }
    None
}

/// Claude Code's own `/usage` answers locally (no model call, no tokens), so it's free to poll.
fn claude_usage_limits() -> Option<Vec<Limit>> {
    let bin = claude_bin()?;
    let mut cmd = Command::new(bin);
    clean_env(&mut cmd);
    let out = cmd
        .current_dir(home())
        .args(["-p", "/usage", "--output-format", "json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    if v.get("is_error").and_then(|b| b.as_bool()).unwrap_or(false) {
        return None;
    }
    let text = v.get("result")?.as_str()?;
    let limits = parse_usage_text(text);
    (!limits.is_empty()).then_some(limits)
}

fn parse_usage_text(text: &str) -> Vec<Limit> {
    let mut limits = vec![];
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("Current ") else { continue };
        let Some((name, tail)) = rest.split_once(':') else { continue };
        let Some(pct) = tail.trim().split('%').next().and_then(|n| n.trim().parse::<f64>().ok()) else { continue };
        let name = name.trim().to_lowercase();
        let label = if name.starts_with("session") {
            "5h".to_string()
        } else if name.starts_with("week") {
            match name.split_once('(').map(|(_, m)| m.trim_end_matches(')').trim().to_string()) {
                Some(m) if m == "all models" => "week".to_string(),
                Some(m) => format!("week {m}"),
                None => "week".to_string(),
            }
        } else {
            name.clone()
        };
        let resets_at = tail.split("resets").nth(1).and_then(parse_reset);
        limits.push(Limit { label, pct, resets_at });
    }
    limits
}

static ACCOUNT_CLI: Mutex<()> = Mutex::new(());

/// Fresh account limits for both agents without spending a single token.
#[tauri::command(async)]
fn refresh_limits() -> HashMap<String, Usage> {
    let _guard = ACCOUNT_CLI.lock().unwrap();
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if last.is_some_and(|at| at.elapsed().as_secs() < 60) {
        return hub().global.lock().unwrap().usage.clone();
    }
    *last = Some(std::time::Instant::now());
    let claude = claude_usage_limits();
    let codex = codex_rate_limits();
    let mut g = hub().global.lock().unwrap();
    if let Some(l) = claude {
        let u = g.usage.entry("CLAUDE".into()).or_default();
        u.limits = l;
        u.limits_at = now();
    }
    if !codex.is_empty() {
        let u = g.usage.entry("CODEX".into()).or_default();
        u.limits = codex;
        u.limits_at = now();
    }
    save_global(&g);
    g.usage.clone()
}

#[tauri::command]
fn set_model(app: AppHandle, chat: String, agent: String, model: String, effort: String) -> Result<(), String> {
    models::validate(&agent, &model, &effort)?;
    {
        let mut g = hub().global.lock().unwrap();
        g.models.insert(agent, models::Pick { model, effort });
        save_global(&g);
    }
    if let Ok(c) = get_chat(&chat) {
        emit_status(&app, &c);
    }
    Ok(())
}

/// Manual Compact from the UI (same path as typing /compact; queued if the team is busy).
#[tauri::command]
fn compact_chat(app: AppHandle, chat: String) -> Result<(), String> {
    send(app, chat, "/compact".into(), false, true, None, None)
}

/// Auto-compact threshold in tokens of cache reads; one of COMPACT_THRESHOLDS.
#[tauri::command]
fn set_compact_threshold(app: AppHandle, chat: String, tokens: u64) -> Result<(), String> {
    if !COMPACT_THRESHOLDS.contains(&tokens) {
        return Err(format!("threshold must be one of {COMPACT_THRESHOLDS:?}"));
    }
    {
        let mut g = hub().global.lock().unwrap();
        g.compact_threshold = tokens;
        save_global(&g);
    }
    if let Ok(c) = get_chat(&chat) { emit_status(&app, &c); }
    Ok(())
}

/// Lean Claude launch on/off. Off = Claude Code's normal context with the user's MCP connectors,
/// skills and all tools (about 15k more tokens on every turn). Applies to the next turn.
#[tauri::command]
fn set_parallel(app: AppHandle, chat: String, on: bool) -> Result<(), String> {
    let st = get_chat(&chat)?;
    { let mut g = hub().global.lock().unwrap(); g.parallel = on; save_global(&g); }
    emit_status(&app,&st);
    Ok(())
}

#[tauri::command]
fn set_claude_lean(app: AppHandle, chat: String, on: bool) {
    {
        let mut g = hub().global.lock().unwrap();
        g.claude_lean = on;
        save_global(&g);
    }
    if let Ok(c) = get_chat(&chat) { emit_status(&app, &c); }
}

/// Working folder for this chat's agents. Empty string = back to the chat folder.
/// Claude sessions are tied to their cwd, so the sessions restart (history is re-sent as usual).
#[tauri::command]
fn set_workdir(app: AppHandle, chat: String, path: String) -> Result<(), String> {
    let st = get_chat(&chat)?;
    let path = path.trim();
    let new = if path.is_empty() { None } else {
        let p = PathBuf::from(path.strip_prefix("~/").map(|r| home().join(r).display().to_string()).unwrap_or_else(|| path.to_string()));
        if !p.is_dir() { return Err(format!("not a folder: {}", p.display())); }
        Some(p.display().to_string())
    };
    {
        let mut g = st.inner.lock().unwrap();
        if g.status.running { return Err("Agents are working; change the folder when they finish".into()); }
        if g.persist.workdir != new {
            g.persist.workdir = new;
            g.persist.sessions.clear();
            g.persist.last_seen.clear();
            g.persist.codex_baseline = None;
            g.persist.next_agent = None;
            g.persist.cache_since_compact = 0;
            g.persist.context_tokens.clear();
            st.save(&g.persist);
        }
    }
    emit_status(&app, &st);
    Ok(())
}

/// Native folder picker (zenity / kdialog). Ok(None) = cancelled; Err = no dialog available,
/// the UI should fall back to a text field.
#[tauri::command]
fn pick_folder(start: Option<String>) -> Result<Option<String>, String> {
    let start = start.filter(|s| Path::new(s).is_dir()).unwrap_or_else(|| home().display().to_string());
    let attempts: [(&str, Vec<String>); 2] = [
        ("zenity", vec!["--file-selection".into(), "--directory".into(), "--title=Choose working folder".into(), format!("--filename={}/", start.trim_end_matches('/'))]),
        ("kdialog", vec!["--getexistingdirectory".into(), start.clone()]),
    ];
    for (bin, args) in attempts {
        let Some(path) = in_path(bin) else { continue };
        let out = Command::new(path).args(&args).output().map_err(|e| e.to_string())?;
        let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Ok(if out.status.success() && !picked.is_empty() { Some(picked) } else { None });
    }
    Err("No folder dialog found (install zenity or kdialog)".into())
}

#[tauri::command]
fn reset_sessions(app: AppHandle, chat: String) -> Result<(), String> {
    let st = get_chat(&chat)?;
    {
        let mut g = st.inner.lock().unwrap();
        g.persist.sessions.clear();
        g.persist.last_seen.clear();
        g.persist.next_agent = None;
        st.save(&g.persist);
    }
    emit_status(&app, &st);
    Ok(())
}

#[tauri::command]
fn read_image(path: String) -> Result<String, String> {
    use base64::Engine;
    let p = if let Some(rest) = path.strip_prefix("~/") { home().join(rest) } else if Path::new(&path).is_absolute() { PathBuf::from(&path) } else { base_dir().join(&path) };
    let bytes = fs::read(&p).map_err(|e| e.to_string())?;
    if bytes.len() > 25 * 1024 * 1024 {
        return Err("file too large".into());
    }
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("png").to_lowercase();
    let mime = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => "image/png",
    };
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

static LAUNCH_SOUND: &[u8] = include_bytes!("../assets/launch.wav");

/// Plays the launch jingle in sync with the splash animation (the WebView has
/// no Opus/WebM decoders, so audio goes straight to PipeWire).
#[tauri::command]
fn play_launch_sound() {
    thread::spawn(|| {
        let dir = std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
        let path = dir.join("combined-launch.wav");
        if fs::metadata(&path).map(|m| m.len() as usize != LAUNCH_SOUND.len()).unwrap_or(true) {
            if fs::write(&path, LAUNCH_SOUND).is_err() {
                return;
            }
        }
        for player in ["pw-play", "paplay"] {
            if Command::new(player).arg(&path).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok() {
                return;
            }
        }
    });
}

/// Test hooks (inert unless COMBINED_SELFTEST_SCROLL is set): the UI benchmarks its own scrolling.
#[tauri::command]
fn selftest_flags() -> String {
    std::env::var("COMBINED_SELFTEST_SCROLL").unwrap_or_default()
}

#[tauri::command]
fn debug_log(msg: String) {
    println!("[ui] {msg}");
}

#[tauri::command]
fn open_path(path: String) {
    let _ = Command::new("xdg-open").arg(path).spawn();
}

// ───────────────────────────── main ─────────────────────────────

fn watch_files(app: AppHandle) {
    thread::spawn(move || {
        let stamp = |p: &Path| fs::metadata(p).ok().map(|m| (m.modified().ok(), m.len()));
        let mut seen: HashMap<(String, &'static str), Option<(Option<SystemTime>, u64)>> = HashMap::new();
        loop {
            thread::sleep(Duration::from_millis(400));
            let chats: Vec<Shared> = hub().chats.lock().unwrap().values().cloned().collect();
            let mut changed = false;
            for c in chats {
                for (kind, path) in [("chat", c.chat_path()), ("tasks", c.task_path())] {
                    let now = stamp(&path);
                    let key = (c.id.clone(), kind);
                    if seen.get(&key) != Some(&now) {
                        let first = !seen.contains_key(&key);
                        seen.insert(key, now);
                        if !first {
                            let _ = app.emit(kind, serde_json::json!({ "chat": c.id, "msgs": c.display_messages(&path) }));
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                emit_chats(&app);
            }
        }
    });
}

// An abstract Linux socket is released by the kernel on exit, including crashes.
fn instance_listener() -> std::io::Result<Option<std::os::unix::net::UnixListener>> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::{fs::MetadataExt, net::{SocketAddr, UnixListener, UnixStream}};
    fs::create_dir_all(base_dir())?;
    let dir = fs::metadata(base_dir())?;
    let addr = SocketAddr::from_abstract_name(format!("combined-{}-{}", dir.dev(), dir.ino()).as_bytes())?;
    match UnixListener::bind_addr(&addr) {
        Ok(listener) => Ok(Some(listener)),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            UnixStream::connect_addr(&addr)?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn main() {
    let Some(listener) = instance_listener().expect("cannot acquire Combined instance") else { return };
    let _ = fs::create_dir_all(chats_dir());
    migrate_legacy();
    let global = Arc::new(Mutex::new(load_global()));
    let mut chats = std::collections::BTreeMap::new();
    if let Ok(rd) = fs::read_dir(chats_dir()) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                let id = e.file_name().to_string_lossy().to_string();
                chats.insert(id.clone(), open_chat(&id, &global));
            }
        }
    }
    if chats.is_empty() {
        let id = new_chat_id();
        chats.insert(id.clone(), open_chat(&id, &global));
    }
    let _ = HUB.set(Arc::new(Hub { chats: Mutex::new(chats), global }));
    let _ = AGENTS;

    tauri::Builder::default()
        .manage(voice::new())
        .invoke_handler(tauri::generate_handler![list_chats, create_chat, rename_chat, delete_chat, snapshot, save_attachment, send, start, stop, set_max_turns, reset_sessions, compact_chat, set_compact_threshold, set_parallel, set_claude_lean, set_workdir, pick_folder, read_image, open_path, play_launch_sound, auth::auth_status, auth::auth_login, models::get_models, set_model, refresh_limits, selftest_flags, debug_log, term::term_run, term::term_write, term::term_resize, term::term_kill, voice::voice_start, voice::voice_stop, voice::voice_cancel, voice::voice_release])
        .setup(move |app| {
            let window = app.get_webview_window("main").expect("main window");
            thread::spawn(move || {
                for request in listener.incoming() {
                    if request.is_ok() {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                }
            });
            watch_files(app.handle().clone());
            // Test hook (off unless the env var is set): after start, post this
            // text as USER into the newest chat, exactly like typing it.
            if let Ok(msg) = std::env::var("COMBINED_SELFTEST_MSG") {
                let h = app.handle().clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(800));
                    if let Some(c) = list_all().first() {
                        let _ = send(h, c.id.clone(), msg, false, true, None, None);
                    }
                });
            }
            Ok(())
        })
        .on_window_event(move |w, e| {
            if let tauri::WindowEvent::Destroyed = e {
                let vs: State<voice::SharedVoice> = w.state();
                voice::shutdown(&vs);
                term::shutdown();
                for st in hub().chats.lock().unwrap().values() {
                    st.stop.store(true, Ordering::SeqCst);
                    for c in st.child.lock().unwrap().values_mut() {
                        let _ = c.kill();
                    }
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Combined");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_usage_reset_times() {
        let a = parse_reset("Dec 15, 11:20pm (Europe/Kyiv)").expect("time with minutes");
        let b = parse_reset("Dec 21, 6pm (Europe/Kyiv)").expect("hour only");
        let fmt = |t: i64| chrono::DateTime::from_timestamp(t, 0).unwrap().with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string();
        assert_eq!(fmt(a), "12-15 23:20");
        assert_eq!(fmt(b), "12-21 18:00");
    }

    #[test]
    fn parses_claude_usage_text() {
        let t = "You are currently using your subscription\n\nCurrent session: 73% used · resets Dec 15, 11:20pm (Europe/Kyiv)\nCurrent week (all models): 41% used · resets Dec 21, 6pm (Europe/Kyiv)\nCurrent week (Opus): 12% used · resets Dec 21, 6pm (Europe/Kyiv)\n\nLast 24h · 638 requests";
        let l = parse_usage_text(t);
        let got: Vec<(String, f64, bool)> = l.iter().map(|x| (x.label.clone(), x.pct, x.resets_at.is_some())).collect();
        assert_eq!(got, vec![("5h".into(), 73.0, true), ("week".into(), 41.0, true), ("week opus".into(), 12.0, true)]);
    }

    #[test]
    fn names_order_first_turn() {
        assert_eq!(named_first("Claude, скажи первым привет, а Codex ответит второй"), Some("CLAUDE"));
        assert_eq!(named_first("Кодекс начинает, потом клод"), Some("CODEX"));
        assert_eq!(named_first("привет всем"), None);
    }
}

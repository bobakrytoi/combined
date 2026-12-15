//! Which model (and how much effort) each agent runs with.
//! Empty strings mean "whatever the CLI defaults to".

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::fs;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Pick {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Opt {
    id: String,
    label: String,
    hint: String,
    efforts: Vec<String>,
    default_effort: String,
}

#[derive(Serialize)]
pub struct Catalog {
    options: Vec<Opt>,
    current: Pick,
}

const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

const CLAUDE_ALIASES: [(&str, &str, &str); 5] = [
    ("", "Default", "Claude Code's default"),
    ("fable", "Fable", "most capable"),
    ("opus", "Opus", "strong all-rounder"),
    ("sonnet", "Sonnet", "fast and capable"),
    ("haiku", "Haiku", "fastest, cheapest"),
];

/// "claude-opus-5-5" -> "Opus 5.5"
fn pretty(id: &str) -> String {
    let rest = id.trim_start_matches("claude-");
    let mut parts = rest.split('-');
    let fam = parts.next().unwrap_or(rest);
    let ver: Vec<&str> = parts.take_while(|p| p.chars().all(|c| c.is_ascii_digit()) && p.len() <= 2).collect();
    let mut name: String = fam.chars().next().map(|c| c.to_uppercase().collect::<String>() + &fam[c.len_utf8()..]).unwrap_or_default();
    if !ver.is_empty() {
        name.push(' ');
        name.push_str(&ver.join("."));
    }
    name
}

/// Ask the CLI which concrete model each alias means. It prints that in its very first
/// line (the init event), before talking to the API, so we stop it right there.
fn resolve_claude() -> HashMap<String, String> {
    let Some(bin) = crate::claude_bin() else { return HashMap::new() };
    CLAUDE_ALIASES.iter().filter_map(|(alias, _, _)| {
        let alias = alias.to_string();
        let mut cmd = Command::new(&bin);
        crate::clean_env(&mut cmd);
        cmd.current_dir(crate::home())
            .args(["-p", "x", "--output-format", "stream-json", "--verbose", "--max-turns", "1"]);
        if !alias.is_empty() {
            cmd.args(["--model", &alias]);
        }
        let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let mut line = String::new();
        let _ = BufReader::new(child.stdout.take()?).read_line(&mut line);
        let _ = child.kill();
        let _ = child.wait();
        let v: Value = serde_json::from_str(&line).ok()?;
        v.get("model").and_then(|m| m.as_str()).map(|m| (alias, m.to_string()))
    }).collect()
}

fn claude_options(resolved: &HashMap<String, String>) -> Vec<Opt> {
    let e: Vec<String> = CLAUDE_EFFORTS.iter().map(|s| s.to_string()).collect();
    CLAUDE_ALIASES
        .iter()
        .map(|(id, label, hint)| {
            let concrete = resolved.get(*id).map(|m| pretty(m));
            let label = match (id.is_empty(), concrete) {
                (true, Some(c)) => format!("Default · {c}"),
                (false, Some(c)) => c,
                (_, None) => label.to_string(),
            };
            Opt { id: id.to_string(), label, hint: hint.to_string(), efforts: e.clone(), default_effort: String::new() }
        })
        .collect()
}

/// The model catalog straight from the Codex CLI, so new models show up by themselves.
fn codex_options() -> Vec<Opt> {
    let mut out = vec![Opt { id: String::new(), label: "Default".into(), hint: "whatever Codex is set to".into(), efforts: vec![], default_effort: String::new() }];
    if let Some(bin) = crate::codex_bin() {
        if let Ok(o) = Command::new(bin).args(["debug", "models"]).current_dir(crate::home()).stdin(Stdio::null()).stderr(Stdio::null()).output() {
            if let Ok(v) = serde_json::from_slice::<Value>(&o.stdout) {
                let mut list: Vec<&Value> = v.get("models").and_then(|m| m.as_array()).map(|a| a.iter().collect()).unwrap_or_default();
                list.retain(|m| m.get("visibility").and_then(|s| s.as_str()) == Some("list"));
                list.sort_by_key(|m| m.get("priority").and_then(|p| p.as_i64()).unwrap_or(999));
                for m in list {
                    let Some(slug) = m.get("slug").and_then(|s| s.as_str()) else { continue };
                    let efforts: Vec<String> = m
                        .get("supported_reasoning_levels")
                        .and_then(|a| a.as_array())
                        .map(|a| a.iter().filter_map(|x| x.get("effort").and_then(|e| e.as_str()).or(x.as_str())).map(|s| s.to_string()).collect())
                        .unwrap_or_default();
                    out.push(Opt {
                        id: slug.to_string(),
                        label: m.get("display_name").and_then(|s| s.as_str()).unwrap_or(slug).to_string(),
                        hint: m.get("description").and_then(|s| s.as_str()).unwrap_or("").chars().take(60).collect(),
                        efforts,
                        default_effort: m.get("default_reasoning_level").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                    });
                }
            }
        }
    }
    // the default entry offers every effort any model supports
    let mut all: Vec<String> = vec![];
    for o in &out {
        for e in &o.efforts {
            if !all.contains(e) {
                all.push(e.clone());
            }
        }
    }
    out[0].efforts = all;
    out
}

#[derive(Serialize, Deserialize)]
struct Cached {
    updated: i64,
    options: Vec<Opt>,
}

static CATALOG_LOCK: Mutex<()> = Mutex::new(());

fn options(key: &str, refresh: bool) -> Vec<Opt> {
    let _guard = CATALOG_LOCK.lock().unwrap();
    let path = crate::base_dir().join(format!(".models-{key}.json"));
    let cached = fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Cached>(&b).ok())
        .filter(|c| !c.options.is_empty());
    let now = chrono::Utc::now().timestamp();
    if refresh && !cached.as_ref().is_some_and(|c| (0..86400).contains(&(now - c.updated))) {
        let (opts, complete) = if key == "CLAUDE" {
            let map = resolve_claude();
            (claude_options(&map), map.len() == CLAUDE_ALIASES.len())
        } else {
            let opts = codex_options();
            let complete = opts.len() > 1;
            (opts, complete)
        };
        if complete {
            let entry = Cached { updated: now, options: opts };
            let tmp = path.with_extension("tmp");
            if let Ok(data) = serde_json::to_vec(&entry) {
                if fs::write(&tmp, data).is_ok() { let _ = fs::rename(tmp, path); }
            }
            return entry.options;
        }
        if cached.is_none() { return opts; }
    }
    cached.map(|c| c.options).unwrap_or_else(|| if key == "CLAUDE" {
        claude_options(&HashMap::new())
    } else {
        vec![Opt { id: String::new(), label: "Default".into(), hint: String::new(), efforts: vec![], default_effort: String::new() }]
    })
}

#[tauri::command(async)]
pub fn get_models(refresh: Option<String>) -> HashMap<&'static str, Catalog> {
    let picks = crate::current_models();
    ["CLAUDE", "CODEX"].into_iter().map(|key| (key, Catalog {
        options: options(key, refresh.as_deref() == Some(key)),
        current: picks.get(key).cloned().unwrap_or_default(),
    })).collect()
}

/// Only accepts values we know the CLI understands (no arbitrary flags from the UI).
pub fn validate(agent: &str, model: &str, effort: &str) -> Result<(), String> {
    if !matches!(agent, "CLAUDE" | "CODEX") { return Err("unknown agent".into()); }
    let opts = options(agent, false);
    let o = opts.iter().find(|o| o.id == model).ok_or("unknown model")?;
    if !effort.is_empty() && !o.efforts.iter().any(|e| e == effort) {
        return Err("that effort level is not available for this model".into());
    }
    Ok(())
}

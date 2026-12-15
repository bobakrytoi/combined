//! Sign-in status for the two agent CLIs, and an in-app way to sign in.
//!
//! Status: `claude auth status --json` and `codex login status`.
//! Sign-in needs a real terminal (browser OAuth, sometimes a pasted code),
//! so we open the user's terminal with the login command and re-check when it closes.

use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use tauri::{AppHandle, Emitter};

#[derive(Serialize, Clone, Default)]
pub struct Auth {
    /// "in" | "out" | "missing" (CLI not found) | "error"
    state: &'static str,
    /// human-readable: "Claude subscription", "ChatGPT account", …
    detail: String,
    /// ISO time the login expires, when the CLI tells us
    expires: Option<String>,
}

fn claude_status() -> Auth {
    let Some(bin) = crate::claude_bin() else {
        return Auth { state: "missing", detail: "Claude CLI not found".into(), ..Default::default() };
    };
    let mut cmd = Command::new(bin);
    crate::clean_env(&mut cmd);
    let out = cmd.current_dir(crate::home()).args(["auth", "status", "--json"]).stdin(Stdio::null()).output();
    let Ok(out) = out else {
        return Auth { state: "error", detail: "could not run claude".into(), ..Default::default() };
    };
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
        return Auth { state: "error", detail: String::from_utf8_lossy(&out.stderr).trim().to_string(), ..Default::default() };
    };
    let logged = v.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false);
    let method = v.get("authMethod").and_then(|s| s.as_str()).unwrap_or("none");
    let who = ["email", "emailAddress", "account", "organizationName"]
        .iter()
        .find_map(|k| v.get(*k).and_then(|s| s.as_str()).map(|s| s.to_string()));
    let detail = match (logged, method) {
        (false, _) => "Not signed in".to_string(),
        (true, "claudeai") | (true, "oauth") => "Claude subscription".to_string(),
        (true, "console") => "Anthropic Console (API billing)".to_string(),
        (true, "apiKey") | (true, "api_key") => "API key".to_string(),
        (true, m) => m.to_string(),
    };
    let detail = match who {
        Some(w) if logged => format!("{detail} · {w}"),
        _ => detail,
    };
    Auth {
        state: if logged { "in" } else { "out" },
        detail,
        expires: v.get("loginExpiresAt").and_then(|s| s.as_str()).map(|s| s.to_string()),
    }
}

fn codex_status() -> Auth {
    let Some(bin) = crate::codex_bin() else {
        return Auth { state: "missing", detail: "Codex CLI not found".into(), ..Default::default() };
    };
    let out = Command::new(bin).args(["login", "status"]).current_dir(crate::home()).stdin(Stdio::null()).output();
    let Ok(out) = out else {
        return Auth { state: "error", detail: "could not run codex".into(), ..Default::default() };
    };
    // codex prints the status on stderr in some versions, stdout in others
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
    let logged = out.status.success() && line.to_lowercase().starts_with("logged in");
    let detail = if logged {
        line.trim_start_matches("Logged in using ").trim_start_matches("Logged in ").to_string()
    } else {
        "Not signed in".to_string()
    };
    let detail = if detail == "ChatGPT" { "ChatGPT account".to_string() } else { detail };
    Auth { state: if logged { "in" } else { "out" }, detail, expires: None }
}

type Accounts = HashMap<&'static str, Auth>;
static RECENT: std::sync::Mutex<Option<(std::time::Instant, Accounts)>> = std::sync::Mutex::new(None);

fn status_all() -> Accounts {
    let mut recent = RECENT.lock().unwrap();
    if let Some((at, cached)) = recent.as_ref() {
        if at.elapsed().as_secs() < 60 { return cached.clone(); }
    }
    let _guard = crate::ACCOUNT_CLI.lock().unwrap();
    let c = claude_status();
    let x = codex_status();
    let mut m = HashMap::new();
    m.insert("CLAUDE", c);
    m.insert("CODEX", x);
    *recent = Some((std::time::Instant::now(), m.clone()));
    m
}

#[tauri::command(async)]
pub fn auth_status() -> HashMap<&'static str, Auth> {
    status_all()
}

/// The user's terminal emulator: $TERMINAL, then common ones.
fn terminal() -> Option<String> {
    if let Ok(t) = std::env::var("TERMINAL") {
        if !t.trim().is_empty() {
            return Some(t);
        }
    }
    ["kitty", "foot", "alacritty", "wezterm", "ghostty", "konsole", "gnome-terminal", "xterm"]
        .iter()
        .find(|t| crate::in_path(t).is_some())
        .map(|t| t.to_string())
}

#[tauri::command]
pub fn auth_login(app: AppHandle, agent: String) -> Result<(), String> {
    let (bin, args): (PathBuf, &str) = match agent.as_str() {
        "CLAUDE" => (crate::claude_bin().ok_or("Claude CLI not found")?, "auth login"),
        "CODEX" => (crate::codex_bin().ok_or("Codex CLI not found")?, "login"),
        _ => return Err("unknown agent".into()),
    };
    let term = terminal().ok_or("no terminal emulator found (set $TERMINAL)")?;
    let name = if agent == "CLAUDE" { "Claude" } else { "Codex" };
    let script = format!(
        "printf '\\n  Combined · sign in to {name}\\n\\n'; '{bin}' {args}; printf '\\n  Done. Press Enter to close this window.'; read _",
        bin = bin.display()
    );
    let mut cmd = Command::new(&term);
    crate::clean_env(&mut cmd);
    // -e works for kitty/foot/alacritty/xterm/konsole; gnome-terminal wants --
    if term.ends_with("gnome-terminal") {
        cmd.args(["--wait", "--", "sh", "-c", &script]);
    } else if term.ends_with("kitty") {
        cmd.args(["--title", &format!("Sign in to {name}"), "sh", "-c", &script]);
    } else {
        cmd.args(["-e", "sh", "-c", &script]);
    }
    let mut child = cmd
        .current_dir(crate::home())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot open {term}: {e}"))?;
    let _ = app.emit("auth-pending", agent.clone());
    thread::spawn(move || {
        let _ = child.wait();
        *RECENT.lock().unwrap() = None;
        let _ = app.emit("auth", status_all());
    });
    Ok(())
}

/// Re-check after something may have changed (e.g. an agent hit an auth error).
pub fn refresh(app: &AppHandle) {
    let app = app.clone();
    thread::spawn(move || {
        let _ = app.emit("auth", status_all());
    });
}

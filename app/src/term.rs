//! Built-in terminal for commands that need a human: sudo passwords, interactive prompts.
//!
//! An agent puts a ```run block in the chat; USER clicks "Run in terminal"; the command runs
//! in a real PTY shown with xterm.js. Keystrokes (including a sudo password) go straight
//! into the PTY. sudo turns echo off, so the password never appears in the output, the
//! log or the chat. When the command exits, its exit code and the tail of its output go
//! back to the agent that asked.

use base64::Engine;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{AppHandle, Emitter};

struct Term {
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

static TERMS: Mutex<Option<HashMap<u64, Term>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn with_terms<R>(f: impl FnOnce(&mut HashMap<u64, Term>) -> R) -> R {
    let mut g = TERMS.lock().unwrap();
    f(g.get_or_insert_with(HashMap::new))
}

#[derive(Serialize, Clone)]
struct Data {
    id: u64,
    b64: String,
}

#[derive(Serialize, Clone)]
struct Exit {
    id: u64,
    code: i64,
}

/// Drop ANSI escapes and carriage-return redraws so the tail reads cleanly in the chat.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    while let Some(&n) = chars.peek() {
                        chars.next();
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC … BEL or ESC \
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        } else if c == '\r' {
            if chars.peek() != Some(&'\n') {
                // a bare CR redraws the line: keep only what comes after it
                if let Some(i) = out.rfind('\n') {
                    out.truncate(i + 1);
                } else {
                    out.clear();
                }
            }
        } else if c != '\u{7}' && (c >= ' ' || c == '\n' || c == '\t') {
            out.push(c);
        }
    }
    out
}

fn expand(dir: &str) -> PathBuf {
    let d = dir.trim();
    if d.is_empty() {
        return crate::home();
    }
    if let Some(rest) = d.strip_prefix("~/") {
        return crate::home().join(rest);
    }
    if d == "~" {
        return crate::home();
    }
    PathBuf::from(d)
}

/// Start `command` in a PTY. Returns the terminal id.
#[tauri::command]
pub fn term_run(app: AppHandle, chat: String, command: String, cwd: String, asker: Option<String>, standalone: Option<bool>, cols: u16, rows: u16) -> Result<u64, String> {
    let command = command.trim().to_string();
    if command.is_empty() {
        return Err("empty command".into());
    }
    let dir = expand(&cwd);
    let dir = if dir.is_dir() { dir } else { crate::home() };
    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize { rows: rows.max(5), cols: cols.max(20), pixel_width: 0, pixel_height: 0 })
        .map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new("bash");
    cmd.args(["-lc", &command]);
    cmd.cwd(&dir);
    cmd.env("TERM", "xterm-256color");
    for k in ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"] {
        cmd.env_remove(k);
    }
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let killer = child.clone_killer();
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    with_terms(|t| t.insert(id, Term { writer, master: pair.master, killer }));

    // output → UI (and a rolling copy for the chat summary)
    let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (app2, tail2) = (app.clone(), tail.clone());
    let reader_done = thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let _ = app2.emit("term-data", Data { id, b64: base64::engine::general_purpose::STANDARD.encode(&buf[..n]) });
                    let mut t = tail2.lock().unwrap();
                    t.extend_from_slice(&buf[..n]);
                    let len = t.len();
                    if len > 64 * 1024 {
                        t.drain(..len - 64 * 1024);
                    }
                }
            }
        }
    });

    thread::spawn(move || {
        let code = child.wait().map(|s| s.exit_code() as i64).unwrap_or(-1);
        // the PTY closes once the master is dropped; let the reader drain first
        with_terms(|t| t.remove(&id));
        let _ = reader_done.join();
        let _ = app.emit("term-exit", Exit { id, code });
        if standalone == Some(true) { return; }
        let raw = String::from_utf8_lossy(&tail.lock().unwrap()).to_string();
        let text = plain(&raw);
        let lines: Vec<&str> = text.lines().map(|l| l.trim_end()).filter(|l| !l.is_empty()).collect();
        let shown: Vec<&str> = lines.iter().rev().take(40).rev().cloned().collect();
        let cut = if lines.len() > shown.len() { format!("… {} earlier lines not shown\n", lines.len() - shown.len()) } else { String::new() };
        let fence = if shown.iter().any(|l| l.contains("```")) { "~~~" } else { "```" };
        let msg = format!(
            "**Ran in terminal** (in `{}`) → exit code **{code}**\n```bash\n{command}\n```\nOutput:\n{fence}\n{cut}{}\n{fence}",
            dir.display().to_string().replace(&crate::home().display().to_string(), "~"),
            if shown.is_empty() { "(no output)".to_string() } else { shown.join("\n") },
        );
        let _ = crate::post_user(&app, &chat, &msg, asker);
    });
    Ok(id)
}

#[tauri::command]
pub fn term_write(id: u64, data: String) -> Result<(), String> {
    with_terms(|t| match t.get_mut(&id) {
        Some(term) => {
            term.writer.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
            term.writer.flush().map_err(|e| e.to_string())
        }
        None => Err("terminal closed".into()),
    })
}

#[tauri::command]
pub fn term_resize(id: u64, cols: u16, rows: u16) {
    with_terms(|t| {
        if let Some(term) = t.get(&id) {
            let _ = term.master.resize(PtySize { rows: rows.max(5), cols: cols.max(20), pixel_width: 0, pixel_height: 0 });
        }
    });
}

#[tauri::command]
pub fn term_kill(id: u64) {
    with_terms(|t| {
        if let Some(term) = t.get_mut(&id) {
            let _ = term.killer.kill();
        }
    });
}

/// Kill everything on app exit.
pub fn shutdown() {
    with_terms(|t| {
        for term in t.values_mut() {
            let _ = term.killer.kill();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn password_reaches_the_command_but_never_the_output() {
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        use std::io::{Read, Write};
        let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 }).unwrap();
        let mut cmd = CommandBuilder::new("bash");
        // like sudo: prompt, read without echo, then use it
        cmd.args(["-c", "read -s -p '[sudo] password: ' pw; echo; echo \"len=${#pw}\""]);
        let mut child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let mut w = pair.master.take_writer().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        w.write_all(b"hunter2secret\r").unwrap();
        w.flush().unwrap();
        let code = child.wait().unwrap().exit_code();
        drop(w);
        drop(pair.master);
        let mut out = String::new();
        let _ = reader.read_to_string(&mut out);
        let out = plain(&out);
        assert_eq!(code, 0);
        assert!(out.contains("[sudo] password:"), "prompt shown: {out:?}");
        assert!(out.contains("len=13"), "command got the password: {out:?}");
        assert!(!out.contains("hunter2secret"), "password leaked into output: {out:?}");
    }

    #[test]
    fn strips_ansi_and_redraws() {
        assert_eq!(plain("\u{1b}[1;32mok\u{1b}[0m\r\n"), "ok\n");
        assert_eq!(plain("10%\r50%\r100%\ndone\n"), "100%\ndone\n");
        assert_eq!(plain("\u{1b}]0;title\u{7}hi\n"), "hi\n");
        assert_eq!(plain("[sudo] password for me: \r\nok\n"), "[sudo] password for me: \nok\n");
    }
}

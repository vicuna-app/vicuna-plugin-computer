//! vicuna-computer: named Linux computers (virtual screens) an AI agent can drive.
//! `vicuna-computer mcp` (default) speaks MCP over stdio; `vicuna-computer list`
//! prints the registry for humans.

mod display;
mod frames;
mod share;
mod state;
mod x;

use base64::Engine as _;
use serde_json::{json, Value};
use state::{lease_free_for, now, slugify, Computer, Lease, Locked};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

const INSTRUCTIONS: &str = "Computer gives you named Linux computers (virtual 1280x800 screens) to open and test GUI apps on. \
Each computer (Computer A, Computer B, ...) has its own home folder, so app settings and logins survive across sessions; \
installed apps are shared with the host. One session drives a computer at a time: call use_computer first (or pass `computer` \
to any action), and pass your Vicuna session ID as `session_id` on every call. Typical loop: launch -> screenshot -> \
click/type_text/key -> screenshot. Coordinates are screen pixels from the latest screenshot (0,0 = top left). There is no \
window manager: windows have no title bars, use windows/focus_window/close_window instead, and click a window before typing \
into it. Set screenshot_after: true on actions to see the result in the same call. Never delete a computer without asking the \
user first. Release the computer when you are done so other sessions can use it.";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        None | Some("mcp") => mcp_loop(),
        Some("list") => match list_text() {
            Ok(t) => println!("{t}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1)
            }
        },
        Some("--version") | Some("-V") => println!("vicuna-computer {}", env!("CARGO_PKG_VERSION")),
        Some(other) => {
            eprintln!("usage: vicuna-computer [mcp|list|--version]  (unknown: {other})");
            std::process::exit(2)
        }
    }
}

fn mcp_loop() {
    frames::spawn();
    share::spawn();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = msg.get("id").cloned() else { continue }; // notification
        let method = msg["method"].as_str().unwrap_or("");
        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "vicuna-computer", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS,
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => Ok(call(msg["params"]["name"].as_str().unwrap_or(""), &msg["params"]["arguments"])),
            _ => Err(json!({"code": -32601, "message": format!("method not found: {method}")})),
        };
        let reply = match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
        };
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
    }
}

fn tool(name: &str, desc: &str, props: Value, required: &[&str]) -> Value {
    json!({"name": name, "description": desc, "inputSchema": {"type": "object", "properties": props, "required": required}})
}

fn tools() -> Vec<Value> {
    let sid = json!({"type": "string", "description": "Your Vicuna session ID (the caller_session_id you pass to vicuna-mcp)."});
    let comp = json!({"type": "string", "description": "Computer name, e.g. \"Computer A\". Optional when this session already holds one; giving it takes the computer if it is free."});
    let shot = json!({"type": "boolean", "description": "Return a screenshot after the action (default false)."});
    let int = |d: &str| json!({"type": "integer", "description": d});
    vec![
        tool("computers", "List the named computers: running or stopped, who is using each, and their home folders.", json!({}), &[]),
        tool("create_computer", "Create a new named computer with its own home folder. Defaults to the next free name (Computer A, Computer B, ...).", json!({"name": {"type": "string"}}), &[]),
        tool("rename_computer", "Rename a computer. Its home folder and settings stay.", json!({"computer": {"type": "string"}, "new_name": {"type": "string"}}), &["computer", "new_name"]),
        tool("delete_computer", "Delete a computer and its home folder (all its app settings and logins). Ask the user first, then pass confirm: true.", json!({"computer": {"type": "string"}, "confirm": {"type": "boolean"}}), &["computer", "confirm"]),
        tool("use_computer", "Start driving a computer (starts its screen if needed). One session at a time; take_over only after asking the user.", json!({"session_id": sid, "computer": {"type": "string"}, "take_over": {"type": "boolean"}}), &["session_id", "computer"]),
        tool("release_computer", "Stop driving your computer so other sessions can use it. Its screen and apps keep running.", json!({"session_id": sid}), &["session_id"]),
        tool("stop_computer", "Shut down your computer's screen and every app on it (home folder kept). The next use starts it fresh.", json!({"session_id": sid, "computer": comp}), &["session_id"]),
        tool("launch", "Start a GUI app (or any shell command) on your computer, e.g. \"gnome-calculator\" or \"code .\". Runs with that computer's home folder.", json!({"session_id": sid, "computer": comp, "command": {"type": "string"}, "cwd": {"type": "string", "description": "Working directory (default: the computer's home)."}, "wait_ms": int("Wait before returning, default 3000. Apps can take several seconds to draw their first frame; take another screenshot if it looks blank."), "screenshot_after": shot}), &["session_id", "command"]),
        tool("screenshot", "Screenshot of your computer's whole 1280x800 screen.", json!({"session_id": sid, "computer": comp}), &["session_id"]),
        tool("share_computer", "Put this computer's screen in a browser: returns a loopback link, a tailnet link when this host can publish one, and the password typed there (x11vnc + noVNC, started on demand). Use when a page needs a real browser — a sign-in, a captcha — or when the user wants to click around themselves.", json!({"session_id": sid, "computer": comp}), &["session_id"]),
        tool("click", "Click at screen coordinates.", json!({"session_id": sid, "computer": comp, "x": int("x"), "y": int("y"), "button": {"type": "string", "enum": ["left", "middle", "right"]}, "double": {"type": "boolean"}, "screenshot_after": shot}), &["session_id", "x", "y"]),
        tool("move_mouse", "Move the pointer (hover).", json!({"session_id": sid, "computer": comp, "x": int("x"), "y": int("y"), "screenshot_after": shot}), &["session_id", "x", "y"]),
        tool("drag", "Drag with the left button from one point to another.", json!({"session_id": sid, "computer": comp, "from_x": int("start x"), "from_y": int("start y"), "to_x": int("end x"), "to_y": int("end y"), "screenshot_after": shot}), &["session_id", "from_x", "from_y", "to_x", "to_y"]),
        tool("scroll", "Scroll with the mouse wheel at a point.", json!({"session_id": sid, "computer": comp, "x": int("x"), "y": int("y"), "direction": {"type": "string", "enum": ["up", "down", "left", "right"]}, "amount": int("Wheel clicks, default 3."), "screenshot_after": shot}), &["session_id", "x", "y", "direction"]),
        tool("type_text", "Type text into the focused window (click it first). Newlines press Return.", json!({"session_id": sid, "computer": comp, "text": {"type": "string"}, "screenshot_after": shot}), &["session_id", "text"]),
        tool("key", "Press keys, xdotool style: \"Return\", \"ctrl+s\", \"ctrl+shift+t\", \"alt+F4\". Several combos separated by spaces run in order.", json!({"session_id": sid, "computer": comp, "keys": {"type": "string"}, "screenshot_after": shot}), &["session_id", "keys"]),
        tool("windows", "List visible windows with id, title and geometry.", json!({"session_id": sid, "computer": comp}), &["session_id"]),
        tool("focus_window", "Raise a window and give it keyboard focus.", json!({"session_id": sid, "computer": comp, "id": {"type": "string", "description": "Window id from windows, e.g. 0x400007"}, "screenshot_after": shot}), &["session_id", "id"]),
        tool("move_window", "Move and/or resize a window (there is no window manager, so this is the only way). Use it when part of a window is off screen, e.g. x: 0, y: 0, width: 1280, height: 800.", json!({"session_id": sid, "computer": comp, "id": {"type": "string"}, "x": int("left edge"), "y": int("top edge"), "width": int("width"), "height": int("height"), "screenshot_after": shot}), &["session_id", "id"]),
        tool("close_window", "Close a window (politely if it supports it, else kill its app).", json!({"session_id": sid, "computer": comp, "id": {"type": "string"}}), &["session_id", "id"]),
    ]
}

fn text(t: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": t.into()}]})
}

fn err(t: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": t.into()}], "isError": true})
}

fn call(name: &str, a: &Value) -> Value {
    match dispatch(name, a) {
        Ok(v) => v,
        Err(e) => err(e),
    }
}

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty())
}

fn i(a: &Value, k: &str) -> Result<i64, String> {
    a.get(k).and_then(Value::as_i64).ok_or_else(|| format!("`{k}` must be an integer"))
}

fn dispatch(name: &str, a: &Value) -> Result<Value, String> {
    match name {
        "computers" => Ok(text(list_text()?)),
        "create_computer" => {
            let mut l = Locked::open()?;
            let name = s(a, "name").map(str::to_string).unwrap_or_else(|| l.next_default_name());
            let slug = slugify(&name);
            if slug.is_empty() {
                return Err("name needs at least one letter or digit".into());
            }
            if l.find(&name).is_some() || l.reg.computers.contains_key(&slug) {
                return Err(format!("a computer named {name} already exists"));
            }
            let display = l.free_display();
            l.reg.computers.insert(slug.clone(), Computer { name: name.clone(), display, pid: None, lease: None, created: now() });
            l.save()?;
            let home = display::home_dir(&slug);
            std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
            Ok(text(format!("Created {name} (home folder {}). Call use_computer to start it.", home.display())))
        }
        "rename_computer" => {
            let mut l = Locked::open()?;
            let slug = l.find(s(a, "computer").unwrap_or("")).ok_or("no such computer")?;
            let new = s(a, "new_name").ok_or("new_name is required")?.to_string();
            if l.find(&new).is_some_and(|o| o != slug) {
                return Err(format!("{new} already exists"));
            }
            let c = l.reg.computers.get_mut(&slug).unwrap();
            let old = std::mem::replace(&mut c.name, new.clone());
            l.save()?;
            Ok(text(format!("Renamed {old} to {new}.")))
        }
        "delete_computer" => {
            if a.get("confirm").and_then(Value::as_bool) != Some(true) {
                return Err("Ask the user first, then call again with confirm: true.".into());
            }
            let mut l = Locked::open()?;
            let slug = l.find(s(a, "computer").unwrap_or("")).ok_or("no such computer")?;
            let c = l.reg.computers.remove(&slug).unwrap();
            if let Some(p) = c.pid {
                display::stop(p);
            }
            l.save()?;
            let dir = state::computer_dir(&slug);
            if dir.starts_with(state::root()) && dir != state::root() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            Ok(text(format!("Deleted {} and its home folder.", c.name)))
        }
        "use_computer" => {
            let session = s(a, "session_id").ok_or("session_id is required")?;
            let q = s(a, "computer").ok_or("computer is required")?;
            let (name, display) = acquire(session, Some(q), a.get("take_over").and_then(Value::as_bool).unwrap_or(false))?;
            Ok(text(format!("You are driving {name} (display :{display}, 1280x800). Launch an app, then take a screenshot.")))
        }
        "release_computer" => {
            let session = s(a, "session_id").ok_or("session_id is required")?;
            let mut l = Locked::open()?;
            let Some(slug) = l.held_by(session) else { return Ok(text("This session holds no computer.")) };
            let c = l.reg.computers.get_mut(&slug).unwrap();
            c.lease = None;
            let n = c.name.clone();
            l.save()?;
            Ok(text(format!("Released {n}. Its screen and apps keep running.")))
        }
        "share_computer" => {
            let session = s(a, "session_id").ok_or("session_id is required")?;
            let (slug, name, display, pid) = {
                let l = Locked::open()?;
                let slug = match s(a, "computer") {
                    Some(q) => l.find(q).ok_or("no such computer")?,
                    None => l.held_by(session).ok_or("This session holds no computer; pass `computer`.")?,
                };
                let c = l.reg.computers.get(&slug).ok_or("no such computer")?.clone();
                (slug, c.name, c.display, c.pid)
            };
            if !display::running(display, pid) {
                return Err(format!("{name} is not running yet. Use it once (a screenshot or launch) before sharing it."));
            }
            let share = share::ensure(&slug, display)?;
            let mut msg = format!(
                "{name} is in the browser at {}\nPassword: {}\n",
                share.local, share.password
            );
            match share.tailnet {
                Some(url) => msg.push_str(&format!("On another device: {url}\n(password-protected, tailnet only)")),
                None => msg.push_str(&format!(
                    "This host has no tailnet link ({}), so it only opens on this machine.",
                    share.tailnet_error.as_deref().unwrap_or("tailscale is not set up")
                )),
            }
            Ok(text(msg))
        }
        "stop_computer" => {
            let session = s(a, "session_id").ok_or("session_id is required")?;
            let mut l = Locked::open()?;
            let slug = match s(a, "computer") {
                Some(q) => l.find(q).ok_or("no such computer")?,
                None => l.held_by(session).ok_or("This session holds no computer; pass `computer`.")?,
            };
            let c = l.reg.computers.get_mut(&slug).unwrap();
            lease_free_for(c, session)?;
            if let Some(p) = c.pid.take() {
                display::stop(p);
            }
            c.lease = None;
            let n = c.name.clone();
            l.save()?;
            Ok(text(format!("Stopped {n}. Its home folder is kept; use_computer starts it again.")))
        }
        _ => action(name, a),
    }
}

/// Take (or refresh) the lease on a computer and make sure its screen runs.
fn acquire(session: &str, query: Option<&str>, take_over: bool) -> Result<(String, u32), String> {
    let mut l = Locked::open()?;
    let slug = match query {
        Some(q) => match l.find(q) {
            Some(s) => s,
            None => {
                let names: Vec<_> = l.reg.computers.values().map(|c| c.name.clone()).collect();
                return Err(format!("No computer named {q}. Existing: {}. Create one with create_computer.", if names.is_empty() { "none".into() } else { names.join(", ") }));
            }
        },
        None => match l.held_by(session) {
            Some(s) => s,
            None => {
                let names: Vec<_> = l.reg.computers.values().map(|c| c.name.clone()).collect();
                return Err(if names.is_empty() {
                    "No computers yet. Call create_computer, then use_computer.".into()
                } else {
                    format!("This session is not driving a computer. Call use_computer with one of: {}.", names.join(", "))
                });
            }
        },
    };
    // Drop any other computer this session held: one at a time.
    if let Some(prev) = l.held_by(session).filter(|p| *p != slug) {
        l.reg.computers.get_mut(&prev).unwrap().lease = None;
    }
    let others: Vec<u32> = l.reg.computers.iter().filter(|(k, _)| **k != slug).map(|(_, c)| c.display).collect();
    let c = l.reg.computers.get_mut(&slug).unwrap();
    if !take_over {
        lease_free_for(c, session)?;
    }
    if !display::running(c.display, c.pid) {
        c.display = display::usable_display(c.display, &others);
        c.pid = Some(display::start(&slug, c.display)?);
    }
    c.lease = Some(Lease { session: session.to_string(), at: now() });
    let out = (c.name.clone(), c.display);
    l.save()?;
    Ok(out)
}

fn current(a: &Value) -> Result<(String, String, u32), String> {
    let session = s(a, "session_id").ok_or("session_id is required (your Vicuna session ID)")?;
    let (name, display) = acquire(session, s(a, "computer"), false)?;
    let l = Locked::open()?;
    let slug = l.find(&name).unwrap();
    Ok((name, slug, display))
}

fn image(png: &[u8]) -> Value {
    json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(png), "mimeType": "image/png"})
}

fn action(name: &str, a: &Value) -> Result<Value, String> {
    let known = ["launch", "screenshot", "click", "move_mouse", "drag", "scroll", "type_text", "key", "windows", "focus_window", "move_window", "close_window"];
    if !known.contains(&name) {
        return Err(format!("unknown tool {name}"));
    }
    let (cname, slug, display) = current(a)?;
    let want_shot = a.get("screenshot_after").and_then(Value::as_bool).unwrap_or(false);
    let msg: String = match name {
        "launch" => {
            let cmd = s(a, "command").ok_or("command is required")?;
            let cwd = s(a, "cwd").map(PathBuf::from);
            let dir = state::computer_dir(&slug);
            let log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("apps.log")).map_err(|e| e.to_string())?;
            let mut c = display::app_command(&slug, display, cmd, cwd.as_deref());
            c.stdin(std::process::Stdio::null()).stdout(log.try_clone().map_err(|e| e.to_string())?).stderr(log);
            unsafe {
                std::os::unix::process::CommandExt::pre_exec(&mut c, || {
                    libc::setsid();
                    Ok(())
                });
            }
            let mut child = c.spawn().map_err(|e| format!("launch failed: {e}"))?;
            let pid = child.id();
            let wait = a.get("wait_ms").and_then(Value::as_u64).unwrap_or(3000).min(60000);
            std::thread::sleep(Duration::from_millis(wait));
            let status = child.try_wait().ok().flatten();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            match status {
                Some(st) if !st.success() => {
                    let tail = std::fs::read_to_string(dir.join("apps.log")).unwrap_or_default();
                    let tail: Vec<_> = tail.lines().rev().take(10).collect();
                    let tail: Vec<_> = tail.into_iter().rev().collect();
                    return Err(format!("`{cmd}` exited with {st} on {cname}.\n{}", tail.join("\n")));
                }
                Some(_) => format!("`{cmd}` ran and exited on {cname} (pid {pid}). If it was meant to open a window, take a screenshot."),
                None => format!("Started `{cmd}` on {cname} (pid {pid})."),
            }
        }
        "screenshot" => {
            let scr = x::Screen::connect(display)?;
            let png = scr.screenshot()?;
            return Ok(json!({"content": [{"type": "text", "text": format!("{cname}, {}x{}", scr.width, scr.height)}, image(&png)]}));
        }
        _ => {
            let scr = x::Screen::connect(display)?;
            let m = match name {
                "click" => {
                    let b = match s(a, "button").unwrap_or("left") {
                        "left" => 1,
                        "middle" => 2,
                        "right" => 3,
                        o => return Err(format!("unknown button {o}")),
                    };
                    let n = if a.get("double").and_then(Value::as_bool).unwrap_or(false) { 2 } else { 1 };
                    let (xx, yy) = (i(a, "x")?, i(a, "y")?);
                    scr.click(xx, yy, b, n)?;
                    format!("Clicked ({xx}, {yy}).")
                }
                "move_mouse" => {
                    scr.move_to(i(a, "x")?, i(a, "y")?)?;
                    "Moved the pointer.".into()
                }
                "drag" => {
                    scr.drag(i(a, "from_x")?, i(a, "from_y")?, i(a, "to_x")?, i(a, "to_y")?)?;
                    "Dragged.".into()
                }
                "scroll" => {
                    let amt = a.get("amount").and_then(Value::as_u64).unwrap_or(3) as u32;
                    scr.scroll(i(a, "x")?, i(a, "y")?, s(a, "direction").unwrap_or(""), amt)?;
                    "Scrolled.".into()
                }
                "type_text" => {
                    let t = a.get("text").and_then(Value::as_str).ok_or("text is required")?;
                    scr.type_text(t)?;
                    format!("Typed {} characters.", t.chars().count())
                }
                "key" => {
                    let k = s(a, "keys").ok_or("keys is required")?;
                    scr.key(k)?;
                    format!("Pressed {k}.")
                }
                "windows" => {
                    let ws = scr.windows()?;
                    if ws.is_empty() {
                        "No windows open.".into()
                    } else {
                        ws.iter()
                            .map(|w| {
                                let off = w.x < 0 || w.y < 0 || w.x as i32 + w.w as i32 > scr.width as i32 || w.y as i32 + w.h as i32 > scr.height as i32;
                                format!("0x{:x}  {:?}  at ({}, {}) size {}x{}{}", w.id, if w.title.is_empty() { "(untitled)" } else { &w.title }, w.x, w.y, w.w, w.h, if off { "  [partly off screen: use move_window]" } else { "" })
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                }
                "move_window" => {
                    let raw = s(a, "id").ok_or("id is required")?;
                    let id = u32::from_str_radix(raw.trim_start_matches("0x"), 16).map_err(|_| format!("bad window id {raw}"))?;
                    let g = |k: &str| a.get(k).and_then(Value::as_i64);
                    scr.place(id, g("x").map(|v| v as i32), g("y").map(|v| v as i32), g("width").map(|v| v.max(0) as u32), g("height").map(|v| v.max(0) as u32))?;
                    format!("Moved/resized {raw}.")
                }
                "focus_window" | "close_window" => {
                    let raw = s(a, "id").ok_or("id is required")?;
                    let id = u32::from_str_radix(raw.trim_start_matches("0x"), 16).map_err(|_| format!("bad window id {raw}"))?;
                    if name == "focus_window" {
                        scr.focus(id)?;
                        format!("Focused {raw}.")
                    } else {
                        format!("{raw}: {}.", scr.close(id)?)
                    }
                }
                _ => unreachable!(),
            };
            m
        }
    };
    if want_shot {
        std::thread::sleep(Duration::from_millis(250));
        let png = x::Screen::connect(display)?.screenshot()?;
        return Ok(json!({"content": [{"type": "text", "text": msg}, image(&png)]}));
    }
    Ok(text(msg))
}

fn list_text() -> Result<String, String> {
    let l = Locked::open()?;
    if l.reg.computers.is_empty() {
        return Ok("No computers yet. Create one with create_computer.".into());
    }
    let t = now();
    let mut lines = Vec::new();
    for (slug, c) in &l.reg.computers {
        let run = if display::running(c.display, c.pid) { format!("running on :{}", c.display) } else { "stopped".into() };
        let who = match &c.lease {
            Some(ls) if t.saturating_sub(ls.at) < state::LEASE_SECS => format!("in use by session {} ({}s ago)", ls.session, t.saturating_sub(ls.at)),
            _ => "free".into(),
        };
        lines.push(format!("{}  [{run}, {who}]  home {}", c.name, display::home_dir(slug).display()));
    }
    Ok(lines.join("\n"))
}

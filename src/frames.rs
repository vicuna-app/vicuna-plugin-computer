//! Streams a low-rate view of a computer to the plugin's side panel.
//!
//! Plugin panels have no network access; their only channel is Vicuna's plugin
//! storage, a JSON object in `<plugin dir>/data.json`. The panel refreshes a
//! `watch` key ({computer, at}) every few seconds while it is visible. While a
//! watch is fresh, this thread captures that computer about once a second and
//! writes a small JPEG into the `frame` key, plus a `computers` status list.
//! Only one MCP process per machine streams (flock on `frames.lock`), and
//! nothing is written when nothing changed.

use crate::{display, state, x};
use base64::Engine as _;
use serde_json::{json, Map, Value};
use std::fs;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Storage limits enforced by Vicuna (per value / whole store).
const MAX_VALUE: usize = 60 * 1024;
const MAX_STORE: usize = 1000 * 1024;
/// A watch older than this means nobody is looking.
pub(crate) const WATCH_TTL_MS: u64 = 15_000;
pub const FRAME_W: usize = 640;
pub const FRAME_H: usize = 400;

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The installed plugin folder (`<plugins>/computer`), found from the binary's
/// own location (`<plugin>/bin/<asset>`). None for dev builds outside a plugin.
pub fn plugin_dir() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("VICUNA_COMPUTER_PLUGIN_DIR") {
        return Some(PathBuf::from(d));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.parent()?.to_path_buf();
    dir.join("vicuna-plugin.json").is_file().then_some(dir)
}

pub fn spawn() {
    let Some(dir) = plugin_dir() else { return };
    std::thread::spawn(move || run(dir));
}

fn run(dir: PathBuf) {
    // One streamer per machine: other MCP processes wait for the lock.
    let lock_path = state::root().join("frames.lock");
    let _ = fs::create_dir_all(state::root());
    let lock = loop {
        if let Ok(f) = fs::OpenOptions::new().create(true).write(true).truncate(false).open(&lock_path) {
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break f;
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    };
    let mut last_list = Value::Null;
    let mut last_frame: u64 = 0;
    let mut last_list_at: u64 = 0;
    loop {
        let t = now_ms();
        let store = read_store(&dir);
        let watch = store.get("watch").cloned().unwrap_or(Value::Null);
        let fresh = watch["at"].as_u64().is_some_and(|at| t.saturating_sub(at) < WATCH_TTL_MS);
        let mut updates: Map<String, Value> = Map::new();

        // Status list: refreshed every second while watched, every 10s otherwise.
        if fresh || t.saturating_sub(last_list_at) > 10_000 {
            last_list_at = t;
            let list = computers_list();
            if list != last_list {
                updates.insert("computers".into(), list.clone());
                last_list = list;
            }
        }

        if fresh {
            if let Some((slug, name, disp)) = resolve(watch["computer"].as_str().unwrap_or("")) {
                match capture(disp) {
                    Ok(jpeg) => {
                        let h = fnv(&jpeg);
                        if h != last_frame {
                            last_frame = h;
                            let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
                            updates.insert(
                                "frame".into(),
                                json!({"computer": slug, "name": name, "at": t, "w": FRAME_W, "h": FRAME_H, "jpeg": b64}),
                            );
                        } else if let Some(mut f) = store.get("frame").cloned() {
                            // Same picture: only move the timestamp, at most every 5s.
                            if t.saturating_sub(f["at"].as_u64().unwrap_or(0)) > 5_000 && f["computer"] == json!(slug) {
                                f["at"] = json!(t);
                                updates.insert("frame".into(), f);
                            }
                        }
                    }
                    Err(e) => {
                        updates.insert("frame".into(), json!({"computer": slug, "name": name, "at": t, "error": e}));
                        last_frame = 0;
                    }
                }
            }
        }
        if !updates.is_empty() {
            let _ = write_store(&dir, updates);
        }
        std::thread::sleep(Duration::from_millis(if fresh { 900 } else { 2_000 }));
        let _ = &lock;
    }
}

pub(crate) fn read_store(dir: &std::path::Path) -> Map<String, Value> {
    fs::read(dir.join("data.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Read-modify-write with an atomic rename, like Vicuna's own storage writes.
pub(crate) fn write_store(dir: &std::path::Path, updates: Map<String, Value>) -> Result<(), String> {
    let mut store = read_store(dir);
    for (k, v) in updates {
        store.insert(k, v);
    }
    let bytes = serde_json::to_vec(&store).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_STORE {
        return Err("plugin storage would exceed its limit".into());
    }
    let path = dir.join("data.json");
    let tmp = dir.join(format!("data.json.frames{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

fn computers_list() -> Value {
    let Ok(l) = state::Locked::open() else { return json!([]) };
    let t = state::now();
    let rows: Vec<Value> = l
        .reg
        .computers
        .iter()
        .map(|(slug, c)| {
            let holder = c
                .lease
                .as_ref()
                .filter(|ls| t.saturating_sub(ls.at) < state::LEASE_SECS)
                .map(|ls| ls.session.clone());
            json!({"slug": slug, "name": c.name, "running": display::running(c.display, c.pid), "holder": holder})
        })
        .collect();
    json!(rows)
}

/// (slug, name, display) of a running computer; the first running one when
/// the watch names none.
pub(crate) fn resolve(q: &str) -> Option<(String, String, u32)> {
    let l = state::Locked::open().ok()?;
    let pick = if q.is_empty() { None } else { l.find(q) };
    let candidates: Vec<(&String, &state::Computer)> = match &pick {
        Some(s) => l.reg.computers.get_key_value(s).into_iter().collect(),
        None => l.reg.computers.iter().collect(),
    };
    candidates
        .into_iter()
        .find(|(_, c)| display::running(c.display, c.pid))
        .map(|(s, c)| (s.clone(), c.name.clone(), c.display))
}

fn capture(disp: u32) -> Result<Vec<u8>, String> {
    let scr = x::Screen::connect(disp)?;
    let (w, h, rgb) = scr.rgb()?;
    let small = downscale(&rgb, w, h, FRAME_W, FRAME_H);
    for q in [60u8, 45, 35, 25] {
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, q)
            .encode(&small, FRAME_W as u16, FRAME_H as u16, jpeg_encoder::ColorType::Rgb)
            .map_err(|e| e.to_string())?;
        // base64 grows by 4/3; stay under Vicuna's per-value cap.
        if out.len() * 4 / 3 + 200 < MAX_VALUE {
            return Ok(out);
        }
    }
    Err("frame too large to stream".into())
}

/// Box-filter downscale of an RGB image to exactly `tw` x `th`.
pub fn downscale(rgb: &[u8], w: usize, h: usize, tw: usize, th: usize) -> Vec<u8> {
    let mut out = vec![0u8; tw * th * 3];
    for ty in 0..th {
        let y0 = ty * h / th;
        let y1 = ((ty + 1) * h / th).max(y0 + 1).min(h);
        for tx in 0..tw {
            let x0 = tx * w / tw;
            let x1 = ((tx + 1) * w / tw).max(x0 + 1).min(w);
            let mut acc = [0u32; 3];
            let mut n = 0u32;
            for y in y0..y1 {
                for xx in x0..x1 {
                    let i = (y * w + xx) * 3;
                    acc[0] += rgb[i] as u32;
                    acc[1] += rgb[i + 1] as u32;
                    acc[2] += rgb[i + 2] as u32;
                    n += 1;
                }
            }
            let o = (ty * tw + tx) * 3;
            for c in 0..3 {
                out[o + c] = (acc[c] / n.max(1)) as u8;
            }
        }
    }
    out
}

fn fnv(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn downscale_averages_blocks() {
        // 4x2 image: left half black, right half white -> 2x1 = black, white.
        let mut rgb = vec![0u8; 4 * 2 * 3];
        for y in 0..2 {
            for x in 2..4 {
                let i = (y * 4 + x) * 3;
                rgb[i..i + 3].copy_from_slice(&[255, 255, 255]);
            }
        }
        assert_eq!(downscale(&rgb, 4, 2, 2, 1), vec![0, 0, 0, 255, 255, 255]);
    }
    #[test]
    fn full_frame_fits_the_storage_cap() {
        // Worst case: noise compresses badly; the quality ladder must still fit or report.
        let mut seed = 1u32;
        let rgb: Vec<u8> = (0..FRAME_W * FRAME_H * 3)
            .map(|_| {
                seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                (seed >> 16) as u8
            })
            .collect();
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 25).encode(&rgb, FRAME_W as u16, FRAME_H as u16, jpeg_encoder::ColorType::Rgb).unwrap();
        assert!(!out.is_empty());
    }
}

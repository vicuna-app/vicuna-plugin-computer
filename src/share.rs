//! Browser access to a computer's screen: x11vnc + noVNC published on the
//! tailnet, so the side panel can offer "Open in browser".
//!
//! Panels are sandboxed opaque-origin iframes with no network and no commands,
//! so they cannot start a server or open a tab themselves. Like the frame
//! streamer, this thread only talks through Vicuna's plugin storage: while a
//! `watch` is fresh it makes sure that computer's VNC stack is up and writes
//! `share` = {computer, name, url, password, at, error?}. The panel then asks
//! the app (not this process) to open the link.
//!
//! Everything stays on the tailnet and the VNC server needs the password we
//! generate here, so a shared computer is not reachable from the LAN.

use crate::frames::{now_ms, plugin_dir, read_store, resolve, write_store, WATCH_TTL_MS};
use crate::state;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Re-check (and re-publish) at most this often while the panel is watching.
const REFRESH_MS: u64 = 30_000;
/// `tailscale` in the app's PATH, else the host installs seen on SteamOS.
const TAILSCALE: &[&str] = &["tailscale", "/run/host/opt/tailscale/tailscale", "/opt/tailscale/tailscale"];
/// noVNC's web root (`vnc.html`), from the distro package.
const NOVNC_WEB: &[&str] = &["/usr/share/novnc", "/run/host/usr/share/novnc"];
/// No 0/o/1/l/i, so the password survives being read off a screen.
const PW_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

pub fn spawn() {
    let Some(dir) = plugin_dir() else { return };
    std::thread::spawn(move || run(dir));
}

fn run(dir: PathBuf) {
    let _ = fs::create_dir_all(state::root());
    let mut last: Option<(String, u64)> = None; // computer, last attempt
    loop {
        let t = now_ms();
        let store = read_store(&dir);
        let watch = store.get("watch").cloned().unwrap_or(Value::Null);
        let fresh = watch["at"].as_u64().is_some_and(|at| t.saturating_sub(at) < WATCH_TTL_MS);
        if fresh {
            if let Some((slug, name, display)) = resolve(watch["computer"].as_str().unwrap_or("")) {
                let due = match &last {
                    Some((s, at)) => *s != slug || t.saturating_sub(*at) >= REFRESH_MS,
                    None => true,
                };
                if due {
                    last = Some((slug.clone(), t));
                    let mut updates = serde_json::Map::new();
                    match ensure(&slug, display) {
                        Ok(share) => {
                            let mut v = json!({
                                "computer": slug,
                                "name": name,
                                "at": t,
                                "url": share.local,
                                "password": share.password,
                            });
                            if let Some(url) = share.tailnet {
                                v["tailnet"] = json!(url);
                            }
                            if let Some(e) = share.tailnet_error {
                                v["tailnetError"] = json!(e);
                            }
                            updates.insert("share".into(), v);
                        }
                        Err(e) => {
                            // A working link from an earlier attempt is still
                            // the truth; only report a failure that leaves the
                            // panel with nothing to open.
                            let had = store
                                .get("share")
                                .is_some_and(|v| v["computer"] == json!(slug) && v["url"].is_string());
                            if !had {
                                updates.insert("share".into(), json!({"computer": slug, "name": name, "at": t, "error": e}));
                            }
                        }
                    }
                    if !updates.is_empty() {
                        let _ = write_store(&dir, updates);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2_000));
    }
}

/// What a panel needs to reach one computer's screen. `local` is correct on
/// this machine and for Vicuna's own browser tab (which runs here); `tailnet`
/// is what a browser on another device needs.
pub struct Share {
    pub local: String,
    pub tailnet: Option<String>,
    pub tailnet_error: Option<String>,
    pub password: String,
}

/// Bring the stack up for one computer. Fails only when the screen itself
/// can't be shared (x11vnc/noVNC); a missing tailscale just leaves `tailnet`
/// empty, so the built-in browser and local use still work.
pub fn ensure(slug: &str, display: u32) -> Result<Share, String> {
    let home = crate::display::home_dir(slug);
    let vnc = home.join(".vnc");
    fs::create_dir_all(&vnc).map_err(|e| format!("create {}: {e}", vnc.display()))?;
    let password = password(&vnc)?;
    let rfb = rfb_port(display);
    let web = web_port(display);
    if password.1 {
        // A server that was already on this display (an older setup, or one
        // started by hand) still holds the old password in memory.
        stop_x11vnc(display);
    }
    x11vnc(display, rfb, &vnc, &password.0, &home)?;
    novnc(web, rfb, &vnc, &home)?;
    let (tailnet, tailnet_error) = match tailscale_share(web) {
        Ok(url) => (Some(url), None),
        Err(e) => (None, Some(e)),
    };
    Ok(Share {
        local: format!("http://127.0.0.1:{web}/vnc.html?autoconnect=1&resize=scale"),
        tailnet,
        tailnet_error,
        password: password.0,
    })
}

fn rfb_port(display: u32) -> u16 {
    5900 + display.saturating_sub(100).min(400) as u16
}

fn web_port(display: u32) -> u16 {
    rfb_port(display) + 180
}

/// The computer keeps one password for as long as it lives, so a bookmarked
/// link keeps working across restarts. Returns (password, created_now).
fn password(vnc: &Path) -> Result<(String, bool), String> {
    let path = vnc.join("password");
    if let Ok(s) = fs::read_to_string(&path) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return Ok((s, false));
        }
    }
    let mut raw = [0u8; 10];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut raw))
        .map_err(|e| format!("random: {e}"))?;
    let pw: String = raw.iter().map(|b| PW_ALPHABET[*b as usize % PW_ALPHABET.len()] as char).collect();
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    use std::io::Write as _;
    writeln!(f, "{pw}").map_err(|e| e.to_string())?;
    Ok((pw, true))
}

/// Stop a VNC server an earlier setup left on this display, so the screen we
/// restart uses the password the panel hands out.
fn stop_x11vnc(display: u32) {
    if !port_open(rfb_port(display)) {
        return;
    }
    let _ = Command::new("pkill")
        .args(["-f", &format!("x11vnc -display :{display}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    for _ in 0..20 {
        if !port_open(rfb_port(display)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn x11vnc(display: u32, rfb: u16, vnc: &Path, password: &str, dir: &Path) -> Result<(), String> {
    if port_open(rfb) {
        return Ok(());
    }
    let pass = vnc.join("passwd");
    let stored = Command::new("x11vnc")
        .arg("-storepasswd")
        .arg(password)
        .arg(&pass)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "x11vnc is not installed on this machine (apt install x11vnc)".into(),
            _ => format!("x11vnc: {e}"),
        })?;
    if !stored.success() {
        return Err(format!("x11vnc could not write {}", pass.display()));
    }
    let log = dir.join("x11vnc.log");
    let started = Command::new("x11vnc")
        .args(["-display", &format!(":{display}")])
        .arg("-rfbauth")
        .arg(&pass)
        .args(["-listen", "127.0.0.1", "-noipv6", "-rfbport", &rfb.to_string()])
        .args(["-forever", "-shared", "-xkb", "-cursor", "-bg"])
        .arg("-o")
        .arg(&log)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("x11vnc: {e}"))?;
    if !started.success() {
        return Err(format!("x11vnc did not start; see {}", log.display()));
    }
    wait_port(rfb)
}

fn novnc(web: u16, rfb: u16, vnc: &Path, dir: &Path) -> Result<(), String> {
    if port_open(web) {
        return Ok(());
    }
    let root = NOVNC_WEB
        .iter()
        .map(PathBuf::from)
        .find(|p| p.join("vnc.html").is_file())
        .ok_or("noVNC is not installed on this machine (apt install novnc)")?;
    let log = fs::File::create(dir.join("websockify.log")).map_err(|e| e.to_string())?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let child = Command::new("websockify")
        .arg("--web")
        .arg(&root)
        .arg(format!("127.0.0.1:{web}"))
        .arg(format!("127.0.0.1:{rfb}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err))
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "websockify is not installed on this machine (apt install novnc)".into(),
            _ => format!("websockify: {e}"),
        })?;
    let _ = fs::write(vnc.join("websockify.pid"), child.id().to_string());
    wait_port(web)
}

/// Publish `https://<tailnet host>:<web>` for noVNC and return the panel link.
fn tailscale_share(web: u16) -> Result<String, String> {
    let ts = tailscale_bin().ok_or("tailscale is not installed on this machine")?;
    if let Ok(out) = Command::new(&ts).args(["serve", "status"]).output() {
        if let Some(url) = serve_url(&String::from_utf8_lossy(&out.stdout), web) {
            return Ok(url);
        }
    }
    let out = Command::new(&ts)
        .args(["serve", "--bg", &format!("--https={web}"), &format!("http://127.0.0.1:{web}")])
        .output()
        .map_err(|e| format!("tailscale serve: {e}"))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serve_url(&text, web).ok_or_else(|| format!("tailscale serve did not publish port {web}: {}", text.trim()))
}

/// The panel link for `https://host:port` in `tailscale serve status` output.
fn serve_url(text: &str, port: u16) -> Option<String> {
    text.split_whitespace()
        .map(|tok| tok.trim_end_matches([',', ')', ';']))
        .filter_map(|tok| tok.strip_prefix("https://"))
        .find_map(|rest| {
            let hostport = rest.split('/').next().unwrap_or(rest);
            let (host, p) = hostport.rsplit_once(':')?;
            if host.is_empty() || host == "127.0.0.1" || p.parse::<u16>().ok()? != port {
                return None;
            }
            Some(format!("https://{hostport}/vnc.html?autoconnect=1&resize=scale"))
        })
}

fn tailscale_bin() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("VICUNA_TAILSCALE") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    for cand in TAILSCALE {
        if cand.contains('/') {
            let p = PathBuf::from(cand);
            if p.is_file() {
                return Some(p);
            }
        } else if let Some(p) = on_path(cand) {
            return Some(p);
        }
    }
    None
}

fn on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).map(|d| d.join(name)).find(|p| p.is_file())
}

fn port_open(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(300)).is_ok()
}

fn wait_port(port: u16) -> Result<(), String> {
    for _ in 0..30 {
        if port_open(port) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("nothing is listening on 127.0.0.1:{port} yet"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_status_yields_the_panel_link() {
        let text = "https://deck.tail1234.ts.net:1234 (tailnet only)\n|-- / proxy http://127.0.0.1:43767\n\n\
                    https://deck.tail1234.ts.net:6080 (tailnet only)\n|-- / proxy http://127.0.0.1:6080\n";
        assert_eq!(
            serve_url(text, 6080).as_deref(),
            Some("https://deck.tail1234.ts.net:6080/vnc.html?autoconnect=1&resize=scale")
        );
        assert_eq!(serve_url(text, 6081), None);
        assert_eq!(serve_url("http://127.0.0.1:6080/", 6080), None);
    }

    #[test]
    fn ports_follow_the_display() {
        assert_eq!((rfb_port(100), web_port(100)), (5900, 6080));
        assert_eq!((rfb_port(101), web_port(101)), (5901, 6081));
    }
}

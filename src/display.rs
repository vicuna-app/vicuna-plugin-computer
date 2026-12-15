//! Starting a computer's screen: the bundled Xvfb (embedded tarball, unpacked once
//! into a cache folder) or, as a fallback, an `Xvfb` on PATH. Also the per-computer
//! home folder and the environment apps are launched with.

use crate::state::{self, computer_dir, display_taken};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;

#[cfg(target_arch = "x86_64")]
const XVFB_TGZ: &[u8] = include_bytes!("../xvfb/vx-x86_64.tgz");
#[cfg(target_arch = "aarch64")]
const XVFB_TGZ: &[u8] = include_bytes!("../xvfb/vx-aarch64.tgz");
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const XVFB_TGZ: &[u8] = &[];

pub fn alive(pid: i32) -> bool {
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

pub fn running(display: u32, pid: Option<i32>) -> bool {
    pid.is_some_and(alive) && Path::new(&format!("/tmp/.X11-unix/X{display}")).exists()
}

/// Unpack the embedded Xvfb into ~/vicuna/cache/computer/xvfb-<hash>/vx.
fn bundled_xvfb() -> Result<PathBuf, String> {
    if XVFB_TGZ.is_empty() {
        return Err("no bundled Xvfb for this CPU".into());
    }
    let tag = format!("{:x}", fnv(XVFB_TGZ));
    let base = state::home().join("vicuna").join("cache").join("computer").join(format!("xvfb-{tag}"));
    let dir = base.join("vx");
    if dir.join("bin").join("Xvfb").exists() {
        return Ok(dir);
    }
    let tmp = base.with_extension(format!("tmp{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    tar::Archive::new(flate2::read::GzDecoder::new(XVFB_TGZ))
        .unpack(&tmp)
        .map_err(|e| format!("unpack Xvfb: {e}"))?;
    let _ = fs::remove_dir_all(&base);
    fs::rename(&tmp, &base).map_err(|e| e.to_string())?;
    // Drop Xvfb copies unpacked by older plugin versions.
    if let Some(parent) = base.parent() {
        for old in fs::read_dir(parent).into_iter().flatten().flatten() {
            let n = old.file_name().to_string_lossy().to_string();
            if n.starts_with("xvfb-") && !n.contains('.') && old.path() != base {
                let _ = fs::remove_dir_all(old.path());
            }
        }
    }
    Ok(dir)
}

fn fnv(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn loader(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir.join("lib")).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("ld-musl-"))
    })
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// Build the Xvfb command for display `n`.
fn xvfb_command(n: u32) -> Result<Command, String> {
    let host = std::env::var("VICUNA_COMPUTER_XVFB").ok();
    let screen = format!("{WIDTH}x{HEIGHT}x24");
    let common = [format!(":{n}"), "-screen".into(), "0".into(), screen, "-nolisten".into(), "tcp".into(), "-dpi".into(), "96".into()];
    if host.as_deref() != Some("host") {
        match bundled_xvfb() {
            Ok(dir) => {
                let ld = loader(&dir).ok_or("bundled Xvfb has no loader")?;
                let mut c = Command::new(ld);
                c.arg("--library-path").arg(dir.join("lib")).arg(dir.join("bin").join("Xvfb"));
                c.args(common).arg("-xkbdir").arg(dir.join("xkb"));
                c.env("VICUNA_XKB_BIN", dir.join("bin"));
                return Ok(c);
            }
            Err(e) if host.is_none() && on_path("Xvfb").is_none() => return Err(e),
            Err(_) => {}
        }
    }
    let x = on_path("Xvfb").ok_or("Xvfb not found (bundled copy unavailable and none on PATH)")?;
    let mut c = Command::new(x);
    c.args(common);
    Ok(c)
}

/// Start Xvfb for a computer and wait for its socket. Returns the pid.
pub fn start(slug: &str, display: u32) -> Result<i32, String> {
    let dir = computer_dir(slug);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    ensure_home(slug)?;
    let log = fs::File::create(dir.join("xvfb.log")).map_err(|e| e.to_string())?;
    let mut cmd = xvfb_command(display)?;
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .current_dir(&dir);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("start Xvfb: {e}"))?;
    let pid = child.id() as i32;
    // Reap it from a thread so it never lingers as a zombie of this process.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    let sock = format!("/tmp/.X11-unix/X{display}");
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(8) {
        if Path::new(&sock).exists() && crate::x::Screen::connect(display).is_ok() {
            return Ok(pid);
        }
        if !alive(pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let tail = fs::read_to_string(dir.join("xvfb.log")).unwrap_or_default();
    let tail: String = tail.lines().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    unsafe { libc::kill(pid, libc::SIGTERM) };
    Err(format!("Xvfb did not come up on :{display}.\n{tail}"))
}

pub fn stop(pid: i32) {
    if alive(pid) {
        unsafe { libc::kill(pid, libc::SIGTERM) };
        for _ in 0..30 {
            if !alive(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// Pick a display for a computer that is free right now (keeps the old one if possible).
pub fn usable_display(current: u32, others: &[u32]) -> u32 {
    if !display_taken(current) {
        return current;
    }
    (100..1000).find(|n| !others.contains(n) && !display_taken(*n)).unwrap_or(current)
}

pub fn home_dir(slug: &str) -> PathBuf {
    computer_dir(slug).join("home")
}

/// The computer's own home, with links to a few things from the real home that
/// apps and tools expect (git identity, ssh keys).
fn ensure_home(slug: &str) -> Result<(), String> {
    let h = home_dir(slug);
    fs::create_dir_all(&h).map_err(|e| e.to_string())?;
    let run = computer_dir(slug).join("run");
    fs::create_dir_all(&run).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&run, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let real = state::home();
    for name in [".gitconfig", ".ssh"] {
        let src = real.join(name);
        let dst = h.join(name);
        if src.exists() && fs::symlink_metadata(&dst).is_err() {
            let _ = std::os::unix::fs::symlink(&src, &dst);
        }
    }
    Ok(())
}

/// Environment for apps on a computer: its display, its own home and runtime dir,
/// and nothing that points at the user's real desktop session.
pub fn app_command(slug: &str, display: u32, command: &str, cwd: Option<&Path>) -> Command {
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(command);
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy().to_string();
        if k.starts_with("XDG_") || k.starts_with("WAYLAND") || k.starts_with("DBUS_") || k == "DISPLAY" || k == "XAUTHORITY" || k.starts_with("VICUNA_") {
            c.env_remove(&k);
        }
    }
    let home = home_dir(slug);
    c.env("HOME", &home)
        .env("DISPLAY", format!(":{display}"))
        .env("XDG_RUNTIME_DIR", computer_dir(slug).join("run"))
        .env("XDG_SESSION_TYPE", "x11")
        .env("GDK_BACKEND", "x11")
        .env("QT_QPA_PLATFORM", "xcb")
        .env("NO_AT_BRIDGE", "0")
        .current_dir(cwd.filter(|p| p.is_dir()).unwrap_or(&home));
    c
}

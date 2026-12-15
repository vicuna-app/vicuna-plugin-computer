//! Named computers: a JSON registry under ~/vicuna/computers, guarded by flock so
//! several MCP processes (one per engine/session) can share it safely.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A lease expires after this many seconds without a tool call.
pub const LEASE_SECS: u64 = 600;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Lease {
    pub session: String,
    pub at: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Computer {
    pub name: String,
    pub display: u32,
    #[serde(default)]
    pub pid: Option<i32>,
    #[serde(default)]
    pub lease: Option<Lease>,
    pub created: u64,
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Registry {
    #[serde(default)]
    pub computers: BTreeMap<String, Computer>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn root() -> PathBuf {
    if let Ok(d) = std::env::var("VICUNA_COMPUTERS_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    home().join("vicuna").join("computers")
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn computer_dir(slug: &str) -> PathBuf {
    root().join(slug)
}

/// Exclusive lock on the registry for the lifetime of the guard.
pub struct Locked {
    _file: File,
    pub reg: Registry,
    path: PathBuf,
}

impl Locked {
    pub fn open() -> Result<Self, String> {
        let r = root();
        fs::create_dir_all(&r).map_err(|e| format!("create {}: {e}", r.display()))?;
        let lock = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(r.join(".lock"))
            .map_err(|e| format!("lock: {e}"))?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err("could not lock the computer registry".into());
        }
        let path = r.join("computers.json");
        let reg = match fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("computers.json is corrupt: {e}"))?,
            Err(_) => Registry::default(),
        };
        Ok(Locked { _file: lock, reg, path })
    }

    pub fn save(&self) -> Result<(), String> {
        let tmp = self.path.with_extension("json.tmp");
        let body = serde_json::to_string_pretty(&self.reg).map_err(|e| e.to_string())?;
        fs::write(&tmp, body).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }

    /// Find a computer by name or slug (case-insensitive).
    pub fn find(&self, query: &str) -> Option<String> {
        let q = query.trim().to_lowercase();
        let qs = slugify(&q);
        self.reg
            .computers
            .iter()
            .find(|(slug, c)| **slug == qs || c.name.to_lowercase() == q)
            .map(|(s, _)| s.clone())
    }

    /// The computer `session` currently holds (lease not expired).
    pub fn held_by(&self, session: &str) -> Option<String> {
        let t = now();
        self.reg
            .computers
            .iter()
            .find(|(_, c)| c.lease.as_ref().is_some_and(|l| l.session == session && t.saturating_sub(l.at) < LEASE_SECS))
            .map(|(s, _)| s.clone())
    }

    pub fn next_default_name(&self) -> String {
        for c in b'A'..=b'Z' {
            let n = format!("Computer {}", c as char);
            if self.find(&n).is_none() {
                return n;
            }
        }
        format!("Computer {}", self.reg.computers.len() + 1)
    }

    pub fn free_display(&self) -> u32 {
        let used: Vec<u32> = self.reg.computers.values().map(|c| c.display).collect();
        (100..1000)
            .find(|n| !used.contains(n) && !display_taken(*n))
            .unwrap_or(999)
    }
}

pub fn display_taken(n: u32) -> bool {
    Path::new(&format!("/tmp/.X11-unix/X{n}")).exists() || Path::new(&format!("/tmp/.X{n}-lock")).exists()
}

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    for ch in s.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(40).collect()
}

/// Lease check: may `session` take `c`?
pub fn lease_free_for(c: &Computer, session: &str) -> Result<(), String> {
    match &c.lease {
        Some(l) if l.session != session && now().saturating_sub(l.at) < LEASE_SECS => Err(format!(
            "{} is in use by session {} (last used {}s ago). Use another computer, wait, or pass take_over: true after asking the user.",
            c.name,
            l.session,
            now().saturating_sub(l.at)
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slugs() {
        assert_eq!(slugify("Computer A"), "computer-a");
        assert_eq!(slugify("  My  Dev Box!! "), "my-dev-box");
    }
    #[test]
    fn leases() {
        let mut c = Computer { name: "A".into(), display: 100, pid: None, lease: None, created: 0 };
        assert!(lease_free_for(&c, "s1").is_ok());
        c.lease = Some(Lease { session: "s1".into(), at: now() });
        assert!(lease_free_for(&c, "s1").is_ok());
        assert!(lease_free_for(&c, "s2").is_err());
        c.lease = Some(Lease { session: "s1".into(), at: now() - LEASE_SECS - 1 });
        assert!(lease_free_for(&c, "s2").is_ok());
    }
}

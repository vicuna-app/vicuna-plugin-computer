//! X11 control in pure Rust (x11rb): screenshots, XTest mouse/keyboard, windows.
//! No xdotool/scrot needed on the host.

use std::thread::sleep;
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub struct Screen {
    pub conn: RustConnection,
    pub root: Window,
    pub width: u16,
    pub height: u16,
}

fn e<T: std::fmt::Display>(x: T) -> String {
    x.to_string()
}

pub struct WinInfo {
    pub id: Window,
    pub title: String,
    pub x: i16,
    pub y: i16,
    pub w: u16,
    pub h: u16,
}

impl Screen {
    pub fn connect(display: u32) -> Result<Self, String> {
        let (conn, n) = RustConnection::connect(Some(&format!(":{display}"))).map_err(e)?;
        let s = &conn.setup().roots[n];
        let (root, width, height) = (s.root, s.width_in_pixels, s.height_in_pixels);
        Ok(Screen { conn, root, width, height })
    }

    fn flush(&self) -> Result<(), String> {
        self.conn.sync().map_err(e)
    }

    /// Raw RGB of the whole screen: (width, height, bytes).
    pub fn rgb(&self) -> Result<(usize, usize, Vec<u8>), String> {
        let img = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, self.width, self.height, !0)
            .map_err(e)?
            .reply()
            .map_err(e)?;
        let (w, h) = (self.width as usize, self.height as usize);
        if img.data.len() / (w * h).max(1) != 4 {
            return Err("unsupported pixel format".into());
        }
        let mut rgb = Vec::with_capacity(w * h * 3);
        for px in img.data.chunks_exact(4) {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        Ok((w, h, rgb))
    }

    /// PNG of the whole screen.
    pub fn screenshot(&self) -> Result<Vec<u8>, String> {
        let img = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, self.width, self.height, !0)
            .map_err(e)?
            .reply()
            .map_err(e)?;
        let (w, h) = (self.width as usize, self.height as usize);
        let bpp = img.data.len() / (w * h).max(1);
        if bpp != 4 {
            return Err(format!("unsupported pixel format ({bpp} bytes per pixel)"));
        }
        let mut rgb = Vec::with_capacity(w * h * 3);
        for px in img.data.chunks_exact(4) {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            let mut wr = enc.write_header().map_err(e)?;
            wr.write_image_data(&rgb).map_err(e)?;
        }
        Ok(out)
    }

    fn check_xy(&self, x: i64, y: i64) -> Result<(i16, i16), String> {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return Err(format!("({x}, {y}) is off screen; the screen is {}x{}", self.width, self.height));
        }
        Ok((x as i16, y as i16))
    }

    pub fn move_to(&self, x: i64, y: i64) -> Result<(), String> {
        let (x, y) = self.check_xy(x, y)?;
        self.conn.xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, self.root, x, y, 0).map_err(e)?;
        self.flush()
    }

    fn button(&self, b: u8, down: bool) -> Result<(), String> {
        let t = if down { BUTTON_PRESS_EVENT } else { BUTTON_RELEASE_EVENT };
        self.conn.xtest_fake_input(t, b, 0, self.root, 0, 0, 0).map_err(e)?;
        self.flush()
    }

    pub fn click(&self, x: i64, y: i64, b: u8, count: u32) -> Result<(), String> {
        self.move_to(x, y)?;
        sleep(Duration::from_millis(30));
        for i in 0..count {
            if i > 0 {
                sleep(Duration::from_millis(60));
            }
            self.button(b, true)?;
            sleep(Duration::from_millis(20));
            self.button(b, false)?;
        }
        Ok(())
    }

    pub fn drag(&self, fx: i64, fy: i64, tx: i64, ty: i64) -> Result<(), String> {
        self.check_xy(tx, ty)?;
        self.move_to(fx, fy)?;
        self.button(1, true)?;
        let steps = 12;
        for i in 1..=steps {
            sleep(Duration::from_millis(15));
            self.move_to(fx + (tx - fx) * i / steps, fy + (ty - fy) * i / steps)?;
        }
        sleep(Duration::from_millis(30));
        self.button(1, false)
    }

    pub fn scroll(&self, x: i64, y: i64, dir: &str, amount: u32) -> Result<(), String> {
        let b = match dir {
            "up" => 4,
            "down" => 5,
            "left" => 6,
            "right" => 7,
            _ => return Err("direction must be up, down, left or right".into()),
        };
        self.move_to(x, y)?;
        for _ in 0..amount.clamp(1, 50) {
            self.button(b, true)?;
            self.button(b, false)?;
            sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    fn keymap(&self) -> Result<(u8, u8, Vec<Keysym>), String> {
        let s = self.conn.setup();
        let (min, max) = (s.min_keycode, s.max_keycode);
        let r = self.conn.get_keyboard_mapping(min, max - min + 1).map_err(e)?.reply().map_err(e)?;
        Ok((min, r.keysyms_per_keycode, r.keysyms))
    }

    /// Keycode + whether Shift is needed. Unmapped keysyms get bound to a spare keycode.
    fn keycode_for(&self, sym: Keysym) -> Result<(u8, bool), String> {
        let (min, per, syms) = self.keymap()?;
        let per = per as usize;
        for (i, row) in syms.chunks(per).enumerate() {
            if row.first() == Some(&sym) {
                return Ok((min + i as u8, false));
            }
        }
        for (i, row) in syms.chunks(per).enumerate() {
            if row.get(1) == Some(&sym) {
                return Ok((min + i as u8, true));
            }
        }
        // Bind to the last keycode that has no symbols at all (xdotool's trick).
        let spare = syms
            .chunks(per)
            .enumerate()
            .rev()
            .find(|(_, row)| row.iter().all(|s| *s == 0))
            .map(|(i, _)| min + i as u8)
            .ok_or("no spare keycode to type this character")?;
        let row = vec![sym; per];
        self.conn.change_keyboard_mapping(1, spare, per as u8, &row).map_err(e)?;
        self.flush()?;
        sleep(Duration::from_millis(40));
        Ok((spare, false))
    }

    fn key_event(&self, kc: u8, down: bool) -> Result<(), String> {
        let t = if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT };
        self.conn.xtest_fake_input(t, kc, 0, self.root, 0, 0, 0).map_err(e)?;
        self.flush()
    }

    fn tap(&self, sym: Keysym, extra_mods: &[u8]) -> Result<(), String> {
        let (kc, shift) = self.keycode_for(sym)?;
        let shift_kc = if shift { Some(self.keycode_for(0xffe1)?.0) } else { None };
        for m in extra_mods.iter().chain(shift_kc.iter()) {
            self.key_event(*m, true)?;
        }
        self.key_event(kc, true)?;
        sleep(Duration::from_millis(8));
        self.key_event(kc, false)?;
        for m in extra_mods.iter().chain(shift_kc.iter()).rev() {
            self.key_event(*m, false)?;
        }
        Ok(())
    }

    pub fn type_text(&self, text: &str) -> Result<(), String> {
        for ch in text.chars() {
            self.tap(char_keysym(ch), &[])?;
            sleep(Duration::from_millis(6));
        }
        Ok(())
    }

    /// Press a combo like "ctrl+shift+t", "Return", "alt+F4". Space-separated combos run in order.
    pub fn key(&self, keys: &str) -> Result<(), String> {
        for combo in keys.split_whitespace() {
            let parts: Vec<&str> = combo.split('+').filter(|p| !p.is_empty()).collect();
            let (last, mods) = parts.split_last().ok_or("empty key")?;
            let mut mod_kcs = Vec::new();
            for m in mods {
                let sym = named_keysym(m).ok_or_else(|| format!("unknown modifier '{m}'"))?;
                mod_kcs.push(self.keycode_for(sym)?.0);
            }
            let sym = named_keysym(last).ok_or_else(|| format!("unknown key '{last}'"))?;
            self.tap(sym, &mod_kcs)?;
            sleep(Duration::from_millis(30));
        }
        Ok(())
    }

    fn atom(&self, name: &str) -> Result<Atom, String> {
        Ok(self.conn.intern_atom(false, name.as_bytes()).map_err(e)?.reply().map_err(e)?.atom)
    }

    fn title(&self, w: Window) -> String {
        let utf8 = self.atom("UTF8_STRING").unwrap_or(0);
        let net = self.atom("_NET_WM_NAME").unwrap_or(0);
        for (prop, ty) in [(net, utf8), (AtomEnum::WM_NAME.into(), AtomEnum::ANY.into())] {
            if let Ok(Ok(r)) = self.conn.get_property(false, w, prop, ty, 0, 1024).map(|c| c.reply()) {
                if !r.value.is_empty() {
                    return String::from_utf8_lossy(&r.value).to_string();
                }
            }
        }
        String::new()
    }

    /// Visible top-level windows (no window manager, so they are root's children).
    pub fn windows(&self) -> Result<Vec<WinInfo>, String> {
        let tree = self.conn.query_tree(self.root).map_err(e)?.reply().map_err(e)?;
        let mut out = Vec::new();
        for w in tree.children {
            let Ok(attr) = self.conn.get_window_attributes(w).map_err(e)?.reply() else { continue };
            if attr.map_state != MapState::VIEWABLE || attr.override_redirect {
                continue;
            }
            let Ok(g) = self.conn.get_geometry(w).map_err(e)?.reply() else { continue };
            if g.width <= 1 || g.height <= 1 {
                continue;
            }
            out.push(WinInfo { id: w, title: self.title(w), x: g.x, y: g.y, w: g.width, h: g.height });
        }
        Ok(out)
    }

    pub fn focus(&self, w: Window) -> Result<(), String> {
        self.conn
            .configure_window(w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
            .map_err(e)?;
        self.conn.set_input_focus(InputFocus::POINTER_ROOT, w, x11rb::CURRENT_TIME).map_err(e)?;
        self.flush()
    }

    /// Move and/or resize a top-level window (works without a window manager).
    pub fn place(&self, w: Window, x: Option<i32>, y: Option<i32>, width: Option<u32>, height: Option<u32>) -> Result<(), String> {
        let mut aux = ConfigureWindowAux::new();
        if let Some(v) = x {
            aux = aux.x(v);
        }
        if let Some(v) = y {
            aux = aux.y(v);
        }
        if let Some(v) = width {
            aux = aux.width(v.max(50));
        }
        if let Some(v) = height {
            aux = aux.height(v.max(50));
        }
        self.conn.configure_window(w, &aux).map_err(e)?;
        self.flush()
    }

    fn is_mapped(&self, w: Window) -> bool {
        self.conn
            .get_window_attributes(w)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|a| a.map_state == MapState::VIEWABLE)
    }

    pub fn close(&self, w: Window) -> Result<&'static str, String> {
        let protocols = self.atom("WM_PROTOCOLS")?;
        let delete = self.atom("WM_DELETE_WINDOW")?;
        let supports = self
            .conn
            .get_property(false, w, protocols, AtomEnum::ATOM, 0, 64)
            .map_err(e)?
            .reply()
            .ok()
            .and_then(|r| r.value32().map(|v| v.collect::<Vec<_>>()))
            .is_some_and(|v| v.contains(&delete));
        if supports {
            let ev = ClientMessageEvent::new(32, w, protocols, [delete, x11rb::CURRENT_TIME, 0, 0, 0]);
            self.conn.send_event(false, w, EventMask::NO_EVENT, ev).map_err(e)?;
            self.flush()?;
            // Apps may ignore the request (or keep running in the background); give them a moment.
            for _ in 0..15 {
                sleep(Duration::from_millis(100));
                if !self.is_mapped(w) {
                    return Ok("closed");
                }
            }
            self.conn.kill_client(w).map_err(e)?;
            self.flush()?;
            Ok("ignored the close request, so its app was killed")
        } else {
            self.conn.kill_client(w).map_err(e)?;
            self.flush()?;
            Ok("killed the window's client")
        }
    }
}

pub fn char_keysym(ch: char) -> Keysym {
    match ch {
        '\n' => 0xff0d,
        '\t' => 0xff09,
        c if (c as u32) >= 0x20 && (c as u32) <= 0x7e => c as u32,
        c if (c as u32) >= 0xa0 && (c as u32) <= 0xff => c as u32,
        c => 0x0100_0000 + c as u32,
    }
}

pub fn named_keysym(name: &str) -> Option<Keysym> {
    let n = name.to_lowercase();
    let sym = match n.as_str() {
        "ctrl" | "control" | "control_l" => 0xffe3,
        "shift" | "shift_l" => 0xffe1,
        "alt" | "alt_l" | "meta" => 0xffe9,
        "super" | "super_l" | "win" | "cmd" => 0xffeb,
        "return" | "enter" => 0xff0d,
        "tab" => 0xff09,
        "escape" | "esc" => 0xff1b,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" => 0xff63,
        "home" => 0xff50,
        "end" => 0xff57,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "page_up" | "pageup" | "prior" => 0xff55,
        "page_down" | "pagedown" | "next" => 0xff56,
        "space" => 0x20,
        "menu" => 0xff67,
        "print" => 0xff61,
        _ => {
            if let Some(num) = n.strip_prefix('f').and_then(|d| d.parse::<u32>().ok()) {
                if (1..=24).contains(&num) {
                    return Some(0xffbe + num - 1);
                }
            }
            let mut cs = name.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) => return Some(char_keysym(c.to_ascii_lowercase())),
                _ => return None,
            }
        }
    };
    Some(sym)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keysyms() {
        assert_eq!(named_keysym("ctrl"), Some(0xffe3));
        assert_eq!(named_keysym("Return"), Some(0xff0d));
        assert_eq!(named_keysym("F4"), Some(0xffc1));
        assert_eq!(named_keysym("s"), Some('s' as u32));
        assert_eq!(named_keysym("S"), Some('s' as u32));
        assert_eq!(named_keysym("bogus"), None);
        assert_eq!(char_keysym('é'), 0xe9);
        assert_eq!(char_keysym('€'), 0x0100_20ac);
    }
}

# Computer: a Vicuna plugin

Named Linux computers (virtual 1280x800 screens) your Work agent can open GUI apps on,
click, type into and screenshot. Linux only (x86_64, aarch64).

- **Named and persistent.** Computer A, Computer B, … each have their own home folder in
  `~/vicuna/computers/<name>/home`, so app settings and logins survive across sessions.
  Installed apps are shared with the host. `.gitconfig` and `.ssh` are linked from your real home.
- **One driver at a time.** A session takes a computer with `use_computer`; others are told
  it's in use. The lease expires after 10 minutes without a tool call, or on `release_computer`.
  Screens keep running between sessions until `stop_computer`.
- **No dependencies.** Xvfb is bundled inside the binary (a GLX-free musl build unpacked to
  `~/vicuna/cache/computer/`), and mouse, keyboard and screenshots use XTest directly, so there's
  no need for xdotool or scrot. Only the apps you want to run must be installed.
  Set `VICUNA_COMPUTER_XVFB=host` to use an `Xvfb` from PATH instead.

## Install

Settings → Plugins → paste `vicuna-app/vicuna-plugin-computer` → approve the bundled
binary → enable **Computer** in the MCP dialog for a Work session.

## Live view

Side panel **Computer** (Settings → Plugins → Computer chip, or the side panel's `+`): pick a
computer and watch it at about 1 frame per second (640x400 JPEG). Plugin panels have no network
access, so frames travel through the plugin's own storage: while the panel is visible it
refreshes a `watch` key, and a session with Computer connected captures that screen and writes
the frame. No frames are captured while nobody watches.

## Open it in a browser

Under the live view there is **Open in browser**, **Open in Vicuna's browser**, the password and
**Copy**: the same screen at full frame rate with your mouse and keyboard (noVNC), which is what
pages that fight automation need — a Cloudflare check, a sign-in, a captcha. The agent gets the
same links from the `share_computer` tool.

- **Open in browser** uses `127.0.0.1` when Vicuna itself is open on this machine, and the
  tailnet link otherwise (a `127.0.0.1` tab on a phone would dial the phone).
- **Open in Vicuna's browser** opens the loopback link in the side panel's Browser tab. That tab
  is rendered by `lb` on this host and streamed to whatever client you are on, so it works from
  another device with no tailscale at all — at the cost of a narrower view and one more hop of
  encoding. Only loopback URLs are accepted, so a plugin cannot point it at the internet.

A panel cannot run commands or open tabs (it is a sandboxed opaque-origin iframe), so the panel
asks the app through the bridge (`open`, `copy` — see `pluginBridge.ts`) and the plugin backend
starts the stack. While the panel is watching a running computer:

- `x11vnc` serves its display on `127.0.0.1:59xx` with a per-computer password kept in
  `~/vicuna/computers/<name>/home/.vnc/password` (mode 600);
- `websockify` serves noVNC's web root on `127.0.0.1:60xx`;
- `tailscale serve --bg --https=60xx` publishes it on your tailnet only, so the link is
  `https://<machine>.<tailnet>.ts.net:60xx/vnc.html`.

Both ports are derived from the display number, so Computer A (display :100) uses 5900/6080.
Needs `x11vnc` and `novnc` (`websockify`) installed on the host; `tailscale` is optional (found on
`PATH`, at `/run/host/opt/tailscale/tailscale`, or in `$VICUNA_TAILSCALE`) and only adds the
tailnet link — without it the loopback link and Vicuna's own browser tab still work. Nothing is
exposed to the LAN, and the VNC server keeps asking for the password — but anyone you give the
link and password can drive that computer, so treat the password like a session.

## Tools

`computers`, `create_computer`, `rename_computer`, `delete_computer`, `use_computer`,
`release_computer`, `stop_computer`, `launch`, `screenshot`, `share_computer`, `click`,
`move_mouse`, `drag`, `scroll`, `type_text`, `key` (xdotool-style combos such as `ctrl+s`),
`windows`, `focus_window`, `move_window`, `close_window`. Actions take `screenshot_after: true`
to return the result.

## Notes and limits

- No window manager: windows have no title bars, so use `windows` / `focus_window` / `move_window` / `close_window`
  (`windows` flags windows that are partly off screen).
- Apps get the computer's own `HOME`, `XDG_RUNTIME_DIR` and no D-Bus session address, so
  single-instance apps don't jump onto your real desktop.
- Apps run with your user's permissions, the same trust level as the agent's shell.
- `vicuna-computer list` prints the computers from a terminal.

## Build

```sh
docker run --rm -v "$PWD/xvfb:/out" alpine:3.21 sh /out/build-xvfb.sh   # writes xvfb/vx-<arch>.tgz
cargo build --release
```
Releases: push a `v*` tag. CI builds Xvfb + static musl binaries for both CPUs and attaches
them with the manifest.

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
the frame. No frames are captured while nobody watches. View-only for now.

## Tools

`computers`, `create_computer`, `rename_computer`, `delete_computer`, `use_computer`,
`release_computer`, `stop_computer`, `launch`, `screenshot`, `click`, `move_mouse`, `drag`,
`scroll`, `type_text`, `key` (xdotool-style combos such as `ctrl+s`), `windows`,
`focus_window`, `move_window`, `close_window`. Actions take `screenshot_after: true` to return the result.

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

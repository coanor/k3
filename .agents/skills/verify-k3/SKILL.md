---
name: verify-k3
description: Verify real K3 workflows through the CLI, single-project TUI, or Linux desktop GUI. Use for project import, lyric seeking, rehearsal key and volume changes, and persistence. Includes a Docker route for Linux GUI checks on macOS.
---

# Verify K3 workflows

Read the [feature map](features/README.md). Work from the repository root.
Use Python 3.9 or later and a UTF-8 locale. The fixture needs no account, microphone, separator, or downloaded song.

## Launch

Build the checkout with the [repository toolchain](../../../rust-toolchain.toml). Rebuild after changes.
Stop if the build fails. An older executable can report the same version.

```sh
cargo build --locked -p k3 --bin k3 --target-dir target
```

For a Linux desktop run, also build the GUI. On other hosts, see [Docker](#docker).

```sh
cargo build --locked -p k3-gui --bin k3-gui --target-dir target
```

Each drive launches and closes its own instance. Use the relevant doctor before every run and after a failure.
Compare the CLI version with [Cargo.toml](../../../Cargo.toml). Never attach to a running user session.

## Doctor

### Terminal doctor

Use macOS or Linux with tmux 3.2 or later and an audio output device.
Check that the help lists `--project` and `--no-lyrics-download`.

```sh
python3 --version && tmux -V && target/debug/k3 --version && target/debug/k3 tui --help
```

### GUI doctor

Use Linux with the graphics and audio libraries in the [Docker helper](scripts/verify-gui-docker).
Install Xvfb, xauth, x11-utils, xdotool, Openbox, fonts, and Pillow with XCB support.

```sh
target/debug/k3 --version && test -x target/debug/k3-gui &&
command -v xprop && command -v openbox && command -v xdotool &&
xvfb-run -a python3 -c 'from PIL import ImageGrab; print(ImageGrab.grab().size)'
```

The check must print a display size. During the drive, the GUI must own the focused window.
Its log must also report `status=paused track=original`. A log entry can precede the first frame.

## Drive

Both routes use the [same helper](scripts/verify) to generate a silent WAV and a two-line LRC.
It runs `k3 new` and `k3 show`, checks a duplicate import, and removes the original inputs.
It reopens the project with `k3 show` after the interface quits.

### Terminal

```sh
.agents/skills/verify-k3/scripts/verify
```

The private tmux pane runs `k3 tui --project` with `--no-lyrics-download`.
The helper waits for the project ID, paused audio, the first cue, and `Key +0`.
It sends **Right**, **.**, and **q**. An empty `K3_RELEASE_REPO` makes K3 reject the update lookup.
Expect an update warning in the header.

### Linux desktop

```sh
.agents/skills/verify-k3/scripts/verify --gui
```

This command runs [drive-gui](scripts/drive-gui) inside a private Xvfb display.
Never run the inner driver on a shared desktop. It uses Openbox, Mesa software rendering,
a silent ALSA device, and private K3 settings. Follow the [desktop checklist](features/gui.md)
to inspect the results. The driver checks persistence and captures frames for visual review.

### Docker

Use a local Docker engine and two executable Linux binaries for its CPU architecture.
Check the build revision and binary provenance first. A release cannot verify local product edits.
For a matching ARM64 release, place the verified binaries at the paths below.

```sh
docker version --format '{{.Server.Version}}'
file target/verify-k3/k3-linux-aarch64 target/verify-k3/k3-gui-linux-aarch64
.agents/skills/verify-k3/scripts/verify-gui-docker \
  target/verify-k3/k3-linux-aarch64 target/verify-k3/k3-gui-linux-aarch64
```

The helper builds an Ubuntu 24.04 image. Package installation needs network access.
The actual run has no network. Use the printed host evidence directory and the `gui-*` run name.
This verifies Linux X11 behavior. It does not prove native macOS, Windows, Wayland, or GPU behavior.

## Evidence

Keep the printed run directory under `target/verify-k3`. Report the path and the entry points checked.
Match the ID and key across `commands.txt`, `before.json`, and `after.json`. Compare both cues with `cues.lrc`.
For the TUI, inspect `ready.txt`, `seek.txt`, and `raised.txt`. For the GUI, compare all four PNGs
and both settings snapshots. Use `gui.log` and `desktop.log` for startup diagnostics.
On failure, inspect `failure.txt` or `failure.png` when available. Report the failed action and unverified steps.

## Cleanup

Each run removes its own scratch project and closes its tmux server or private desktop.
Docker removes the container and keeps the build cache. Evidence survives cleanup.
After a forced interruption, identify the exact socket or process from that run before stopping it.
Never kill by process name. Copy evidence elsewhere before `cargo clean`.

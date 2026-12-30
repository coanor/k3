---
name: verify-k3
description: Verify K3 project import, local lyric timing, and saved key changes through the real CLI and single-project TUI on macOS or Linux. Use for terminal workflow checks, not desktop GUI or recording verification.
---

# Verify K3 in a terminal

Read the [feature map](features/README.md) before running the checks. Work from the repository root.
Use Python 3.9 or later, tmux 3.2 or later, a UTF-8 locale, and an audio output device.
The fixture contains only silence. No microphone, account, separator, or downloaded song is needed.

## Launch

Build the checkout with the [repository toolchain](../../../rust-toolchain.toml). Rebuild after source changes.

```sh
cargo build --locked -p k3 --bin k3 --target-dir target
```

Each run creates a new project and starts its own TUI. There is no long-running service.
The TUI is ready when it shows the new project ID, paused audio, the first lyric, and `Key +0`.

## Doctor

Run this read-only check before driving K3 and after any startup failure.

```sh
python3 --version && tmux -V && target/debug/k3 --version && target/debug/k3 tui --help
```

Compare the reported K3 version with `[workspace.package]` in [Cargo.toml](../../../Cargo.toml).
Check for `--project` and `--no-lyrics-download`. If the build failed, stop. An older binary can report the same version.

## Drive

```sh
.agents/skills/verify-k3/scripts/verify
```

The [helper](scripts/verify) generates an eight-second WAV and a two-line LRC in a private directory.
It calls `k3 new` and `k3 show`, checks a duplicate import, and removes the original inputs.
It opens the copied project in tmux with `k3 tui --project` and `--no-lyrics-download`.
It sends **Right**, **.**, and **q** in order. It then reopens the saved project with `k3 show`.

The TUI normally checks GitHub for updates. The helper sets `K3_RELEASE_REPO` to an empty string
in its pane. K3 rejects that value before lookup. An update warning in the header is expected.

## Evidence

Keep the printed `target/verify-k3/run-*` directory. Report its path and the checks that passed.
Read `commands.txt` for commands, output, and exit codes. Compare `ready.txt`, `seek.txt`, and
`raised.txt` with `cues.lrc`. Match the project ID and key in both summaries and both JSON snapshots.
If a screen fails to match in ten seconds, inspect `failure.txt`. Report the failed action and any unverified steps.

For changes outside the map, exercise the affected user entry point separately.
Capture the action, visible result, and saved state. Do not substitute an internal setter or a mock for the user action.

## Cleanup

The helper stops only its own tmux server and removes its temporary project on success or failure.
Each run has a unique socket and evidence directory. Concurrent runs can share the built binary.
After a forced interruption, find the exact socket in that run's `commands.txt`.
Check ownership with `tmux -S "$socket" list-sessions` before using `tmux -S "$socket" kill-server`.
Remove only that run's scratch directory. Copy evidence elsewhere before `cargo clean`.

# Follow local lyrics

A singer can seek through a paused song and see the active lyric change.

## Sub-features

- `lyrics-open` displays the first cue from the copied LRC.
- `lyrics-seek` advances the position and selects the second cue.

## How to get to it (user POV)

Open a project with `k3 tui --project project --no-lyrics-download`. Press **Right** while paused.

## Driving it with tmux

Preconditions: [Import](import.md) succeeded. The second cue starts at four seconds. Audio output is available.

- **Open.** The helper launches the TUI in its private session. Check the project ID in `ready.txt`. Expect `paused`, `1/2`, and both cue texts.
- **Seek.** The helper runs `tmux -S "$socket" send-keys -t k3 Right`. Check `seek.txt` for `00:05`, `2/2`, and the active marker next to `Second cue`.

## Gotchas

Both lines are visible before the seek. Check the active cue and position together.
If audio is unavailable, report the device error from the captured pane. The CLI summary cannot prove timing.

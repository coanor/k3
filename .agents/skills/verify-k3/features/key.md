# Save a key change

A singer can raise the key by one semitone and keep the change after quitting.

## Sub-features

- `key-raise` changes the key while the project is open.
- `key-reopen` reads the saved key in a new process.

## How to get to it (user POV)

Open `k3 tui --project project --no-lyrics-download`. Press **.** while recording is idle. Press **q** to quit.

## Driving it with tmux and the K3 CLI

Preconditions: The [lyrics session](lyrics.md) is open. The initial summary shows `key shift: +0 semitones`.

- **Raise.** The helper runs `tmux -S "$socket" send-keys -t k3 -l .`. Expect `Key +1` and a save confirmation in `raised.txt`.
- **Quit.** The helper runs `tmux -S "$socket" send-keys -t k3 -l q`. Check that the pane reports exit code 0.
- **Reopen.** Run `k3 show --project project`. Match the original ID and `key shift: +1 semitones`. Check that `key_shift_semitones` in `after.json` is 1.

## Gotchas

A save notice alone cannot prove persistence. Read the project after exit.
The silent fixture verifies the saved setting. It cannot prove the audible pitch change.

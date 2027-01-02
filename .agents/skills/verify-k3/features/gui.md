# Rehearse on the desktop

A singer can resume a saved song, follow its lyrics, and adjust the key and volume.

## Sub-features

- `gui-resume` restores the last project in the library.
- `gui-seek` moves the active lyric when the singer seeks.
- `gui-key` saves a semitone change in the project.
- `gui-volume` saves the playback volume in desktop settings.

## How to get to it (user POV)

Launch `k3-gui` with a previously selected song. Keep focus in the rehearsal window.
Press **Right**, **.**, and **Down**. Close the window with **Alt+F4**.

## Driving it with Xvfb and xdotool

Preconditions: Run the [GUI doctor](../SKILL.md#gui-doctor). The helper creates an eight-second
project with two local lyrics. It seeds the last project ID and 50% volume in private settings.

Run `.agents/skills/verify-k3/scripts/verify --gui` on Linux or use the [Docker command](../SKILL.md#docker).
Review the four screenshots in sequence. Match each action to `commands.txt`.

- **Resume.** In `ready.png`, check that **K3 rehearsal** is selected. The time reads `0:00 / 0:08`. The underline marks **Start here**.
- **Seek.** After `Right`, check `seek.png` for `0:05 / 0:08`. The underline moves to **Second cue**. Playback stays paused.
- **Raise the key.** After `period`, the key changes from `0` to `+1` in `raised.png`.
- **Lower the volume.** After `Down`, the volume slider moves left in `volume.png`.
- **Close.** Check the GUI exit status. Match the project ID in both CLI summaries and `settings-after.json`.
  The final summary must show `+1 semitones`. The saved volume must be `0.45`.

## Gotchas

Both lyric lines stay visible. Check the underline and time. A changed frame alone proves neither.
The helper checks file persistence automatically. Report visual success only after inspecting the images.
The silent output device cannot verify audible pitch, sound quality, or microphone input.
This route covers shortcut keys and session restore. It does not exercise the folder picker or mouse controls.

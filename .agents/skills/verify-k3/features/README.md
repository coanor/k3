# K3 verification map

Run the [launch and doctor checks](../SKILL.md#launch) for the selected interface.
Run commands from the repository root. In the recipes, `k3` means the newly built CLI.
Fixture paths are relative to each run's private directory.

| Feature | User actions | Evidence |
| --- | --- | --- |
| [Project import](import.md) | Create, inspect, and retry the same destination | `commands.txt`, `before.json` |
| [Terminal lyrics](lyrics.md) | Open the copied song and seek to the second cue | `cues.lrc`, `ready.txt`, `seek.txt` |
| [Terminal key change](key.md) | Raise the key, quit, and reopen | `raised.txt`, `commands.txt`, `after.json` |
| [Desktop rehearsal](gui.md) | Restore a song, seek, change key and volume, and quit | Four PNGs, settings snapshots, project manifests, and `commands.txt` |

Run `.agents/skills/verify-k3/scripts/verify` for import and both terminal features.
Add `--gui` in a separate Linux run for import and desktop rehearsal. Review the screenshots.
Keep each run directory. Identify the first failed action and mark later steps as unverified.
Terminal library mode, microphone capture, and separation need separate evidence.

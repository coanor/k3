# K3 terminal verification map

Run the [launch and doctor checks](../SKILL.md#launch) first.
From the repository root, run `.agents/skills/verify-k3/scripts/verify` once for all three features.
The helper runs each step in order. The commands below use paths relative to its private directory.
`k3` denotes the freshly built executable.

| Feature | User actions | Evidence |
| --- | --- | --- |
| [Project import](import.md) | Create, inspect, and retry the same destination | `commands.txt`, `before.json` |
| [Local lyrics](lyrics.md) | Open the copied song and seek to the second cue | `cues.lrc`, `ready.txt`, `seek.txt` |
| [Saved key](key.md) | Raise the key, quit, and reopen | `raised.txt`, `commands.txt`, `after.json` |

Keep the full run directory even when a step fails. Identify the first failed action.
Report later steps as unverified. This map covers single-project terminal mode.
Library mode, desktop controls, microphone capture, and separation need separate evidence.

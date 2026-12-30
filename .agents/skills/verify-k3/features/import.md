# Import a local project

A singer can copy audio and lyrics into a new project without overwriting an existing project.

## Sub-features

- `import-copy` saves independent copies of both files.
- `import-show` reopens the project and displays its identity.
- `import-conflict` rejects a second import into the same directory.

## How to get to it (user POV)

Use `k3 new` with a song, an LRC file, and a new destination. Use `k3 show` to inspect the result.

## Driving it with the K3 CLI

Preconditions: The helper has created `silence.wav` and `cues.lrc`. The directory `project` does not exist.

- **Create.** Run `k3 new --root project --song silence.wav --lyrics cues.lrc --title "K3 rehearsal"`. Expect the absolute project path.
- **Inspect.** Run `k3 show --project project`. Check the title, project ID, source, zero takes, and zero key shift.
- **Retry.** Repeat the creation command with `--title Replacement`. Expect exit code 1 and a directory conflict. Compare the manifest with `before.json`.
- **Check the copies.** Compare both files byte for byte with `source/silence.wav` and `lyrics/cues.lrc` under the project. Remove the fixture inputs before opening the [TUI](lyrics.md) or [GUI](gui.md).

## Gotchas

Even an empty destination directory causes a conflict. Create only its parent.
An unrelated input error can also return exit code 1. Check the error text.

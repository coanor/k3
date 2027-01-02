# K3 project storage and cloud transfers

This document records the agreed release plan. It describes planned behavior.

| Release | Scope | Delivery boundary |
| --- | --- | --- |
| v0.1.10 | Phase 1. Reduce local storage use. | Ship independently of cloud support. |
| v0.2.0 | Phase 2. Connect storage and transfer projects. Phase 3. Handle conflicts, deletion, batches and recovery. | Ship both phases together in the desktop GUI. |

## v0.1.10 — Local storage

### Separation and playback

- Keep the original song and the final accompaniment WAV at the current precision.
  Continue to mix backing vocals into the accompaniment when requested. Discard
  the separate backing-vocal output after the mix succeeds.
- Add **Save vocal track** to the separation settings. Default it to off.
  Keep the isolated lead vocal only when enabled for a new separation run.
  This preference never controls personal microphone recordings.
- Changing the setting alone must leave existing files intact. Show **Vocals**
  only when the setting is on and the project has a playable vocal track.
  Enabling the setting cannot restore an absent track. The user can separate
  the song again to produce it.
- Keep the last working separation until its replacement is committed.
  A cancelled or failed run must leave the previous project usable.

| Shortcut | Vocals hidden | Vocals visible |
| --- | --- | --- |
| 1 | Original | Original |
| 2 | Backing | Backing |
| 3 | Take | Vocals |
| 4 | Take | Take |

Keep existing playback and recording availability checks. Update the shortcut
tables and user guides in English, Simplified Chinese and Traditional Chinese.

### Project compatibility

The current `SeparationManifest` requires a vocal path and pairs the backing-vocal
file with its model metadata. Support an accompaniment-only result and retain
model provenance even when the corresponding standalone file is absent.
Keep older projects readable. Check the worker response, CLI import and
cleanup, shared project loading, GUI and TUI playback, recording and remixing.
Do not invent paths for files that do not exist. Verify compatibility with
older readers before deciding how to version the changed format.

### Storage management

In **Settings → Storage management**, scan the current projects folder. Show
project count, total size, and reclaimable bytes for lead and backing vocals
separately. Allow the user to select categories. **Clean up** opens a second
confirmation with the file count, size and a permanent deletion warning.

Only process standalone stems positively identified by the project manifest.
Skip busy projects, changed manifests, unsafe paths and files referenced by
anything being kept. Never follow symlinks or delete files by filename pattern
alone. Preserve the original, accompaniment, lyrics, backgrounds, takes, exports
and unrelated files. Update the manifest safely before permanently removing
the selected files. Report failures and actual bytes removed. Do not use the
system trash for this cleanup.

## v0.2.0 — Manual cloud transfers

### Phase 2 — Connections and transfer rules

Cloud storage is off by default. The Rust `k3-cloud` crate handles transfers
independently of the Python separator. K3 connects directly to S3-compatible storage
or native Alibaba Cloud OSS. Users supply their own bucket. Keep storage logic
independent of the GUI. This release does not add cloud commands to the CLI or TUI.

**Settings → Cloud storage** manages named profiles. Each has a provider,
endpoint, region, bucket, prefix (default `k3/`), access mode and credential
reference. Support path-style addressing for S3-compatible endpoints.

- Save unverified profiles, but require a successful connection test before
  activation. Check permissions for the selected mode. Support read-only access
  even when the credentials allow writes. Hide upload and cloud deletion in
  read-only mode and block both in the transfer layer.
- Activate one profile at a time. Isolate indexes, transfer history, deletion
  markers and queued work by storage destination. Pause the previous profile's
  tasks on switch. Editing a destination must never redirect pending transfers.
- When users choose to remember keys, prefer macOS Keychain, Windows Credential
  Manager or Linux Secret Service. If saving there fails, store the pair in
  plaintext under its profile reference in the local `cloud/profiles.json`
  (mode `0600` on Unix). Remove that pair after a successful keychain save.
  Keep session-only keys in memory. Exclude secrets from GUI events, project
  manifests, logs, queue records and cloud objects.
- Use HTTPS and inherit the bucket's encryption policy. K3 does not change
  bucket settings or apply client-side encryption. Anyone with read access to
  a prefix can retrieve the recordings in it. Use a separate bucket or prefix
  for a shared library.

### Cloud contents

Store each project under `<prefix>/projects/<project-uuid>/`. Match projects
by UUID across devices and renames. Keep files independent within each project.
Use SHA-256 of original file bytes to detect changes and verify restored files.
Use Zstandard level 3 for WAV and text. Transfer already compressed audio and
images as stored. Record the encoding and original size for each object.

| Content | Upload policy |
| --- | --- |
| Original song, latest accompaniment, lyrics and background | Include managed files that exist. Keep one current accompaniment. |
| Project metadata | Build a filtered cloud manifest. Retain model information and omit references to excluded files. Leave local `project.json` unchanged. |
| Personal recordings | Default to none. Only upload explicitly selected dry tracks and their render settings. |
| Standalone lead and backing vocals | Always exclude, even when saved locally. |
| Rendered mixes, exports, temporary files and unrelated content | Always exclude. |

Apply this allowlist to single, batch and resumed uploads. Preserve previously
uploaded takes when they are left unchecked. Exclude local-only recordings from
the pending upload indicator unless selected. Store the effect preset, vocal
level, key, timing corrections and outro choice needed to recreate a mix.
Use the latest accompaniment when rendering on download or first playback.
After a new separation, a restored mix may sound different from an earlier one.

### Library and interaction

- Show one searchable project list with distinct states for local only, cloud
  only, up to date, local changes, cloud changes and conflicts. Show cached
  results immediately. Refresh metadata in the background on launch and on
  request. Mark offline results as cached. Never fetch audio during refresh.
- Clicking a cloud-only project downloads the complete allowed project, including
  all cloud recordings, then opens it. Show progress and allow cancellation.
  Offer **Download selected files…** to skip recordings. Always include the
  files required for the selected content to work.
- Expose manual upload and download actions. Upload changes only the cloud
  project. Download changes only the local project. No background bidirectional
  sync. A restored project must work without network access.

### Phase 3 — Merging and deletion

Compare both sides with the last known common state per item. Preserve
independent changes. When both sides changed the same field or file, show
**Local** and **Cloud** choices per conflict, plus **Use all local** and
**Use all cloud**. Choosing the destination version skips that change.
Cancelling must preserve both versions.

For example, if the laptop edits lyrics and the cloud has a new background,
upload the lyrics and leave the remote background intact. Downloading later
can bring that background to the laptop. Do not mark skipped changes as copied.

- Merge independently added takes without dropping existing ones. Honor the
  upload selection. Compare take IDs and dry-file hashes so timestamp collisions
  cannot overwrite different recordings. Resolve conflicting render settings
  separately from the dry audio.
- When deleting a local take or project that exists in the cloud, offer
  **Also delete from cloud**, unchecked by default, for a writable profile.
  Local deletion alone leaves the cloud copy intact. A full download restores
  locally deleted takes. Cloud-only projects offer **Delete from cloud**.
- Explicit cloud deletion leaves a deletion marker for the take or project.
  A stale device must skip it during upload and keep its own local files.
  Missing files alone never authorize a remote deletion. If a cloud deletion
  fails, report the outcome separately from local deletion.

### Transfer queue and integrity

Support individual projects, multiple selection, select all, upload all local
projects and download all cloud projects. Use a collapsible background queue
with two concurrent files by default. Show progress, speed, remaining bytes
and task details. Support pause, cancellation, retry and resumable transfers.
Prioritize audio processing during recording.

Persist tasks and checkpoints. Resume interrupted work on restart or reconnect
when the matching profile and credentials are available. Respect deliberate
pauses. Check the source revision and destination before resuming. Reconcile
concurrent updates before publishing the cloud manifest so a stale upload
cannot silently replace a newer revision. Keep the previous usable files until
the new revision is committed.

Treat remote paths and metadata as untrusted. Stage downloads, enforce path
and size limits, verify hashes after decompression and validate the project
before exposing it in the local library. A failed transfer must leave the last
usable copy intact.

## Release checks

Use non-UI tests for storage, format and transfer behavior. Verify GUI flows
manually in each supported language.

| Release | Checks |
| --- | --- |
| v0.1.10 | Open legacy and accompaniment-only projects. Play, record, remix and re-separate. Verify both shortcut layouts. Cancel cleanup, then confirm it on disposable copies and compare retained files. |
| v0.2.0 | Exercise both providers and both access modes. Inspect uploaded objects for exclusions. Round-trip a selected dry take and render it offline. Verify a second upload skips unchanged audio. |
| v0.2.0 | Use two devices to exercise independent edits, conflicts, local-only deletion, restoration and stale uploads after cloud deletion. Interrupt a batch, switch profiles and restart. Verify isolation, resume and checksum failure handling. |

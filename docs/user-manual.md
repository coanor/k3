# K3 user guide

For installation shortcuts, new-version detection, and update/uninstall commands, see the [installation guide](install-packages.md#update-or-uninstall-an-online-installation).

**English** | [简体中文](user-manual.zh-Hans.md) | [繁體中文](user-manual.zh-Hant.md)

Prepare a song, sing along, and save your recording. This guide uses the desktop GUI;
button names below match the English interface. Change the interface language in **Settings**.

## 1. Install and open K3

The GUI is available on **Windows x64** and **Linux x64/ARM64**.
macOS and Windows ARM64 currently provide CLI/TUI only; see the
[project README](https://github.com/coanor/k3) for those platforms.

Install [v0.1.9](https://github.com/coanor/k3/releases/tag/v0.1.9):

Windows — open PowerShell and paste:

```powershell
irm -ErrorAction Stop https://github.com/coanor/k3/releases/download/v0.1.9/get.ps1 | iex
```

Linux — open a terminal and paste:

```bash
curl -fsSL https://github.com/coanor/k3/releases/download/v0.1.9/install.sh | bash -s -- --version v0.1.9
```

For a new installation, choose a disk with **at least 12 GiB free (24 GiB for CUDA)**, enter a new or empty installation folder,
and confirm with `y`. Installation needs internet access. It downloads the programs,
Python and default separation models; you do not need to install them yourself.
The installation directory usually uses 2–10 GiB afterward; retained dependency caches use additional space. Installer messages are in English.
If an existing online installation is found, the installer instead selects it for
an update and asks you to confirm; see the upgrade instructions below.

Windows requires Windows 10/11. Linux requires glibc 2.39 or later and a graphical desktop.
On Ubuntu 24.04, install the required system libraries first:

```bash
sudo apt update && sudo apt install libasound2t64 libfontconfig1 libxkbcommon-x11-0 libegl1 libgl1-mesa-dri
```

When installation finishes, open **`k3-gui.exe`** on Windows or **`k3-gui`** on Linux
from your chosen installation folder. Keep the whole folder together.

<a id="linux-audio"></a>

### Linux audio setup

K3 can play the backing and capture the microphone through one JACK client.
If you already run a JACK server, K3 can use it directly. You can also keep
using ALSA without installing JACK.

On a **PipeWire** desktop, `pipewire-jack` provides the JACK client library
and `pipewire-alsa` routes ordinary ALSA playback and fallback recording
through PipeWire. Close K3 before installing the adapters.

**Arch Linux** users can install both packages and then start K3 normally.

```bash
sudo pacman -S --needed pipewire-jack pipewire-alsa
```

On **Ubuntu 24.04**, install both packages and run the second command from
the K3 directory. The [pw-jack launcher](https://docs.pipewire.org/page_man_pw-jack_1.html)
selects PipeWire's JACK library for this process.

```bash
sudo apt install pipewire-jack pipewire-alsa
pw-jack ./k3-gui
```

K3 requests **Low latency · 128 frames** by default. If the audio crackles or
cuts out, choose **Settings → PipeWire buffer → Stable · 256 frames**, then
restart K3. The GUI remembers the selection. In the terminal, add
`--stable-audio` to `k3 tui` for one session.

The two requests use `128/48000` and `256/48000`. PipeWire chooses the actual
rate and buffer size. Check the active driver in `pw-top` while recording.
If you already set `PIPEWIRE_LATENCY`, `PIPEWIRE_QUANTUM` or `PIPEWIRE_RATE`,
K3 leaves those settings in control. Remove any previous latency prefix from
your launch command to try the GUI setting.

With WirePlumber, run `wpctl status` to check the microphone and stereo output.
Start a recording and look for **JACK** and the expected input name in the
recording status. If the wrong input appears, stop and check the device order.
To compare with ALSA, close K3 and run `K3_AUDIO_BACKEND=alsa ./k3-gui`
from the K3 directory. This setting lasts for one launch.

### Upgrade an existing installation

In an online installation with GUI upgrades, open **About** and choose **Prepare upgrade**.
K3 checks the latest stable release and tells you whether it can keep the installed
runtime and models. Finish active tasks and close other K3 sessions, then choose
**Upgrade and restart**. Cancel to discard the prepared update.

Close K3, then paste one command to upgrade an **online installation** to the latest
stable release, including older versions such as v0.1.1 that have no `update` script.

Windows PowerShell:

```powershell
irm -ErrorAction Stop https://github.com/coanor/k3/releases/latest/download/upgrade.ps1 | iex
```

Linux/macOS:

```bash
curl --proto '=https' --proto-redir '=https' -fsSL https://github.com/coanor/k3/releases/latest/download/upgrade.sh | bash
```

The installer and upgrade entry look for an existing online installation. If exactly
one is found, its folder is selected automatically; confirm the displayed folder with
`y`. If several are found, select one from the list. If none is found, enter the
**existing K3 installation folder** manually. The upgrade entry verifies the downloaded
installer and updates K3 in place. Keep at least
12 GiB free for a full CPU/MPS installation, or 24 GiB for CUDA. Existing model weights are reused when their
SHA-256 matches the new release; only missing or changed weights are downloaded.
Your projects and recordings are retained;
upgrades from legacy releases also keep the old installation in a sibling
`.k3-previous-*` backup folder. Keep that backup until you have checked the upgrade.
Installations made with `.exe`, `.deb` or `.pkg` use their system installer or package manager.

Successful online installs remember their location for later updates. Windows uses
the current user's `HKCU\Software\K3\OnlineInstallations` registry key; no administrator
permission is required. Linux/macOS keep a per-user location record. Older releases
can be found through default folders, the current folder, PATH or application
shortcuts. An old installation in an arbitrary custom folder may require manual
selection once. An explicit `--prefix` / `-InstallDir` always selects that folder.

## 2. Choose where to save your songs

K3 keeps your selected **projects folder**. If you have not selected one, the GUI creates
a `K3` folder in your system Music folder for prepared songs, lyrics and recordings.
If the system does not specify a Music folder, K3 uses `Music/K3` in your home folder.
If K3 cannot create or read the default folder, select another folder when prompted.

The **gear button** opens Settings. Select **Change folder** to open the system folder
picker. If a song is playing, confirm first. K3 scans the selected folder before saving
the change. Cancel to keep the current folder and return to Settings.

You can also set the volume, default separation profile and interface language.
Under **Appearance**, choose **Follow system**
(the default), **Always dark** or **Always light**. The theme changes immediately.
K3 saves your settings automatically and reopens your last project paused at startup.

In **Projects**, an amber crossed-out split arrow marks a song that still needs
separation. A green microphone means the song has saved takes. Hover over the
microphone to see how many. A separated song without takes shows just its title.

Choose **Name**, **Recorded**, or **Created** next to **Projects**. Click the
arrow beside the menu to switch between ascending (∧) and descending (∨).
For dates, ascending shows the oldest first. K3 remembers the order and applies
it to search results. When sorting by recording time, songs without takes appear last.

When creating a project, K3 looks for artwork embedded in the original audio.
It saves an unblurred copy as `lyrics-background.jpg` in the project folder
(up to 1600 pixels on its longest side). The lyrics view softens the image and adjusts
its brightness to match the theme.
Without artwork, the background stays plain.

For existing projects, open **Settings → Lyrics backgrounds** and choose
**Fill missing backgrounds**. K3 checks the entire loaded library, even with
a search filter active. It skips existing images and reports how many backgrounds
it added, how many were already set, how many songs had no usable cover, and
how many projects failed. You can close the panel or stop after the current
song. Running it again keeps completed work and fills any gaps, including
backgrounds you previously removed.

Right-click a song and open **Lyrics background**. **Choose image…** replaces
the project's copy with a JPEG, PNG or WebP image from your computer (up to 24 MiB).
**Use album cover** reads the original audio again, including for older projects.
**Remove background** deletes only the project copy. The original audio and the
image you selected stay intact.

Right-click a song and choose **Separate again…** to use the source audio saved in that project.
Check the current separation settings and confirm **Replace stems** to queue the job.
K3 keeps the lyrics and recordings.

The same menu lets you open the project folder, see **Project details**, or choose
**Delete project…**. Check the name and path before confirming. **Move to trash**
moves the entire project folder, including all recordings and any other files
inside it. Files outside that folder stay in place. If your system cannot trash
the folder, K3 reports the error and leaves it in place.

To compare separation settings, open **Project details** for each song. It shows
the profile, primary and backing vocal models, device selection, reported backend,
segment sizes (primary / backing vocals) and autocast setting. A dash means the
setting was unavailable. Older projects keep the information they already have.

K3 stores these settings in `project.json` under `separation.details.config` alongside
the model IDs, hashes and profile in `separation.details.provenance`. A successful
replacement updates the settings with the stems. A failed replacement keeps both.
The project stores the current result only.

## 3. Add a song

1. Click **Separate song**, then **Choose files**. Select one or more audio files.
2. Start with the hardware recommendation: **Fast** for CPU/older or small GPUs, **Balanced** for modern GPUs with 6–8 GiB VRAM, or **Quality** at 8 GiB or more. Existing preferences are kept. You can change the profile and quality model in Settings.
3. Click **Create and separate** for one new song, or **Queue selected** for several.
4. Wait for the prepared song to appear in the left-hand project list, then select it.

Select **Auto (GPU preferred)**, **CPU only**, or **GPU only** in the separation page or Settings. CPU disables GPU inference. GPU reports an error when no compatible accelerator is available; Auto can fall back to CPU. The choice is saved and applies to new jobs.

After you queue songs, K3 returns to the lyrics and continues preparing them in the
background. If some files were skipped, the panel stays open so you can review the
message. Press **Esc** to return to the lyrics. Click the progress card to reopen
the panel and add more songs. The card shows the current song, the queue and the
percentage completed for the current stage.

Use **Pause** and **Resume** on either progress card to continue from the same point.
Pausing keeps the model in memory and holds the queue. On Windows, the worker pauses
at its next progress update. **Stop** ends the current song and starts the next queued
song. Closing K3 stops the worker and saves the separation queue. When you reopen
the library, K3 restarts the interrupted job first, then processes the remaining songs in order.

To retry after using **Stop** or after a failure, right-click the project and choose **Separate
again…**. For two-pass separation, K3 saves the completed first pass under `stems`.
If the source, model, device and settings still match, K3 can skip straight to backing
vocals. An interrupted pass starts over. K3 removes the temporary tracks on success.

You can play or record another project during preparation. A project whose stems are being
replaced is temporarily unavailable. **Replace stems** or **Queue & replace** recreates tracks
from that project's **saved original audio**, keeping lyrics and recordings. A newly selected
file with the same project name does not replace the saved original.

The default models work offline after installation. Optional models such as **Kim Vocal 2**
or **Compatible** may need additional downloads on first use. Separation can leave some
voice or instrument leakage; try another profile and replace stems if needed.

## 4. Listen and add lyrics

Click Play and select a track:

| Track | What you hear |
| --- | --- |
| **Original** | The original song |
| **Backing** | The accompaniment, with backing vocals preserved by default in all separation profiles |
| **Vocals** | The separated lead vocal |
| **Take** | Your selected saved recording mixed with accompaniment |

Use the progress bar to seek, the volume slider to adjust sound, and the key controls to
raise or lower the song's pitch.

Select **Take** to shift the recorded voice and backing together without changing playback
speed. Use `,` to lower the key, `.` to raise it and `/` to return to the recorded pitch.
Each take remembers its own shift from −12 to +6 semitones. You hear the change immediately.
Wait for **Saving…** to disappear before sharing the updated mix. The original microphone
recording stays intact. The other tracks share a separate rehearsal key.

For synchronized lyrics, click **Find lyrics**, search by song title or artist, preview a
result, then click **Use this version**. Search needs internet access. Existing lyrics stay
unchanged until you save a result. You can cancel without replacing them.

**Word timing only** is on by default each time you open **Find lyrics**. Turn it off
to include line-timed versions (LRC) below word-timed results (YRC).
A YRC line fills in as you sing, following the timing of
each character or word. LRC keeps the whole line highlighted. Both formats keep
the three-second countdown. Saving a YRC version keeps the original LRC file.

**Reading · Auto** uses available timed readings from NetEase and local dictionaries.
It hides Cantonese tone numbers and shows romaji when it detects Japanese kana.
For songs written entirely in Chinese characters, you may need to choose a mode.

| Cantonese mode | Reading for 如果 |
| --- | --- |
| **Cantonese · Jyutping** | jyu gwo |
| **Jyutping with tones** | jyu⁴ gwo² |
| **Easy Cantonese** | yv guo |

**Easy Cantonese** uses familiar Pinyin spellings such as `v` for the vowel ü.
It keeps Cantonese endings such as `-p`, `-t` and `-k`. **Japanese · Kana** shows
hiragana. **Reading · Off** hides readings.

K3 remembers the mode for each project and leaves the original lyrics intact.
Readings work offline. They follow timed words or appear above the whole line
when word timings are unavailable or do not match.

## 5. Record yourself

1. Connect your headphones and microphone. Choose the input and output in your system audio settings.
2. Open a prepared song with a Backing track. The first recording defaults to **Clean**. If you pick a different **Effect**, K3 remembers it for that song.
3. Click the round **Record** button. K3 starts the backing track from the beginning and records your microphone.
4. Live microphone monitoring is on by default while recording. Use **Microphone monitoring** in Settings or press **M** to change the saved preference.
5. Click **Stop**. K3 saves the recording automatically. The progress panel shows the current step, elapsed time, and the percentage of vocals mixed with the backing track.
6. K3 selects the new **Take** and pauses at 00:00. Press **Space** to listen.

To abandon a recording **before stopping**, press **Shift + Delete** and choose
**Stop and discard**. Recording continues while the dialog is open. Press **Esc**
to keep recording. Discarding removes the temporary audio, skips mixing and leaves
all previous takes intact.

Open **Settings → Recording levels** to adjust the backing track and software monitor in your headphones. Neither changes the saved mix. If you use direct monitoring on your audio interface, turn off **Microphone monitoring** in K3 and lower the backing track if needed.

**Vocal level** controls the saved mix. At 100%, K3 sets one gain for each new take based on its active vocal level. Lower it to soften the voice or raise it to bring the voice forward. For an existing recording, select the take and click **Apply to selected take** to replace its mix. The dry recording stays intact.

Each recording is a separate take. If you stop once the last nonempty timed lyric appears,
the mix keeps the full instrumental outro. If you stop earlier or there are no timed lyrics,
the backing ends at the recorded length. The dry recording always ends when you stop.
Delayed vocals and reverb can ring out. Closing K3 stops and saves the recording before exit.

**Settings → Recording format** applies to new takes across projects. Existing takes keep their
formats when you change effects, timing, key or vocal level.

| Format | Dry microphone track | Stereo mix |
| --- | --- | --- |
| Compact (default) | 24-bit FLAC | Opus, 192 kbps |
| Lossless | 24-bit FLAC | 24-bit FLAC |
| Original | 32-bit float WAV | 32-bit float WAV |

The estimates in Settings cover both files at 48 kHz. Size varies with the audio, channel count
and sample rate. K3 uses temporary WAV files while saving. If encoding fails, K3 keeps the
affected audio as WAV and shows a warning.

K3 starts the microphone while the backing is paused. The first backing frame
sets the start of the dry track, even when the song begins with silence. K3 uses
the device timestamps and frame counts to trim pre-roll and fill missing frames
with silence. When device timing is unavailable, K3 estimates timing from playback
commands and incoming packets. Speech, noise and missed verses never shift the song.
Earlier takes keep their saved timing.

For [duplex recording on Linux](#linux-audio), K3 tries the first physical
input and output devices listed by JACK. It uses one or two microphone
channels, skips playback monitors and requires stereo output. If the JACK
stream cannot start, K3 falls back to ALSA.

For each JACK take, K3 reads the sample rate, buffer size and port latencies.
It aligns the dry track to the backing on the shared clock. A manual project
offset still applies. Saved ALSA calibration only affects ALSA recordings.

On Windows, K3 tries **Focusrite USB ASIO** when both default audio devices
use Focusrite USB and the driver exposes two inputs and two outputs. Look
for the driver name in the recording status. The backing and microphone share
one stream. K3 uses the driver's current input and output latencies to align
the dry track. Auto-calibration measures the Windows shared audio path, and
its saved correction is ignored for ASIO takes. An explicit project offset
still applies.

If ASIO is unavailable, K3 uses the playback device's position and the number of frames
already submitted to estimate when the backing reaches the output. If the
device clock is unavailable at startup, K3 falls back to the previous playback
method. Each method has its own calibration, so a correction saved with the
previous method does not shift a new recording using the device clock.

Calibration is optional. Use it if your device has a consistent delay that its
timestamps do not account for.

To measure your device delay, open **Settings → Recording levels → Auto-calibrate**.
Pause playback, take off your headphones and turn off direct monitoring on the interface.
Hold one earcup near the microphone, then choose **Play test sounds**. Keep it still
for about four seconds. The microphone audio stays in memory and is discarded.
You can cancel at any time. Restore direct monitoring afterwards if you use it.

K3 checks three test sounds against the microphone signal. If at least two return
consistently, it subtracts the offset already reported by the device clock and saves
the remaining correction for new desktop recordings. An unreliable result leaves
the previous value in place. The correction is specific to the input and output
devices, sample rates and channel counts. Repeat the test after changing driver buffers.

You can also edit **Correction (ms)** manually. Positive moves late vocals earlier,
negative moves early vocals later, and zero removes the extra correction.
To update a previous recording, select it and choose **Apply timing to take**.
This replaces its previous correction and rebuilds its mix.
A nonzero project override from `--latency-ms` takes priority.

For troubleshooting, launching K3 from a terminal with `K3_DIAGNOSE_BLEED=1` enables an
optional correlation report on standard error when a new recording is mixed. It does
not change the saved timing.

Each take keeps its own **Effect** in `project.json`. Switching songs or takes restores the
selected recording's effect and reuses its mix. New recordings use the selected effect.
Changing **Effect** manually rebuilds only the selected take and preserves the original
microphone recording. The progress bar shows the vocal mix percentage, followed by finishing,
compression when needed, saving and loading. K3 skips the progress window for a cached mix.

## 6. Share or delete a recording

To share a recording, open the song's `takes` folder. Preview the file with **`mix`** in its name
(`.opus`, `.flac` or `.wav`) and copy it elsewhere to send it. Files marked **`dry`** contain only
the microphone recording. Keep both files in the project for playback and remixing.

To delete a take, select it in **Take**, open **⋯**, and choose **Delete selected take…**.
The confirmation defaults to **Keep take**; Enter or Esc keeps it. Click **Delete take** to
remove that recording. Other takes, lyrics and song tracks remain.

Back up the **whole projects folder** to preserve your songs and recordings. When updating
K3, install into a new empty folder. If necessary, select your existing projects folder in Settings.

## 7. Optional: songs from NetEase Cloud Music

Sign in to `music.163.com` in Chrome. In K3, open **Separate song**, enable the experimental
NetEase source and click **Import Chrome login**. Search or open **Liked songs**, select songs,
then click **Queue selected songs**. Only download songs your account is allowed to access.

Scroll over the song list to browse it, or use **Previous** and **Next** or the **Page Up** and **Page Down** keys. Songs stay selected as you browse.

A yellow check means queued. A green check means the audio has downloaded. K3 creates
a project immediately, so you can play the original while the song waits or runs its first
separation. The project list shows the separation status. K3 saves separation jobs across
restarts. Downloads that have yet to finish need to be selected again after a restart. You can continue
adding songs while downloads and separation run. If the session expires, sign in again
in Chrome and click **Import Chrome login** to resume queued downloads.
This experimental source may stop working; local audio files remain an alternative.

## 8. If something goes wrong

| Problem | What to try |
| --- | --- |
| Installation reports low disk space | Choose another disk or free space; use a new or empty installation folder. |
| GUI will not open | Check the platform requirements and, on Linux, the system libraries above. Keep all installation files together. |
| No sound or microphone recording | Check the operating system's default devices and volume. Recording needs a prepared Backing track. |
| Echo while recording | Use headphones or turn off live monitoring. |
| Lyrics are missing | Use Find lyrics with a more specific song title and artist. |
| Separation fails | Check free space and internet access if a model download is needed; try Quality with Runtime default again. |

If the problem continues, open the **information button → About**, find the diagnostics log
path, and include that log and any copied error text when reporting the problem. A Windows
startup error dialog also gives the log path if the GUI cannot open.

In the rehearsal window, **Space** plays or pauses and **←** / **→** skip back or
forward 5 seconds, even after you click a button or slider. In a text field or an
open dialog, these keys stay with that control. Use **Enter** to activate a focused button.

Use **1–4** to switch tracks, **R** to start or stop recording, **M** to toggle
monitoring, **L** to find lyrics, and **Esc** to close a panel.

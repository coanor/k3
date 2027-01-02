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

## 3. Add a song

1. Click **Separate song**, then **Choose files**. Select one or more audio files.
2. Start with the hardware recommendation: **Fast** for CPU/older or small GPUs, **Balanced** for modern GPUs with 6–8 GiB VRAM, or **Quality** at 8 GiB or more. Existing preferences are kept. You can change the profile and quality model in Settings.
3. Click **Create and separate** for one new song, or **Queue selected** for several.
4. Wait for the prepared song to appear in the left-hand project list, then select it.

Select **Auto (GPU preferred)**, **CPU only**, or **GPU only** in the separation page or Settings. CPU disables GPU inference. GPU reports an error when no compatible accelerator is available; Auto can fall back to CPU. The choice is saved and applies to new jobs.

You can add more songs while K3 works. The progress card shows the current song and queue;
its percentage is for the current processing stage. Press **Esc** to return to playback:
preparation continues in the background. Click the progress card to reopen it.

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

For synchronized lyrics, click **Find lyrics**, search by song title or artist, preview a
result, then click **Use this version**. Search needs internet access. Existing lyrics stay
unchanged until you save a result. You can cancel without replacing them.

**Word timing only** is on by default each time you open **Find lyrics**. Turn it off
to include line-timed versions (LRC) below word-timed results (YRC).
A YRC line fills in as you sing, following the timing of
each character or word. LRC keeps the whole line highlighted. Both formats keep
the three-second countdown. Saving a YRC version keeps the original LRC file.

## 5. Record yourself

1. Connect your headphones and microphone. Choose the input and output in your system audio settings.
2. Open a prepared song with a Backing track. In **Settings → Recording levels**, set **Vocal effect** to **Clean** to start.
3. Click the round **Record** button. K3 starts the backing track from the beginning and records your microphone.
4. Live microphone monitoring is on by default while recording. Use **Monitor while recording** in Settings or press **M** during a take to change the saved preference.
5. Click **Stop**. K3 saves the recording automatically. The progress panel shows the current step, elapsed time, and the percentage of vocals mixed with the backing track.
6. K3 selects the new **Take** and pauses at 00:00. Press **Space** to listen.

To abandon a recording **before stopping**, press **Shift + Delete** and choose
**Stop and discard**. Recording continues while the dialog is open. Press **Esc**
to keep recording. Discarding removes the temporary audio, skips mixing and leaves
all previous takes intact.

To rehearse without recording, wear headphones, open **Settings → Recording levels** and click **Mic preview**. Adjust **Software monitor** to hear yourself. You can close the panel and play a song. Press **M** in the rehearsal window to start or stop preview. K3 saves no preview audio. Preview ends when you start recording, enter automatic calibration or exit K3.

**Backing track** sets the backing level during recording. Neither headphone level changes the saved mix. If you use hardware direct monitoring, stop preview and turn off **Monitor while recording** in K3.

Before recording, choose **Monitor input** and **Vocal effect** in the same
panel. **Mono / stereo** sends a single input to both ears and preserves the
first pair on devices with two or more channels. If a mic comes through in one
ear, select **Input 1** or **Input 2** to center it. With a mono input all
three options give the same result.
**Clean** bypasses the effects. **Live** filters low rumble, boosts vocal
presence, controls peaks and sibilance, and adds room reverb. If your device
also plays the dry mic signal directly, turn off hardware monitoring to avoid
hearing both signals.

Mic preview, monitoring and the new mix use the same vocal effect. During
preview, **MIC FX** in the rehearsal window also changes this preset.
Turning monitoring off leaves the effect on the new mix. The dry recording
retains all captured channels. The mix centers a single active input automatically.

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

On Windows, K3 tries ASIO for recording when the default input and output
report the same interface name and exactly one installed ASIO driver matches.
Automatic ASIO routing supports one or two inputs and stereo output. With
separate devices, an ambiguous match or a different channel layout, K3 keeps
the Windows default audio path. The same vocal effects work on both paths.
Mic preview uses the Windows defaults.

Check the recording status for the driver in use. On ASIO, the backing and
microphone share one stream. K3 uses the driver's input and output latencies to align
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
Pause playback, take off your headphones and turn off hardware monitoring if enabled.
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

Stop preview and change **TAKE FX** to rebuild only the selected recording's mix.
K3 preserves the original microphone recording and the preset for future takes.
Wait for processing to finish before switching takes or recording again.

### Microphone meters

In the desktop app, start **Mic preview** or a recording. Sing the loudest
line and check **Input peak**. It measures the selected input before effects,
even when monitoring is off during recording. **CLIP** stays lit for about
one second after a full-scale sample. Reduce the input gain on your mic,
interface or system. Lowering the headphone volume cannot repair clipping.

**Gain reduction** shows how much the monitor compressor turns the voice
down. Clean and bypass read 0 dB. A dash means monitoring is off.

**Monitor gap** means the headphone feed skipped audio. **Recording gap**
means the recording lost frames. Check the take before moving on. Warnings
remain until you stop preview or recording. If gaps recur, increase the
audio buffer in your system or driver, for example from 128 to 256 frames.

### Custom vocal effects

Open **Custom FX** in the rehearsal window or under **Settings → Recording levels**.
Put on headphones and click **Mic preview** inside the panel. You can start the
backing track before opening the panel. Adjusting a control activates **Custom**
for preview and future takes. The six built-in presets stay available.

| Control | What to listen for |
|---|---|
| Input gain | Adjust how strongly the voice drives the effects. Keep the mic input itself below clipping. |
| Noise gate | Raise the threshold to soften background noise between phrases. Lower it if quiet syllables disappear. The lowest position turns it off. |
| Warmth | Cut or boost around 220 Hz. |
| Clarity, frequency and Q | Adjust the gain and center frequency of the presence band. Higher Q narrows the band. |
| Compression and de-esser | Tame loud notes and sharp S sounds. Set either to zero to disable it. |
| Reverb and delay | Mix in room reflections and a short repeating echo. |
| Limiter ceiling | Set the maximum sample peak of the processed voice before headphone volume or mix gain. |

Use **Bypass** for a dry comparison and turn it off before recording if you
want effects. **Reset** restores the custom starting values. Enter a name
and click **Save preset** to recall this sound later. Saving under the same
name replaces that preset.

K3 locks the settings when recording starts and stores them in the take.
For a custom take, **Load take settings** recalls that snapshot. Use
**Apply to selected take** to rebuild the selected mix from the dry file.
Older K3 versions without Custom support cannot open projects with custom takes.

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

In **Separate song**, enable the experimental NetEase source. Use **QR login** with the
NetEase phone app, or **Import Chrome login**. Search or open **Liked songs**, select songs,
then click **Queue selected songs**. Only download songs your account is allowed to access.

Scroll over the song list to browse it, or use **Previous** and **Next** or the **Page Up** and **Page Down** keys. Songs stay selected as you browse.

A yellow check means queued; green means the audio has downloaded. **DOWNLOADED** does not
mean separation has finished. Prepared songs appear in the project list. You can continue
adding songs while downloads and separation run. Log in again if the session expires.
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

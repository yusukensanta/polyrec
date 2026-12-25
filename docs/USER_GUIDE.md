English | [日本語](USER_GUIDE.ja.md)

# PolyRec User Guide

Everything you need to install, verify, and use PolyRec. For build-from-source
and contributing, see [CONTRIBUTING.md](../CONTRIBUTING.md) instead.

## Download / Installation

Grab the latest release from the [Releases page](https://github.com/yusukensanta/polyrec/releases/latest) — two options are published for every version:

- **`polyrec-vX.Y.Z-windows-x64-setup.exe`** — a normal installer. Double-click, click through the wizard, get a Start Menu shortcut and an Add/Remove Programs entry. Recommended if you just want to install it like any other app.
- **`polyrec-vX.Y.Z-windows-x64.zip`** — portable, no installer: unzip and run `polyrec.exe` directly. Nothing is installed: the app stays in that folder, and only its settings and logs go to `%APPDATA%\PolyRec`.

Either way, the app checks for newer releases on launch and shows a banner if one's available. Clicking it opens an "Update Now" / "Not Now" confirmation (with a separate link to view release notes without updating) — choosing **Update Now** downloads the release, checks its published `SHA256SUMS.txt` is signed with the maintainer's release key, verifies the download's SHA256 against it and its build provenance, then either swaps the running exe in place (portable) or silently re-launches the installer (installed, triggering the usual UAC prompt). Nothing downloads or installs without that confirmation.

The installer is unsigned (no code-signing certificate), so Windows SmartScreen will show an "Unknown Publisher" warning on first run — click **More info → Run anyway**. See [SECURITY.md](../SECURITY.md) for why, and the verification steps below if you want independent confirmation of what you're running instead of just trusting the warning-click.

### Verifying a download (optional)

Each release includes a `SHA256SUMS.txt`, its signature `SHA256SUMS.txt.minisig`, and a build provenance attestation covering both the installer and the zip, so you don't have to just trust that the file on the release page is what CI actually built.

Signature (requires [minisign](https://jedisct1.github.io/minisign/), e.g. `winget install jedisct1.minisign`) — confirms the checksums are the ones the maintainer signed with the release key, which is never on GitHub, so someone who got into the GitHub account couldn't have made them:

```powershell
minisign -Vm SHA256SUMS.txt -P RWRjDayf52/Qtwseb0oGvRR1EXVtD48nEi6j0j0Pg9POeALygRz7w8RF
# "Signature and comment signature verified", trusted comment "polyrec vX.Y.Z"
```

That's the release key. Should a release ever be signed with the backup key instead, check it with `-P RWQ0RXHEI1lTp5pQZW2Ps4TceBQIxt0u2vPiXVlGWc8bf3GNXQ8o9seZ`. Both are also in the repo's [`keys/`](../keys) folder. Releases before v0.5.161 aren't signed.

Checksum (PowerShell):

```powershell
Get-FileHash polyrec-vX.Y.Z-windows-x64-setup.exe -Algorithm SHA256
# compare the output against the matching line in SHA256SUMS.txt
```

Build provenance (requires the [GitHub CLI](https://cli.github.com/)) — confirms the file was built by this repo's release workflow from the tagged commit, not just that the bytes match a checksum someone could have regenerated alongside a swapped file:

```powershell
gh attestation verify polyrec-vX.Y.Z-windows-x64-setup.exe -R yusukensanta/polyrec
```

Releases are also immutable once published — assets can't be silently replaced after the fact; any change requires deleting and recreating the release entirely.

## Requirements

- Windows 10 2004+ (build 19041+) — required for the Process Loopback Capture API used by "App audio only".
- A GPU with Direct3D 11 support.

## Features

- **Window or entire-screen capture** via Windows.Graphics.Capture — pick any visible window, or a specific display for a whole-screen recording (every connected monitor is listed separately). The selected source's card shows a picture of it, so you can see it's the right one before recording; the picture is taken when you pick the source and again when you come back to PolyRec (a minimized window has none). Recording defaults to the source's own native resolution; "Match display" and "Custom" are opt-in alternatives in **Quality**.
- **Multi-track audio** (**Audio**) — record system loopback (Speakers) and microphone as independent tracks. Loopback is selected by default so the common case is one clean, unambiguous track; check Microphone to add a second. Each checked device gets its own volume slider (0–100%, default 100%) that only affects the recording, not what you actually hear — this selection is remembered across restarts.
- **App audio only** — scope loopback capture to just the selected app's process via the Windows Process Loopback Capture API, instead of the full desktop mix.
- **Per-app audio tracks** (also in **Audio**) — pick individual running apps with sound (Discord, Spotify, a game, etc.) as their own independent audio tracks. Each gets its own volume slider. Independent of App audio only / the video capture source — pick an app's audio here without it needing to be the window you're recording. Multiple processes belonging to the same app (e.g. Electron helper processes) are collapsed to one track, not duplicated. "+ Add app" pins an app (even one that isn't running yet) so it's remembered and auto-selected across launches.
- **Recording border toggle** — Windows draws its own colored border around the captured window/monitor while recording; turn it on or off from the menu bar to match your preference. Windows draws it just outside the window, so on a full-screen game it falls off the screen and shows only on another monitor, if you have one.
- **Pause / resume** without cutting the recording.
- **Global hotkeys** — start/stop, pause, toggle the on-screen overlay, and save a Highlight clip from anywhere, rebindable from the in-app **Hotkeys** popup (F9 / F8 / F7 / F10 by default). Pressing start/stop while some other window has focus records *that* window, not whatever's selected in the list. The short message that confirms a hotkey (and the overlay, if on) shows on the monitor you're using, except over a game in exclusive full-screen: a window over one knocks it out of full-screen, so there it shows on another monitor, or not at all with only one.
- **Windows that change** — a game that closes its window and opens a new one (switching display mode or renderer, or restarting within two minutes) keeps being recorded: PolyRec picks up the app's new window. Only a window opened after the recording started can take over, so closing one browser window never moves the recording onto another you already had open. A window resized partway is recorded at its new size, scaled to fit the recording with black bars where the shapes differ, instead of cut off or padded.
- **Markers** — choose a key for **Add marker** in the **Hotkeys** popup (none by default, since a bound key no longer reaches other apps) and press it mid-recording to mark the moment. Each marker becomes a chapter of the saved MP4, so VLC, mpv and MPC-HC can jump straight to it. Markers are kept even if PolyRec or Windows crashes before Stop. Up to 255 per recording.
- **Tray icon** — PolyRec puts an icon in the notification area. Click it to bring the window up; right-click it to hide or show the window, start recording the source selected in the list (or stop the recording), or quit. A hidden window stays out of the taskbar while the hotkeys keep working. Starting PolyRec again while it's running brings the running one up. Closing the window quits PolyRec — or, with **Close: To tray** set in the menu bar, hides it in the tray instead, so the hotkeys keep working.
- **Recording checks** — under the output folder, PolyRec shows the free space on the recording drive and about how long that lasts at the current quality (worked out from the bitrate before recording, from how fast the file grows while recording). It turns amber below 10 minutes, and while recording says so on screen once. Ten seconds into a recording, it also says on screen if a microphone has given no sound at all — usually a muted mic.
- **Auto-delete** — off by default. The **Auto-delete** button under the output folder sets a limit: a share of the drive recordings may take, or a number of recordings to keep. Past it, the oldest are deleted **permanently** (not to the Recycle Bin) when PolyRec starts and after each recording. Before a limit takes effect, PolyRec says how many recordings it deletes right away and asks. Only recordings directly in the `polyrec` folder that still have the name PolyRec gave them count and are deleted (with a custom name, the one set now): rename or move one to keep it. The newest recording, Highlight clips, exports in their own folder and files in use stay. Changing the output folder turns auto-delete off.
- **Nearly full drive** — once 90% of the recording drive is used, the free-space line turns amber and shows the percentage, and a notice says so. This only warns: it never deletes anything.
- **Recording dot** — while recording, a red dot (amber while paused) sits on PolyRec's tray icon and on its taskbar button, so you can tell it's recording while a game has the screen. Windows shows the taskbar dot only with **Settings → Personalization → Taskbar → Taskbar behaviors → Show badges on taskbar apps** turned on. Windows 11 also tucks new tray icons behind the **^**; to keep PolyRec's in view, turn it on under **Other system tray icons** on the same page.
- **Highlight** — an optional rolling background buffer (30–300s, configurable) that keeps recording even when you're not; hit the save-highlight hotkey to export the last N seconds without having started a manual recording.
- **Quality settings** (**Quality**) — FPS (30, 60, 120, 144 or 240; a display that refreshes slower records at the highest standard rate it can deliver, such as 144 on a 165 Hz monitor, and every file runs at one constant frame rate), codec (H265 with automatic fallback to H264 if your machine lacks an HEVC encoder, or H264 directly), resolution mode, bitrate (auto-calculated from resolution×fps, or a manual Mbps override), and encoder mode (hardware GPU encoder by default, or software to free up the GPU). With the hardware encoder, the experimental **Keep frames on the GPU** checkbox hands each frame to the encoder without copying it through system memory, which cuts PolyRec's CPU use while recording by about three quarters; leave it off if a recording ever looks wrong, and it falls back on its own where the encoder doesn't support it.
- **Export** — remux the recording with only the audio tracks you want, no re-encoding. A bar shows how far it has got, and **Cancel** stops it without leaving a partial file. An export to a drive without room for it (about the recording's size, plus 500 MB spare) is refused before it starts.
- **Update check** — compares your version against the latest GitHub release on launch and offers an in-app self-update, installed only when signed with the release key.
- **English / 日本語** — UI language toggle, persisted in config.
- **Keyboard** — Tab moves between PolyRec's controls, Space or Enter presses the one in focus, and Esc closes a pop-up. Once you move with the keyboard, a ring shows where focus is, as in Windows' own apps; a click hides it again.
- **Theme** — PolyRec follows Windows' light or dark mode (**Settings → Personalization → Colors**) in its own indigo palette — indigo for what's selected and what you can press, red for recording — and switches to Windows' own colours under a high-contrast theme. With **Animation effects** off (**Settings → Accessibility → Visual effects**), nothing in it animates. The recording overlay stays dark in every theme, since it sits over games.
- **Text size** — PolyRec's text follows Windows' **Settings → Accessibility → Text size**, as Windows' own apps do, and changes as soon as that setting does. The window also opens at the size (and maximized or not) it was left at.

## Usage

1. Pick a capture source from the list on the left.
2. In **Audio**, choose which audio tracks to include (Speakers / Microphone / running apps), and optionally check **App audio only** to isolate the selected app's sound.
3. Adjust **Quality** or **Hotkeys** if you want something other than the defaults.
4. Press **REC** (or the start/stop hotkey) to start, pause hotkey to pause/resume, start/stop hotkey again to stop.
5. On stop, export lets you pick which audio tracks to keep in the final file.

Recordings are saved to `<output folder>/polyrec/<app name>_<finish time>.mp4` — the output folder defaults to your Videos folder and is configurable from the app.

## If PolyRec closes on its own

If the graphics driver is updated or reset while PolyRec is running (Windows Update installs graphics drivers on its own; a game that crashes the GPU resets it), or PolyRec runs into an unexpected error, it closes and starts again by itself, minimized so it doesn't pull you out of a game. A recording that was running is stopped and saved first. The restarted PolyRec says what happened at the top of its window. If it has to close again within a minute of restarting, it stays closed instead of trying over and over.

What went wrong is written to `crash.log`, next to the settings in `%APPDATA%\PolyRec`; what PolyRec does as it runs goes to `polyrec.log`, beside it. Include both if you report a problem. They name the apps and files recorded (window titles aren't logged, and paths in your own folder show as `%USERPROFILE%` instead of your user name), so look them over first.

## Building from source

See [CONTRIBUTING.md](../CONTRIBUTING.md) for prerequisites, build/test commands, and project structure.

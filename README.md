# GateWatch

Lightweight Windows background motion detector that pops up a borderless, non-focusable, click-through live video window when localized motion occurs in your configured 4-point zones.

## Features

- **Zero-jump instant LOD popup viewer:** Native Win32 (`CreateWindowExW`) overlay spawns in ~5–15 ms at your exact saved monitor, coordinates, and zoom (`WS_EX_NOACTIVATE` + optional `WS_EX_TRANSPARENT` click-through)—immediately displaying the live sub-stream frame and seamlessly upgrading to cropped full-resolution main stream.
- **No external video player required:** Uses only `ffmpeg.exe` (`ffprobe.exe` alongside it), auto-discovered from `PATH` or configured in `config.toml`. Zero video/image files are ever written to disk.
- **Multiple input modes:**
  - **RTSP Camera:** Monitors sub-stream in background, opens full-resolution main stream on trigger, and auto-reconnects with Windows tray alerts on outages.
  - **Webcam:** Pick any installed camera device for live desk testing.
  - **Video File:** Loop any local `.mp4` / `.mov` / `.mkv` recording for offline testing.
- **Live Zone Editor (Blender-style viewport):**
  - Streams live video directly into the editor (no static snapshot PNGs).
  - Scroll or `Ctrl` + Middle-drag to zoom, Middle-drag to pan, `F` to fit.
  - Tap 4 corners (6px pen-safe deadzone), `Backspace` to undo pin, `Esc` to cancel, drag pins to reshape, or drag inside a zone to move.
- **Interactive Popup Placement & Zoom:** `Place / Resize Popup...` opens a live preview window you can drag/resize across any monitor and zoom/pan inside (same Blender-style controls).
- **Persistence & Global Scene Guard:** Filters isolated 1-frame noise and compares target zones against the rest of the frame to suppress camera shake, palm covering, headlights, and lightning.
- **High-contrast Windows 11 dark UI:** Clean settings-only window with synced `[-]`/`[+]` UI Scale buttons and single-instance lock.

## Setup

1. Ensure `ffmpeg.exe` (and `ffprobe.exe`) is available on `PATH` or set its path under **Tool Paths**.
2. Run `gatewatch.exe`. On first run, it starts in the system tray and opens **Settings** automatically.
3. Choose your **Input Source**, click **Draw / Edit Zones...** to place your 4-point zones on live video, click **Place / Resize Popup...** to position & zoom the popup window, and click **Save & Close**.
4. Right-click the system tray icon anytime to reopen **Configure**, test the popup, pause monitoring, or toggle **Start with Windows**.

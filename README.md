# GateWatch

Lightweight Windows background motion detector that pops up a borderless, non-focusable, click-through live video window when localized motion occurs in your configured 4-point zones.

## Features

- **Zero-jump instant LOD popup viewer:** Native Win32 (`CreateWindowExW`) overlay spawns in ~5–15 ms at your exact saved monitor & coordinates with `WS_EX_NOACTIVATE` + optional `WS_EX_TRANSPARENT` click-through—immediately displaying the live sub-stream frame and seamlessly upgrading to cropped full-resolution main stream.
- **No external video player required:** Uses only `ffmpeg.exe` (`ffprobe.exe` alongside it), auto-discovered from `PATH` or configured in `config.toml`.
- **Multiple input modes:**
  - **RTSP Camera:** Monitors sub-stream in background, opens full-resolution main stream on trigger, and auto-reconnects with Windows tray alerts on outages.
  - **Webcam:** Pick any installed camera or virtual camera device for live desk testing.
  - **Video File:** Loop any local `.mp4` / `.mov` / `.mkv` recording for offline testing.
- **4-point quadrilateral detection zones:** Tap 4 corners (with a 6px pen-safe tap deadzone), drag corner pins to reshape (auto-sorted to avoid twisted bowties), or drag inside a zone to move.
- **Rain & lightning filtering:**
  - 4-neighbor spatial support + consecutive-frame persistence ignores 1-frame rain streaks & compression shimmer.
  - Samples pixels outside all zones to detect global flashes (lightning, headlights, IR switches) and suppress false triggers.
- **High-contrast Windows 11 dark UI:** Separate cards for Zones, Popup/Crop, Input Source, Detection Tuning, Tool Paths, and System, with `[-]`/`[+]` UI Scale buttons.

## Setup

1. Ensure `ffmpeg.exe` (and `ffprobe.exe`) is available on `PATH` or set its path under **Tool Paths**.
2. Run `gatewatch.exe`. On first run, it starts in the system tray and opens **Visual Picker & Settings** automatically.
3. Choose your **Input Source**, click **Grab Live Frame**, tap 4 corners for each red detection zone (and optionally drag a cyan **Popup Crop** box), click **Place / Resize Popup...** to position the preview window on any monitor, and click **Save & Close**.
4. Right-click the system tray icon anytime to reopen **Configure**, test the popup, pause monitoring, or toggle **Start with Windows**.

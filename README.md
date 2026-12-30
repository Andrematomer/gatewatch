# GateWatch

Lightweight Windows background RTSP motion detector that pops up a borderless, non-focusable, click-through live video window when localized motion occurs in your configured 4-point zones.

## Features

- **Single stable TCP RTSP stream:** Uses one persistent TCP stream with shared RAM memory (`Local\GateWatchLiveYuv`)—zero UDP macroblock glitches, zero extra camera connections, and instant previews everywhere.
- **Borderless, zero-jump Win32 popup:** Spawns at your saved monitor-relative ratio (`4K ↔ 1080p` safe) with optional alpha fade-in/fade-out, `WS_EX_NOACTIVATE`, and `WS_EX_TRANSPARENT` click-through.
- **Borderless interactive Placement & Free Rotation:**
  - Drag anywhere inside to move the window, drag edges/corners to resize
  - Middle-drag to move the video (exact cursor lock at any zoom/rotation)
  - `Ctrl` + cursor up/down (or scroll wheel) to zoom
  - Right-drag (mouse or pen) for free unsnapped rotation
  - `F` to reset all transforms
- **Live `Zones` tab (Blender-style navigation):** Tap 4 corners (6px pen-safe deadzone), click a zone to select/edit pins (yellow highlight), `Backspace` to undo pin, `Esc` to cancel, `Del` to delete selected zone.
- **`Debug` tab:** Optional trigger screenshot capture (off by default) with burned-in metadata banner and zone overlays.
- **Built-in `FFmpeg` tab:** Auto-detects `ffmpeg.exe` on `PATH` or downloads it via `winget`.

## Setup

1. Ensure `ffmpeg.exe` (and `ffprobe.exe`) is available on `PATH` or install it from the **FFmpeg** tab.
2. Run `gatewatch.exe`. On first run, it starts in the system tray and opens Settings automatically.
3. Paste your RTSP URL in **Input**, draw your 4-point zones in **Zones**, position/zoom/rotate in **Popup → Place / Resize Popup**, and click **Save & Close**.

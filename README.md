# GateWatch

Lightweight Windows background RTSP zone motion detector that pops up a borderless, non-focusable, click-through `mpv` live feed when localized motion occurs in your configured zones.

## Features

- **Multiple input modes:**
  - **RTSP Camera:** Monitors sub-stream in background, opens full-resolution main stream on trigger, and auto-reconnects with Windows tray alerts on outages.
  - **Webcam / OBS Virtual Camera:** Pick any DirectShow video device (e.g. physical webcam or `OBS Virtual Camera`) for live desk testing.
  - **Video File:** Loop any local `.mp4` / `.mov` / `.mkv` recording for offline testing without needing a camera or OBS.
- **Multi-zone unnamed targets:** Draw as many zones as you need (e.g. doorbell button, gate padlock) without naming them.
- **Rain & lightning filtering:**
  - Requires 4-neighbor spatial support + consecutive frame persistence to ignore 1-frame rain streaks & compression shimmer.
  - Samples pixels outside all zones to detect global flashes (lightning, car headlights, IR switches) and suppress false triggers.
- **Clean floating `mpv` popup:**
  - Borderless, no title bar, no OSC/OSD (`--no-border --no-title-bar --no-osc --osd-level=0`).
  - Hardware-decoded (`--hwdec=auto`) with optional GPU crop (`--video-crop`) onto just your door/gate area.
  - Non-focusable (`WS_EX_NOACTIVATE`) and optionally mouse click-through (`WS_EX_TRANSPARENT | WS_EX_LAYERED`).
- **Visual Zone Picker & Interactive Window Placement:**
  - Drag-draw detection zones and popup crop box directly onto a live camera snapshot.
  - Drag & resize a live `mpv` window on any monitor to save exact coordinates, size, and zoom.
- **Nothing hardcoded:** All tool paths (`ffmpeg`, `mpv`), RTSP URLs, durations, sensitivity, and geometry live in `config.toml` (gitignored so credentials stay private).

## Setup

1. Ensure `ffmpeg.exe` (with `ffprobe.exe`) and `mpv.exe` are installed (or specify their paths in `config.toml` / Settings).
2. Run `gatewatch.exe`. On first run, it opens the **Visual Zone Picker & Settings** window automatically.
3. Enter your RTSP sub-stream and main-stream URLs, click **Grab Live Frame**, draw your red detection zones (and optional cyan crop box), click **Place / Resize Popup...** to position `mpv` on your desired monitor, and click **Save & Close**.
4. Right-click the system tray icon anytime to reopen the Visual Picker, test the popup, pause monitoring, or toggle **Start with Windows**.

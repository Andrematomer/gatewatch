use crate::config::{Config, NormPoint, NormRect, QuadZone, SourceMode};
use crate::detector::{capture_snapshot_png, list_dshow_video_devices, probe_source_resolution};
use crate::startup;
use crate::viewer::{set_external_webcam_yield, ViewerPlacementSession, ViewerPopup};
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const DRAG_DEADZONE_PX: f32 = 6.0;
const PIN_HIT_RADIUS_PX: f32 = 13.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawTool {
    DetectionZone,
    PopupCrop,
}

#[derive(Debug, Clone)]
enum ActiveEdit {
    None,
    Pin {
        zone_idx: usize,
        pin_idx: usize,
    },
    QuadMove {
        zone_idx: usize,
        start_norm: NormPoint,
        orig_points: [NormPoint; 4],
    },
    CropNew {
        anchor: NormPoint,
    },
    CropCorner {
        anchor: NormPoint,
    },
    CropMove {
        start_norm: NormPoint,
        orig_crop: NormRect,
    },
}

struct SnapshotMsg {
    res: Result<(u32, u32, Vec<u8>), String>,
}

fn load_window_icon() -> Option<Arc<egui::IconData>> {
    let bytes = include_bytes!("../assets/icon_64.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(Arc::new(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    }))
}

fn apply_win11_theme(ctx: &egui::Context, ui_scale: f32) {
    ctx.set_zoom_factor(ui_scale.clamp(0.75, 2.25));

    let mut style = (*ctx.style()).clone();
    let mut v = egui::Visuals::dark();
    v.window_fill = egui::Color32::from_rgb(24, 24, 24);
    v.panel_fill = egui::Color32::from_rgb(25, 25, 25);
    v.faint_bg_color = egui::Color32::from_rgb(34, 34, 38);
    v.extreme_bg_color = egui::Color32::from_rgb(15, 15, 18);

    v.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(36, 36, 40);
    v.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(58, 58, 64));
    v.widgets.noninteractive.fg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(235, 237, 242));

    v.widgets.inactive.bg_fill = egui::Color32::from_rgb(48, 49, 55);
    v.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(72, 74, 82));
    v.widgets.inactive.fg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(243, 244, 246));

    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(64, 67, 76);
    v.widgets.hovered.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(110, 145, 235));
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);

    v.widgets.active.bg_fill = egui::Color32::from_rgb(37, 99, 235);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);

    v.selection.bg_fill = egui::Color32::from_rgb(37, 99, 235);
    v.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);

    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(10.0, 6.0);
    style.spacing.interact_size.y = 28.0;

    style
        .text_styles
        .insert(egui::TextStyle::Heading, egui::FontId::proportional(18.0));
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(14.5));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, egui::FontId::monospace(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(13.0));

    ctx.set_style(style);
}

fn win11_card(ui: &mut egui::Ui, title: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(egui::Color32::from_rgb(35, 35, 39))
        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(58, 59, 66)))
        .rounding(8.0)
        .inner_margin(egui::Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(title)
                    .size(16.0)
                    .strong()
                    .color(egui::Color32::WHITE),
            );
            ui.add_space(4.0);
            add_contents(ui);
        });
    ui.add_space(6.0);
}

pub fn run_picker() -> Result<(), String> {
    let (mut cfg, cfg_path) = Config::load_or_create_default();
    let start_with_windows = startup::is_enabled();

    if cfg.paths.ffmpeg_path.trim().is_empty() {
        if let Some(p) = cfg.resolve_ffmpeg() {
            cfg.paths.ffmpeg_path = p;
        }
    }

    let webcam_devices = cfg
        .resolve_ffmpeg()
        .map(|ff| list_dshow_video_devices(&ff))
        .unwrap_or_default();

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1360.0, 840.0])
        .with_min_inner_size([960.0, 620.0])
        .with_title("GateWatch — Visual Zone Picker & Settings");
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "GateWatch",
        options,
        Box::new(move |cc| {
            apply_win11_theme(&cc.egui_ctx, cfg.ui.scale);
            let mut app = PickerApp {
                cfg,
                cfg_path,
                start_with_windows,
                webcam_devices,
                draw_tool: DrawTool::DetectionZone,
                snapshot_tex: None,
                snapshot_rx: None,
                grabbing: false,
                pending_points: Vec::new(),
                press_screen_pos: None,
                drag_exceeded_deadzone: false,
                active_edit: ActiveEdit::None,
                placement: None,
                test_popup: None,
                test_popup_webcam_yield: false,
                status_msg: "Ready. Grab a live frame, then tap 4 corners to place a zone.".into(),
            };
            app.trigger_snapshot(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| format!("GUI error: {e}"))
}

struct PickerApp {
    cfg: Config,
    cfg_path: PathBuf,
    start_with_windows: bool,
    webcam_devices: Vec<String>,
    draw_tool: DrawTool,
    snapshot_tex: Option<egui::TextureHandle>,
    snapshot_rx: Option<Receiver<SnapshotMsg>>,
    grabbing: bool,
    pending_points: Vec<NormPoint>,
    press_screen_pos: Option<egui::Pos2>,
    drag_exceeded_deadzone: bool,
    active_edit: ActiveEdit,
    placement: Option<ViewerPlacementSession>,
    test_popup: Option<ViewerPopup>,
    test_popup_webcam_yield: bool,
    status_msg: String,
}

impl PickerApp {
    fn trigger_snapshot(&mut self, ctx: &egui::Context) {
        if self.grabbing {
            return;
        }
        let Some(ffmpeg) = self.cfg.resolve_ffmpeg() else {
            self.status_msg = "Cannot grab frame: ffmpeg.exe path is not set or not found.".into();
            return;
        };
        if !self.cfg.stream.is_popup_configured() && !self.cfg.stream.is_watcher_configured() {
            self.status_msg = "Configure an Input Source first, then click Grab Live Frame.".into();
            return;
        }

        self.grabbing = true;
        self.status_msg = "Grabbing frame from active source...".into();
        let (tx, rx) = mpsc::channel();
        self.snapshot_rx = Some(rx);
        let ctx_clone = ctx.clone();
        let cfg_clone = self.cfg.clone();

        thread::spawn(move || {
            let yield_needed = cfg_clone.stream.mode == SourceMode::Webcam;
            if yield_needed {
                set_external_webcam_yield(true);
                thread::sleep(Duration::from_millis(240));
            }
            let tmp_png = std::env::temp_dir().join("gatewatch-snapshot.png");
            let res = capture_snapshot_png(&ffmpeg, &cfg_clone, &tmp_png).and_then(|_| {
                let img = image::open(&tmp_png)
                    .map_err(|e| format!("Open snapshot failed: {e}"))?
                    .to_rgba8();
                let (w, h) = img.dimensions();
                Ok((w, h, img.into_raw()))
            });
            if yield_needed {
                set_external_webcam_yield(false);
            }
            let _ = tx.send(SnapshotMsg { res });
            ctx_clone.request_repaint();
        });
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.snapshot_rx {
            if let Ok(msg) = rx.try_recv() {
                self.grabbing = false;
                self.snapshot_rx = None;
                match msg.res {
                    Ok((w, h, rgba)) => {
                        let color_img =
                            egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                        self.snapshot_tex = Some(ctx.load_texture(
                            "camera_snapshot",
                            color_img,
                            egui::TextureOptions::LINEAR,
                        ));
                        if self.cfg.stream.is_popup_configured()
                            && self.cfg.stream.main_resolution.is_none()
                        {
                            self.cfg.stream.main_resolution = Some([w, h]);
                        }
                        self.status_msg = format!("Snapshot loaded ({w}x{h}).");
                    }
                    Err(e) => {
                        self.status_msg = e;
                    }
                }
            }
        }

        if let Some(ref p) = self.placement {
            if !p.is_alive() {
                self.placement = None;
                self.status_msg = "Placement window closed without saving.".into();
            }
        }

        if let Some(tp) = self.test_popup.take() {
            if tp.is_expired() || !tp.is_alive() {
                tp.close();
                if self.test_popup_webcam_yield {
                    set_external_webcam_yield(false);
                    self.test_popup_webcam_yield = false;
                }
                self.status_msg = "Test popup finished.".into();
            } else {
                self.test_popup = Some(tp);
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
            }
        }
    }

    fn save_config(&mut self) {
        if self.cfg.stream.is_popup_configured() {
            if let Some(ffprobe) = self.cfg.resolve_ffprobe() {
                if let Ok((w, h)) = probe_source_resolution(&ffprobe, &self.cfg, true) {
                    self.cfg.stream.main_resolution = Some([w, h]);
                }
            }
        }
        if let Err(e) = startup::set_enabled(self.start_with_windows) {
            self.status_msg = format!("Startup registry warning: {e}");
        }
        match self.cfg.save_to(&self.cfg_path) {
            Ok(()) => {
                self.status_msg = format!("Saved config to {}", self.cfg_path.display());
            }
            Err(e) => {
                self.status_msg = e;
            }
        }
    }
}

impl Drop for PickerApp {
    fn drop(&mut self) {
        if let Some(p) = self.placement.take() {
            p.cancel();
        }
        if let Some(tp) = self.test_popup.take() {
            tp.close();
        }
        if self.test_popup_webcam_yield {
            set_external_webcam_yield(false);
        }
    }
}

impl eframe::App for PickerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);

        let accent_btn = |text: &str| {
            egui::Button::new(egui::RichText::new(text).color(egui::Color32::WHITE).strong())
                .fill(egui::Color32::from_rgb(37, 99, 235))
        };

        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(20, 20, 23))
                    .inner_margin(egui::Margin::symmetric(14.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("GateWatch")
                            .size(20.0)
                            .strong()
                            .color(egui::Color32::WHITE),
                    );
                    ui.separator();

                    if ui
                        .add_enabled(!self.grabbing, accent_btn("Grab Live Frame"))
                        .clicked()
                    {
                        self.trigger_snapshot(ctx);
                    }
                    ui.separator();

                    ui.label(egui::RichText::new("Tool:").color(egui::Color32::from_rgb(200, 204, 214)));
                    ui.radio_value(
                        &mut self.draw_tool,
                        DrawTool::DetectionZone,
                        "Detection Zone (4-Point Red)",
                    );
                    ui.radio_value(
                        &mut self.draw_tool,
                        DrawTool::PopupCrop,
                        "Popup Crop (Cyan)",
                    );

                    ui.separator();
                    ui.label(egui::RichText::new("UI Scale:").color(egui::Color32::from_rgb(200, 204, 214)));
                    if ui.button(" - ").clicked() {
                        self.cfg.ui.scale = (self.cfg.ui.scale - 0.10).clamp(0.75, 2.25);
                        ctx.set_zoom_factor(self.cfg.ui.scale);
                    }
                    ui.label(
                        egui::RichText::new(format!("{:.0}%", self.cfg.ui.scale * 100.0))
                            .strong()
                            .color(egui::Color32::WHITE),
                    );
                    if ui.button(" + ").clicked() {
                        self.cfg.ui.scale = (self.cfg.ui.scale + 0.10).clamp(0.75, 2.25);
                        ctx.set_zoom_factor(self.cfg.ui.scale);
                    }

                    ui.separator();
                    ui.label(
                        egui::RichText::new(&self.status_msg)
                            .color(egui::Color32::from_rgb(165, 214, 255)),
                    );
                });
            });

        egui::SidePanel::right("settings_panel")
            .min_width(420.0)
            .max_width(490.0)
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(25, 25, 28))
                    .inner_margin(egui::Margin::same(12.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    win11_card(ui, "Detection Zones (4-Point Quadrilateral)", |ui| {
                        if !self.pending_points.is_empty() {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Placing corner {}/4 — tap image",
                                        self.pending_points.len() + 1
                                    ))
                                    .color(egui::Color32::from_rgb(252, 165, 165))
                                    .strong(),
                                );
                                if ui.button("Undo Pin").clicked() {
                                    self.pending_points.pop();
                                }
                                if ui.button("Cancel").clicked() {
                                    self.pending_points.clear();
                                }
                            });
                        } else {
                            ui.label(
                                egui::RichText::new(
                                    "Tap 4 corners to add a zone. Drag pins to reshape, or drag inside a zone to move.",
                                )
                                .small()
                                .color(egui::Color32::from_rgb(185, 190, 200)),
                            );
                        }

                        if self.cfg.detection.zones.is_empty() {
                            ui.label("No zones configured yet.");
                        } else {
                            let mut remove_idx = None;
                            for (i, z) in self.cfg.detection.zones.iter().enumerate() {
                                let bb = z.bounding_box();
                                ui.horizontal(|ui| {
                                    ui.label(format!(
                                        "Zone #{}: {:.0}%, {:.0}% ({}x{}%)",
                                        i + 1,
                                        bb.x * 100.0,
                                        bb.y * 100.0,
                                        (bb.w * 100.0).round(),
                                        (bb.h * 100.0).round()
                                    ));
                                    if ui.button("Delete").clicked() {
                                        remove_idx = Some(i);
                                    }
                                });
                            }
                            if let Some(idx) = remove_idx {
                                self.cfg.detection.zones.remove(idx);
                            }
                            if ui.button("Clear All Zones").clicked() {
                                self.cfg.detection.zones.clear();
                                self.pending_points.clear();
                            }
                        }
                    });

                    win11_card(ui, "Popup Window & Crop", |ui| {
                        if let Some(crop) = self.cfg.popup.popup_crop {
                            let desc = if let Some([mw, mh]) = self.cfg.stream.main_resolution {
                                let (px, py, pw, ph) = crop.to_pixel_rect(mw, mh);
                                format!("Crop: {pw}x{ph}+{px}+{py}")
                            } else {
                                format!(
                                    "Crop: ({:.0}%, {:.0}%) {:.0}%x{:.0}%",
                                    crop.x * 100.0,
                                    crop.y * 100.0,
                                    crop.w * 100.0,
                                    crop.h * 100.0
                                )
                            };
                            ui.horizontal(|ui| {
                                ui.label(desc);
                                if ui.button("Clear Crop").clicked() {
                                    self.cfg.popup.popup_crop = None;
                                }
                            });
                        } else {
                            ui.label("Popup Crop: Full frame (switch to Cyan tool to drag crop)");
                        }

                        if let Some(g) = self.cfg.popup.geometry {
                            ui.label(format!(
                                "Saved Window: {}x{} at ({}, {})",
                                g.width, g.height, g.x, g.y
                            ));
                        } else {
                            ui.label("Saved Window: Default 640x360 at (40, 40)");
                        }

                        if self.placement.is_none() {
                            ui.horizontal(|ui| {
                                if ui.button("Place / Resize Popup...").clicked() {
                                    match ViewerPlacementSession::start(&self.cfg) {
                                        Ok(sess) => {
                                            self.placement = Some(sess);
                                            self.status_msg = "Drag & resize the preview window, then click Save Placement.".into();
                                        }
                                        Err(e) => self.status_msg = e,
                                    }
                                }
                                if self.test_popup.is_none() {
                                    if ui.button("Test Popup").clicked() {
                                        let use_yield = self.cfg.stream.mode == SourceMode::Webcam;
                                        if use_yield {
                                            set_external_webcam_yield(true);
                                            thread::sleep(std::time::Duration::from_millis(240));
                                        }
                                        match ViewerPopup::spawn(
                                            &self.cfg,
                                            None,
                                            Some(self.cfg.popup.duration_seconds.max(3)),
                                        ) {
                                            Ok(p) => {
                                                self.test_popup = Some(p);
                                                self.test_popup_webcam_yield = use_yield;
                                                self.status_msg = "Test popup active.".into();
                                            }
                                            Err(e) => {
                                                if use_yield {
                                                    set_external_webcam_yield(false);
                                                }
                                                self.status_msg = e;
                                            }
                                        }
                                    }
                                } else if ui.button("Close Test Popup").clicked() {
                                    if let Some(tp) = self.test_popup.take() {
                                        tp.close();
                                        if self.test_popup_webcam_yield {
                                            set_external_webcam_yield(false);
                                            self.test_popup_webcam_yield = false;
                                        }
                                    }
                                }
                            });
                        } else {
                            ui.horizontal(|ui| {
                                if ui.add(accent_btn("Save Placement")).clicked() {
                                    if let Some(sess) = self.placement.take() {
                                        match sess.capture_and_close() {
                                            Ok(geom) => {
                                                self.cfg.popup.geometry = Some(geom);
                                                self.status_msg = format!(
                                                    "Saved placement {}x{} @ ({}, {}).",
                                                    geom.width, geom.height, geom.x, geom.y
                                                );
                                            }
                                            Err(e) => self.status_msg = e,
                                        }
                                    }
                                }
                                if ui.button("Cancel Placement").clicked() {
                                    if let Some(sess) = self.placement.take() {
                                        sess.cancel();
                                        self.status_msg = "Placement canceled.".into();
                                    }
                                }
                            });
                        }

                        ui.horizontal(|ui| {
                            ui.label("Auto-close (sec):");
                            ui.add(
                                egui::DragValue::new(&mut self.cfg.popup.duration_seconds)
                                    .range(1..=300),
                            );
                            ui.add_space(12.0);
                            ui.label("Cooldown (sec):");
                            ui.add(
                                egui::DragValue::new(&mut self.cfg.popup.cooldown_seconds)
                                    .range(0..=60),
                            );
                        });
                        ui.checkbox(
                            &mut self.cfg.popup.extend_on_motion,
                            "Extend timer while motion continues",
                        );
                        ui.checkbox(
                            &mut self.cfg.popup.click_through,
                            "Click-through & non-focusable popup",
                        );
                    });

                    win11_card(ui, "Input Source", |ui| {
                        let prev_mode = self.cfg.stream.mode;
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.cfg.stream.mode, SourceMode::Rtsp, "RTSP Camera");
                            ui.radio_value(&mut self.cfg.stream.mode, SourceMode::Webcam, "Webcam");
                            ui.radio_value(&mut self.cfg.stream.mode, SourceMode::VideoFile, "Video File");
                        });
                        if self.cfg.stream.mode != prev_mode {
                            self.cfg.stream.main_resolution = None;
                        }

                        match self.cfg.stream.mode {
                            SourceMode::Rtsp => {
                                ui.label("RTSP Sub-Stream URL (background):");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.cfg.stream.rtsp_sub_url)
                                        .desired_width(f32::INFINITY),
                                );
                                ui.label("RTSP Main-Stream URL (popup):");
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut self.cfg.stream.rtsp_main_url)
                                            .desired_width(f32::INFINITY),
                                    )
                                    .changed()
                                {
                                    self.cfg.stream.main_resolution = None;
                                }
                                ui.horizontal(|ui| {
                                    ui.label("Timeout (sec):");
                                    ui.add(
                                        egui::DragValue::new(&mut self.cfg.stream.stream_timeout_seconds)
                                            .range(3..=60),
                                    );
                                    ui.add_space(8.0);
                                    ui.label("Notify after fails:");
                                    ui.add(
                                        egui::DragValue::new(&mut self.cfg.stream.reconnect_notify_after)
                                            .range(1..=20),
                                    );
                                });
                            }
                            SourceMode::Webcam => {
                                ui.horizontal(|ui| {
                                    ui.label("Video Device:");
                                    if ui.button("Refresh Devices").clicked() {
                                        if let Some(ff) = self.cfg.resolve_ffmpeg() {
                                            self.webcam_devices = list_dshow_video_devices(&ff);
                                        }
                                    }
                                });
                                let selected_label = if self.cfg.stream.webcam_device.trim().is_empty() {
                                    "Select a camera device...".to_string()
                                } else {
                                    self.cfg.stream.webcam_device.clone()
                                };
                                egui::ComboBox::from_id_salt("webcam_combo")
                                    .width(ui.available_width())
                                    .selected_text(selected_label)
                                    .show_ui(ui, |ui| {
                                        for dev in &self.webcam_devices {
                                            if ui
                                                .selectable_value(
                                                    &mut self.cfg.stream.webcam_device,
                                                    dev.clone(),
                                                    dev,
                                                )
                                                .changed()
                                            {
                                                self.cfg.stream.main_resolution = None;
                                            }
                                        }
                                    });
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut self.cfg.stream.webcam_device)
                                            .desired_width(f32::INFINITY),
                                    )
                                    .changed()
                                {
                                    self.cfg.stream.main_resolution = None;
                                }
                            }
                            SourceMode::VideoFile => {
                                ui.label("Video File Path (loops for testing):");
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut self.cfg.stream.video_file_path)
                                            .desired_width(f32::INFINITY),
                                    )
                                    .changed()
                                {
                                    self.cfg.stream.main_resolution = None;
                                }
                            }
                        }
                    });

                    win11_card(ui, "Detection Tuning", |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Check FPS:");
                            ui.add(
                                egui::DragValue::new(&mut self.cfg.detection.check_fps).range(1..=30),
                            );
                            ui.add_space(12.0);
                            ui.label("Rain Filter (hits):");
                            ui.add(
                                egui::DragValue::new(&mut self.cfg.detection.min_consecutive_hits)
                                    .range(1..=10),
                            );
                        });
                        ui.add(
                            egui::Slider::new(&mut self.cfg.detection.pixel_diff_threshold, 5..=80)
                                .text("Pixel Diff Threshold"),
                        );
                        let mut pct = self.cfg.detection.min_changed_ratio * 100.0;
                        if ui
                            .add(egui::Slider::new(&mut pct, 0.5..=50.0).text("Min Zone Change %"))
                            .changed()
                        {
                            self.cfg.detection.min_changed_ratio = pct / 100.0;
                        }
                        let mut flash_pct = self.cfg.detection.global_flash_threshold * 100.0;
                        if ui
                            .add(
                                egui::Slider::new(&mut flash_pct, 5.0..=90.0)
                                    .text("Lightning / Light Guard %"),
                            )
                            .changed()
                        {
                            self.cfg.detection.global_flash_threshold = flash_pct / 100.0;
                        }
                    });

                    win11_card(ui, "Tool Paths", |ui| {
                        ui.label("ffmpeg.exe path (auto-detected from PATH if blank):");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.cfg.paths.ffmpeg_path)
                                .desired_width(f32::INFINITY),
                        );
                    });

                    win11_card(ui, "System", |ui| {
                        ui.checkbox(&mut self.start_with_windows, "Start GateWatch with Windows");
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui.button("Save Config").clicked() {
                                self.save_config();
                            }
                            if ui.add(accent_btn("Save & Close")).clicked() {
                                self.save_config();
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(16, 16, 19))
                    .inner_margin(egui::Margin::same(10.0)),
            )
            .show(ctx, |ui| {
                let Some(tex) = &self.snapshot_tex else {
                    ui.centered_and_justified(|ui| {
                        let msg = if self.grabbing {
                            "Grabbing live frame from source..."
                        } else {
                            "No snapshot loaded yet.\nConfigure your Input Source on the right and click 'Grab Live Frame'."
                        };
                        ui.label(
                            egui::RichText::new(msg)
                                .size(17.0)
                                .color(egui::Color32::from_rgb(205, 210, 220)),
                        );
                    });
                    return;
                };

                let avail = ui.available_size();
                let tex_size = tex.size_vec2();
                let scale = (avail.x / tex_size.x).min(avail.y / tex_size.y).max(0.01);
                let draw_size = tex_size * scale;

                let (response, painter) = ui.allocate_painter(avail, egui::Sense::click_and_drag());
                let img_min = response.rect.min + (avail - draw_size) * 0.5;
                let img_rect = egui::Rect::from_min_size(img_min, draw_size);

                painter.image(
                    tex.id(),
                    img_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );

                let to_norm = |p: egui::Pos2| -> NormPoint {
                    NormPoint::clamped(
                        (p.x - img_rect.min.x) / img_rect.width(),
                        (p.y - img_rect.min.y) / img_rect.height(),
                    )
                };
                let to_screen_pt = |pt: NormPoint| -> egui::Pos2 {
                    egui::pos2(
                        img_rect.min.x + pt.x * img_rect.width(),
                        img_rect.min.y + pt.y * img_rect.height(),
                    )
                };
                let to_screen_rect = |r: NormRect| -> egui::Rect {
                    egui::Rect::from_min_size(
                        egui::pos2(
                            img_rect.min.x + r.x * img_rect.width(),
                            img_rect.min.y + r.y * img_rect.height(),
                        ),
                        egui::vec2(r.w * img_rect.width(), r.h * img_rect.height()),
                    )
                };

                // Cancel unfinished 4-point quad on secondary (right) click
                if response.secondary_clicked() && !self.pending_points.is_empty() {
                    self.pending_points.clear();
                    self.status_msg = "Canceled pending 4-point zone.".into();
                }

                let (primary_pressed, primary_down, primary_released, pointer_pos) =
                    ctx.input(|i| {
                        (
                            i.pointer.primary_pressed(),
                            i.pointer.primary_down(),
                            i.pointer.primary_released(),
                            i.pointer.interact_pos(),
                        )
                    });

                // 1. Pointer Down inside image
                if primary_pressed {
                    if let Some(pos) = pointer_pos {
                        if img_rect.contains(pos) {
                            self.press_screen_pos = Some(pos);
                            self.drag_exceeded_deadzone = false;
                            let n = to_norm(pos);

                            self.active_edit = match self.draw_tool {
                                DrawTool::DetectionZone => {
                                    if !self.pending_points.is_empty() {
                                        ActiveEdit::None
                                    } else {
                                        let mut hit = ActiveEdit::None;
                                        'pin_search: for (zi, z) in
                                            self.cfg.detection.zones.iter().enumerate().rev()
                                        {
                                            for (pi, p) in z.points.iter().enumerate() {
                                                if to_screen_pt(*p).distance(pos) <= PIN_HIT_RADIUS_PX {
                                                    hit = ActiveEdit::Pin {
                                                        zone_idx: zi,
                                                        pin_idx: pi,
                                                    };
                                                    break 'pin_search;
                                                }
                                            }
                                        }
                                        if matches!(hit, ActiveEdit::None) {
                                            for (zi, z) in
                                                self.cfg.detection.zones.iter().enumerate().rev()
                                            {
                                                if z.contains_norm(n.x, n.y) {
                                                    hit = ActiveEdit::QuadMove {
                                                        zone_idx: zi,
                                                        start_norm: n,
                                                        orig_points: z.points,
                                                    };
                                                    break;
                                                }
                                            }
                                        }
                                        hit
                                    }
                                }
                                DrawTool::PopupCrop => {
                                    if let Some(crop) = self.cfg.popup.popup_crop {
                                        let corners = [
                                            (
                                                NormPoint::clamped(crop.x, crop.y),
                                                NormPoint::clamped(crop.x + crop.w, crop.y + crop.h),
                                            ),
                                            (
                                                NormPoint::clamped(crop.x + crop.w, crop.y),
                                                NormPoint::clamped(crop.x, crop.y + crop.h),
                                            ),
                                            (
                                                NormPoint::clamped(crop.x + crop.w, crop.y + crop.h),
                                                NormPoint::clamped(crop.x, crop.y),
                                            ),
                                            (
                                                NormPoint::clamped(crop.x, crop.y + crop.h),
                                                NormPoint::clamped(crop.x + crop.w, crop.y),
                                            ),
                                        ];
                                        let mut hit = None;
                                        for (corner, opp) in corners {
                                            if to_screen_pt(corner).distance(pos) <= PIN_HIT_RADIUS_PX
                                            {
                                                hit = Some(ActiveEdit::CropCorner { anchor: opp });
                                                break;
                                            }
                                        }
                                        if let Some(h) = hit {
                                            h
                                        } else if to_screen_rect(crop).contains(pos) {
                                            ActiveEdit::CropMove {
                                                start_norm: n,
                                                orig_crop: crop,
                                            }
                                        } else {
                                            ActiveEdit::CropNew { anchor: n }
                                        }
                                    } else {
                                        ActiveEdit::CropNew { anchor: n }
                                    }
                                }
                            };
                        }
                    }
                }

                // 2. Active Drag (only triggers once cursor exceeds 6px pen-safe deadzone!)
                if primary_down {
                    if let (Some(press_pos), Some(curr_pos)) = (self.press_screen_pos, pointer_pos) {
                        if !self.drag_exceeded_deadzone
                            && press_pos.distance(curr_pos) >= DRAG_DEADZONE_PX
                        {
                            self.drag_exceeded_deadzone = true;
                        }
                        if self.drag_exceeded_deadzone {
                            let curr_norm = to_norm(curr_pos);
                            match &self.active_edit {
                                ActiveEdit::Pin { zone_idx, pin_idx } => {
                                    if let Some(z) = self.cfg.detection.zones.get_mut(*zone_idx) {
                                        z.points[*pin_idx] = curr_norm;
                                    }
                                }
                                ActiveEdit::QuadMove {
                                    zone_idx,
                                    start_norm,
                                    orig_points,
                                } => {
                                    if let Some(z) = self.cfg.detection.zones.get_mut(*zone_idx) {
                                        z.points = *orig_points;
                                        z.translate_clamped(
                                            curr_norm.x - start_norm.x,
                                            curr_norm.y - start_norm.y,
                                        );
                                    }
                                }
                                ActiveEdit::CropNew { anchor }
                                | ActiveEdit::CropCorner { anchor } => {
                                    let r = NormRect::normalized(
                                        anchor.x,
                                        anchor.y,
                                        curr_norm.x,
                                        curr_norm.y,
                                    );
                                    if r.w > 0.01 && r.h > 0.01 {
                                        self.cfg.popup.popup_crop = Some(r);
                                    }
                                }
                                ActiveEdit::CropMove {
                                    start_norm,
                                    orig_crop,
                                } => {
                                    let dx = (curr_norm.x - start_norm.x)
                                        .clamp(-orig_crop.x, 1.0 - orig_crop.x - orig_crop.w);
                                    let dy = (curr_norm.y - start_norm.y)
                                        .clamp(-orig_crop.y, 1.0 - orig_crop.y - orig_crop.h);
                                    self.cfg.popup.popup_crop = Some(NormRect {
                                        x: (orig_crop.x + dx).clamp(0.0, 1.0 - orig_crop.w),
                                        y: (orig_crop.y + dy).clamp(0.0, 1.0 - orig_crop.h),
                                        w: orig_crop.w,
                                        h: orig_crop.h,
                                    });
                                }
                                ActiveEdit::None => {}
                            }
                        }
                    }
                }

                // 3. Pointer Released
                if primary_released {
                    if let Some(press_pos) = self.press_screen_pos.take() {
                        if !self.drag_exceeded_deadzone {
                            // Crisp tap (< 6px wiggle): in DetectionZone mode, place next corner pin!
                            if self.draw_tool == DrawTool::DetectionZone
                                && !matches!(self.active_edit, ActiveEdit::Pin { .. })
                            {
                                let n = to_norm(press_pos);
                                self.pending_points.push(n);
                                if self.pending_points.len() == 4 {
                                    let quad = QuadZone::from_points_sanitized([
                                        self.pending_points[0],
                                        self.pending_points[1],
                                        self.pending_points[2],
                                        self.pending_points[3],
                                    ]);
                                    self.cfg.detection.zones.push(quad);
                                    self.pending_points.clear();
                                    self.status_msg = format!(
                                        "Added 4-point Zone #{}.",
                                        self.cfg.detection.zones.len()
                                    );
                                } else {
                                    self.status_msg = format!(
                                        "Corner {}/4 placed (right-click to cancel).",
                                        self.pending_points.len()
                                    );
                                }
                            }
                        } else if let ActiveEdit::Pin { zone_idx, .. } = self.active_edit {
                            // Sanitize vertex order on release so boomerang/bowtie twists are prevented.
                            if let Some(z) = self.cfg.detection.zones.get_mut(zone_idx) {
                                z.sanitize();
                            }
                        }
                    }
                    self.drag_exceeded_deadzone = false;
                    self.active_edit = ActiveEdit::None;
                }

                // Render saved 4-point quadrilateral zones (triangle-fanned from centroid so even concave quads fill cleanly)
                for (zi, z) in self.cfg.detection.zones.iter().enumerate() {
                    let screen_pts: Vec<egui::Pos2> =
                        z.points.iter().map(|p| to_screen_pt(*p)).collect();
                    let cx = screen_pts.iter().map(|p| p.x).sum::<f32>() * 0.25;
                    let cy = screen_pts.iter().map(|p| p.y).sum::<f32>() * 0.25;
                    let center = egui::pos2(cx, cy);
                    let fill = egui::Color32::from_rgba_unmultiplied(235, 55, 55, 55);
                    for k in 0..4 {
                        painter.add(egui::Shape::convex_polygon(
                            vec![center, screen_pts[k], screen_pts[(k + 1) % 4]],
                            fill,
                            egui::Stroke::NONE,
                        ));
                    }
                    painter.add(egui::Shape::closed_line(
                        screen_pts.clone(),
                        egui::Stroke::new(2.2_f32, egui::Color32::from_rgb(248, 80, 80)),
                    ));
                    for sp in &screen_pts {
                        painter.circle(
                            *sp,
                            5.5,
                            egui::Color32::from_rgb(248, 80, 80),
                            egui::Stroke::new(1.5_f32, egui::Color32::WHITE),
                        );
                    }
                    painter.text(
                        center,
                        egui::Align2::CENTER_CENTER,
                        format!("#{}", zi + 1),
                        egui::FontId::proportional(15.0),
                        egui::Color32::WHITE,
                    );
                }

                // Render pending 4-point placement preview
                if !self.pending_points.is_empty() {
                    let pts: Vec<egui::Pos2> = self
                        .pending_points
                        .iter()
                        .map(|p| to_screen_pt(*p))
                        .collect();
                    if pts.len() >= 2 {
                        painter.add(egui::Shape::line(
                            pts.clone(),
                            egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(252, 165, 165)),
                        ));
                    }
                    if let Some(hover) = pointer_pos {
                        if img_rect.contains(hover) {
                            painter.line_segment(
                                [*pts.last().unwrap(), hover],
                                egui::Stroke::new(
                                    1.5_f32,
                                    egui::Color32::from_rgba_unmultiplied(252, 165, 165, 180),
                                ),
                            );
                        }
                    }
                    for (i, sp) in pts.iter().enumerate() {
                        painter.circle(
                            *sp,
                            6.0,
                            egui::Color32::from_rgb(250, 204, 21),
                            egui::Stroke::new(1.5_f32, egui::Color32::BLACK),
                        );
                        painter.text(
                            *sp + egui::vec2(8.0, -8.0),
                            egui::Align2::LEFT_BOTTOM,
                            format!("{}", i + 1),
                            egui::FontId::proportional(14.0),
                            egui::Color32::from_rgb(253, 224, 71),
                        );
                    }
                }

                // Render Popup Crop Box (Cyan)
                if let Some(crop) = self.cfg.popup.popup_crop {
                    let sr = to_screen_rect(crop);
                    painter.rect_filled(
                        sr,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(40, 200, 235, 32),
                    );
                    painter.rect_stroke(
                        sr,
                        0.0,
                        egui::Stroke::new(2.2_f32, egui::Color32::from_rgb(40, 215, 245)),
                    );
                    for corner in [
                        sr.left_top(),
                        sr.right_top(),
                        sr.right_bottom(),
                        sr.left_bottom(),
                    ] {
                        painter.circle(
                            corner,
                            5.0,
                            egui::Color32::from_rgb(40, 215, 245),
                            egui::Stroke::new(1.5_f32, egui::Color32::WHITE),
                        );
                    }
                    painter.text(
                        sr.min + egui::vec2(6.0, 4.0),
                        egui::Align2::LEFT_TOP,
                        "POPUP CROP",
                        egui::FontId::proportional(14.0),
                        egui::Color32::from_rgb(130, 235, 255),
                    );
                }
            });
    }
}

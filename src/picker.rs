use crate::config::{Config, NormRect, SourceMode};
use crate::detector::{
    capture_snapshot_png, list_dshow_video_devices, probe_source_resolution,
};
use crate::mpv::{MpvPlacementSession, MpvPopup};
use crate::startup;
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawTool {
    DetectionZone,
    PopupCrop,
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

pub fn run_picker() -> Result<(), String> {
    let (mut cfg, cfg_path) = Config::load_or_create_default();
    let start_with_windows = startup::is_enabled();

    // Auto-discover binaries if blank on open so user sees filled defaults immediately.
    if cfg.paths.ffmpeg_path.trim().is_empty() {
        if let Some(p) = cfg.resolve_ffmpeg() {
            cfg.paths.ffmpeg_path = p;
        }
    }
    if cfg.paths.mpv_path.trim().is_empty() {
        if let Some(p) = cfg.resolve_mpv() {
            cfg.paths.mpv_path = p;
        }
    }

    let webcam_devices = cfg
        .resolve_ffmpeg()
        .map(|ff| list_dshow_video_devices(&ff))
        .unwrap_or_default();

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1240.0, 760.0])
        .with_min_inner_size([920.0, 600.0])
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
            let mut app = PickerApp {
                cfg,
                cfg_path,
                start_with_windows,
                webcam_devices,
                draw_tool: DrawTool::DetectionZone,
                snapshot_tex: None,
                snapshot_size: None,
                snapshot_rx: None,
                grabbing: false,
                drag_start_norm: None,
                drag_curr_norm: None,
                placement: None,
                test_popup: None,
                status_msg: "Ready. Grab a live frame to draw detection zones & crop box.".into(),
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
    snapshot_size: Option<[u32; 2]>,
    snapshot_rx: Option<Receiver<SnapshotMsg>>,
    grabbing: bool,
    drag_start_norm: Option<egui::Pos2>,
    drag_curr_norm: Option<egui::Pos2>,
    placement: Option<MpvPlacementSession>,
    test_popup: Option<MpvPopup>,
    status_msg: String,
}

impl PickerApp {
    fn trigger_snapshot(&mut self, ctx: &egui::Context) {
        if self.grabbing {
            return;
        }
        let Some(ffmpeg) = self.cfg.resolve_ffmpeg() else {
            self.status_msg = "Cannot grab frame: ffmpeg_path is not set or not found.".into();
            return;
        };
        if !self.cfg.stream.is_popup_configured() && !self.cfg.stream.is_watcher_configured() {
            self.status_msg = "Configure a source (RTSP, Webcam, or Video File) first, then click Grab Live Frame.".into();
            return;
        }

        self.grabbing = true;
        self.status_msg = "Grabbing frame from active source...".into();
        let (tx, rx) = mpsc::channel();
        self.snapshot_rx = Some(rx);
        let ctx_clone = ctx.clone();
        let cfg_clone = self.cfg.clone();

        thread::spawn(move || {
            let tmp_png = std::env::temp_dir().join("gatewatch-snapshot.png");
            let res = capture_snapshot_png(&ffmpeg, &cfg_clone, &tmp_png).and_then(|_| {
                let img = image::open(&tmp_png)
                    .map_err(|e| format!("Open snapshot failed: {e}"))?
                    .to_rgba8();
                let (w, h) = img.dimensions();
                Ok((w, h, img.into_raw()))
            });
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
                        self.snapshot_size = Some([w, h]);
                        if !self.cfg.stream.rtsp_main_url.trim().is_empty()
                            && self.cfg.stream.main_resolution.is_none()
                        {
                            self.cfg.stream.main_resolution = Some([w, h]);
                        }
                        self.status_msg = format!("Snapshot loaded ({w}x{h}). Drag on image to draw boxes.");
                    }
                    Err(e) => {
                        self.status_msg = e;
                    }
                }
            }
        }

        if let Some(ref mut p) = self.placement {
            if !p.is_alive() {
                self.placement = None;
                self.status_msg = "Placement window was closed without saving.".into();
            }
        }

        if let Some(mut tp) = self.test_popup.take() {
            if tp.is_expired() || !tp.is_alive() {
                tp.close();
                self.status_msg = "Test popup finished.".into();
            } else {
                self.test_popup = Some(tp);
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
            }
        }
    }

    fn save_config(&mut self) {
        // Refresh main_resolution from active source (needed for --video-crop).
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
    }
}

impl eframe::App for PickerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);

        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("GateWatch");
                ui.separator();
                if ui
                    .add_enabled(!self.grabbing, egui::Button::new("Grab Live Frame"))
                    .clicked()
                {
                    self.trigger_snapshot(ctx);
                }
                ui.separator();
                ui.label("Draw:");
                ui.radio_value(&mut self.draw_tool, DrawTool::DetectionZone, "Detection Zones (Red)");
                ui.radio_value(&mut self.draw_tool, DrawTool::PopupCrop, "Popup View Crop (Cyan)");
                ui.separator();
                ui.label(&self.status_msg);
            });
        });

        egui::SidePanel::right("settings_panel")
            .min_width(350.0)
            .max_width(410.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Detection Zones");
                    if self.cfg.detection.zones.is_empty() {
                        ui.label("No zones yet. Drag on the image to add one.");
                    } else {
                        let mut remove_idx = None;
                        for (i, z) in self.cfg.detection.zones.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(format!(
                                    "Zone #{}: ({:.0}%, {:.0}%) {}x{}%",
                                    i + 1,
                                    z.x * 100.0,
                                    z.y * 100.0,
                                    (z.w * 100.0).round(),
                                    (z.h * 100.0).round()
                                ));
                                if ui.small_button("Delete").clicked() {
                                    remove_idx = Some(i);
                                }
                            });
                        }
                        if let Some(idx) = remove_idx {
                            self.cfg.detection.zones.remove(idx);
                        }
                        if ui.button("Clear All Zones").clicked() {
                            self.cfg.detection.zones.clear();
                        }
                    }

                    ui.separator();
                    ui.heading("Popup View Crop & Placement");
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
                            if ui.small_button("Clear Crop").clicked() {
                                self.cfg.popup.popup_crop = None;
                            }
                        });
                    } else {
                        ui.label("Popup Crop: Full frame (select Cyan tool to draw crop)");
                    }

                    if let Some(g) = self.cfg.popup.geometry {
                        ui.label(format!("Window: {}x{} at ({}, {})", g.width, g.height, g.x, g.y));
                    } else {
                        ui.label("Window: Default 640x360");
                    }

                    if self.placement.is_none() {
                        ui.horizontal(|ui| {
                            if ui.button("Place / Resize Popup...").clicked() {
                                match MpvPlacementSession::start(&self.cfg) {
                                    Ok(sess) => {
                                        self.placement = Some(sess);
                                        self.status_msg = "Drag/resize the mpv window, then click Save Placement.".into();
                                    }
                                    Err(e) => self.status_msg = e,
                                }
                            }
                            if self.test_popup.is_none() {
                                if ui.button("Test Popup").clicked() {
                                    match MpvPopup::spawn(&self.cfg, Some(self.cfg.popup.duration_seconds.max(3))) {
                                        Ok(p) => {
                                            self.test_popup = Some(p);
                                            self.status_msg = "Test popup active.".into();
                                        }
                                        Err(e) => self.status_msg = e,
                                    }
                                }
                            } else if ui.button("Close Test Popup").clicked() {
                                if let Some(tp) = self.test_popup.take() {
                                    tp.close();
                                }
                            }
                        });
                    } else {
                        ui.horizontal(|ui| {
                            if ui
                                .button(egui::RichText::new("Save Placement").color(egui::Color32::LIGHT_GREEN))
                                .clicked()
                            {
                                if let Some(sess) = self.placement.take() {
                                    match sess.capture_and_close() {
                                        Ok((geom, zoom)) => {
                                            self.cfg.popup.geometry = Some(geom);
                                            self.cfg.popup.zoom = zoom;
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
                        ui.add(egui::DragValue::new(&mut self.cfg.popup.duration_seconds).range(1..=300));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Cooldown (sec):");
                        ui.add(egui::DragValue::new(&mut self.cfg.popup.cooldown_seconds).range(0..=60));
                    });
                    ui.checkbox(&mut self.cfg.popup.extend_on_motion, "Extend timer while motion continues");
                    ui.checkbox(&mut self.cfg.popup.click_through, "Click-through & non-focusable popup");

                    ui.separator();
                    ui.heading("Detection Tuning");
                    ui.horizontal(|ui| {
                        ui.label("Check FPS:");
                        ui.add(egui::DragValue::new(&mut self.cfg.detection.check_fps).range(1..=30));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Pixel Diff Threshold:");
                        ui.add(egui::Slider::new(&mut self.cfg.detection.pixel_diff_threshold, 5..=80));
                    });
                    let mut pct = self.cfg.detection.min_changed_ratio * 100.0;
                    if ui
                        .add(egui::Slider::new(&mut pct, 0.5..=50.0).text("Min Zone Change %"))
                        .changed()
                    {
                        self.cfg.detection.min_changed_ratio = pct / 100.0;
                    }
                    ui.horizontal(|ui| {
                        ui.label("Rain Filter (consecutive hits):");
                        ui.add(egui::DragValue::new(&mut self.cfg.detection.min_consecutive_hits).range(1..=10));
                    });
                    let mut flash_pct = self.cfg.detection.global_flash_threshold * 100.0;
                    if ui
                        .add(egui::Slider::new(&mut flash_pct, 5.0..=90.0).text("Lightning / Light Guard %"))
                        .changed()
                    {
                        self.cfg.detection.global_flash_threshold = flash_pct / 100.0;
                    }

                    ui.separator();
                    ui.heading("Input Source & Tools");
                    let prev_mode = self.cfg.stream.mode;
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.cfg.stream.mode, SourceMode::Rtsp, "RTSP Camera");
                        ui.radio_value(&mut self.cfg.stream.mode, SourceMode::Webcam, "Webcam / OBS");
                        ui.radio_value(&mut self.cfg.stream.mode, SourceMode::VideoFile, "Video File");
                    });
                    if self.cfg.stream.mode != prev_mode {
                        self.cfg.stream.main_resolution = None;
                    }

                    match self.cfg.stream.mode {
                        SourceMode::Rtsp => {
                            ui.label("RTSP Sub-Stream URL (background):");
                            ui.text_edit_singleline(&mut self.cfg.stream.rtsp_sub_url);
                            ui.label("RTSP Main-Stream URL (popup):");
                            if ui.text_edit_singleline(&mut self.cfg.stream.rtsp_main_url).changed() {
                                self.cfg.stream.main_resolution = None;
                            }
                            ui.horizontal(|ui| {
                                ui.label("Stream I/O timeout (sec):");
                                ui.add(egui::DragValue::new(&mut self.cfg.stream.stream_timeout_seconds).range(3..=60));
                            });
                            ui.horizontal(|ui| {
                                ui.label("Notify after failed reconnects:");
                                ui.add(egui::DragValue::new(&mut self.cfg.stream.reconnect_notify_after).range(1..=20));
                            });
                        }
                        SourceMode::Webcam => {
                            ui.horizontal(|ui| {
                                ui.label("DirectShow Device:");
                                if ui.button("Refresh Devices").clicked() {
                                    if let Some(ff) = self.cfg.resolve_ffmpeg() {
                                        self.webcam_devices = list_dshow_video_devices(&ff);
                                    }
                                }
                            });
                            let selected_label = if self.cfg.stream.webcam_device.trim().is_empty() {
                                "Select a webcam / OBS Virtual Camera...".to_string()
                            } else {
                                self.cfg.stream.webcam_device.clone()
                            };
                            egui::ComboBox::from_id_salt("webcam_combo")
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
                            if ui.text_edit_singleline(&mut self.cfg.stream.webcam_device).changed() {
                                self.cfg.stream.main_resolution = None;
                            }
                        }
                        SourceMode::VideoFile => {
                            ui.label("Video File Path (loops for testing):");
                            if ui.text_edit_singleline(&mut self.cfg.stream.video_file_path).changed() {
                                self.cfg.stream.main_resolution = None;
                            }
                        }
                    }

                    ui.label("ffmpeg.exe path:");
                    ui.text_edit_singleline(&mut self.cfg.paths.ffmpeg_path);
                    ui.label("mpv.exe path:");
                    ui.text_edit_singleline(&mut self.cfg.paths.mpv_path);

                    ui.separator();
                    ui.checkbox(&mut self.start_with_windows, "Start GateWatch with Windows");

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save Config").clicked() {
                            self.save_config();
                        }
                        if ui.button("Save & Close").clicked() {
                            self.save_config();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                });
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            let Some(tex) = &self.snapshot_tex else {
                ui.centered_and_justified(|ui| {
                    if self.grabbing {
                        ui.label("Grabbing live frame from camera...");
                    } else {
                        ui.label("No snapshot loaded.\nEnter your RTSP URL on the right and click 'Grab Live Frame'.");
                    }
                });
                return;
            };

            let avail = ui.available_size();
            let tex_size = tex.size_vec2();
            let scale = (avail.x / tex_size.x).min(avail.y / tex_size.y).max(0.01);
            let draw_size = tex_size * scale;

            let (response, painter) = ui.allocate_painter(avail, egui::Sense::drag());
            let img_min = response.rect.min + (avail - draw_size) * 0.5;
            let img_rect = egui::Rect::from_min_size(img_min, draw_size);

            painter.image(
                tex.id(),
                img_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );

            // Handle mouse drag for drawing a box
            let to_norm = |p: egui::Pos2| -> egui::Pos2 {
                egui::pos2(
                    ((p.x - img_rect.min.x) / img_rect.width()).clamp(0.0, 1.0),
                    ((p.y - img_rect.min.y) / img_rect.height()).clamp(0.0, 1.0),
                )
            };
            let to_screen = |r: NormRect| -> egui::Rect {
                egui::Rect::from_min_size(
                    egui::pos2(
                        img_rect.min.x + r.x * img_rect.width(),
                        img_rect.min.y + r.y * img_rect.height(),
                    ),
                    egui::vec2(r.w * img_rect.width(), r.h * img_rect.height()),
                )
            };

            if response.drag_started() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if img_rect.contains(pos) {
                        let n = to_norm(pos);
                        self.drag_start_norm = Some(n);
                        self.drag_curr_norm = Some(n);
                    }
                }
            }
            if response.dragged() {
                if self.drag_start_norm.is_some() {
                    if let Some(pos) = response.interact_pointer_pos() {
                        self.drag_curr_norm = Some(to_norm(pos));
                    }
                }
            }
            if response.drag_stopped() {
                if let (Some(a), Some(b)) = (self.drag_start_norm.take(), self.drag_curr_norm.take()) {
                    let nr = NormRect::normalized(a.x, a.y, b.x, b.y);
                    if nr.w > 0.01 && nr.h > 0.01 {
                        match self.draw_tool {
                            DrawTool::DetectionZone => self.cfg.detection.zones.push(nr),
                            DrawTool::PopupCrop => self.cfg.popup.popup_crop = Some(nr),
                        }
                    }
                }
            }

            // Draw saved detection zones
            for (i, z) in self.cfg.detection.zones.iter().enumerate() {
                let sr = to_screen(*z);
                painter.rect_filled(sr, 0.0, egui::Color32::from_rgba_unmultiplied(230, 50, 50, 45));
                painter.rect_stroke(sr, 0.0, egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(245, 70, 70)));
                painter.text(
                    sr.min + egui::vec2(4.0, 2.0),
                    egui::Align2::LEFT_TOP,
                    format!("#{}", i + 1),
                    egui::FontId::proportional(14.0),
                    egui::Color32::WHITE,
                );
            }

            // Draw saved popup crop box
            if let Some(crop) = self.cfg.popup.popup_crop {
                let sr = to_screen(crop);
                painter.rect_filled(sr, 0.0, egui::Color32::from_rgba_unmultiplied(40, 200, 235, 30));
                painter.rect_stroke(sr, 0.0, egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(40, 215, 245)));
                painter.text(
                    sr.min + egui::vec2(4.0, 2.0),
                    egui::Align2::LEFT_TOP,
                    "POPUP CROP",
                    egui::FontId::proportional(13.0),
                    egui::Color32::from_rgb(130, 235, 255),
                );
            }

            // Draw active drag preview
            if let (Some(a), Some(b)) = (self.drag_start_norm, self.drag_curr_norm) {
                let nr = NormRect::normalized(a.x, a.y, b.x, b.y);
                let sr = to_screen(nr);
                let color = match self.draw_tool {
                    DrawTool::DetectionZone => egui::Color32::from_rgb(255, 110, 110),
                    DrawTool::PopupCrop => egui::Color32::from_rgb(80, 230, 255),
                };
                painter.rect_stroke(sr, 0.0, egui::Stroke::new(2.0_f32, color));
            }
        });
    }
}

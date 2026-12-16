use crate::config::{Config, NormPoint, QuadZone, SourceMode, ViewTransform};
use crate::detector::{list_dshow_video_devices, LivePreviewSession};
use crate::startup;
use crate::viewer::{set_external_webcam_yield, ViewerPlacementSession, ViewerPopup};
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const DRAG_DEADZONE_PX: f32 = 6.0;
const PIN_HIT_RADIUS_PX: f32 = 13.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenMode {
    Settings,
    ZoneEditor,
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
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    ctx.set_zoom_factor(ui_scale.clamp(0.75, 2.25));

    let mut style = (*ctx.style()).clone();
    let mut v = egui::Visuals::dark();
    v.window_fill = egui::Color32::from_rgb(24, 24, 24);
    v.panel_fill = egui::Color32::from_rgb(24, 24, 27);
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
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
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
        .inner_margin(egui::Margin::same(14.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(title)
                    .size(16.0)
                    .strong()
                    .color(egui::Color32::WHITE),
            );
            ui.add_space(6.0);
            add_contents(ui);
        });
    ui.add_space(8.0);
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
        .with_inner_size([640.0, 820.0])
        .with_min_inner_size([520.0, 560.0])
        .with_title("GateWatch — Settings");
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
            let app = PickerApp {
                cfg,
                cfg_path,
                start_with_windows,
                webcam_devices,
                screen_mode: ScreenMode::Settings,
                preview_session: None,
                preview_tex: None,
                last_frame_seq: 0,
                preview_paused: false,
                editor_view: ViewTransform::default(),
                mid_dragging: false,
                mid_ctrl_zoom: false,
                mid_last_pos: None,
                mid_anchor_uv: (0.5, 0.5),
                pending_points: Vec::new(),
                press_screen_pos: None,
                drag_exceeded_deadzone: false,
                active_edit: ActiveEdit::None,
                placement: None,
                test_popup: None,
                test_popup_webcam_yield: false,
                status_msg: "Ready.".into(),
            };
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
    screen_mode: ScreenMode,

    // Live Zone Editor state
    preview_session: Option<LivePreviewSession>,
    preview_tex: Option<egui::TextureHandle>,
    last_frame_seq: u64,
    preview_paused: bool,
    editor_view: ViewTransform,
    mid_dragging: bool,
    mid_ctrl_zoom: bool,
    mid_last_pos: Option<egui::Pos2>,
    mid_anchor_uv: (f32, f32),
    pending_points: Vec<NormPoint>,
    press_screen_pos: Option<egui::Pos2>,
    drag_exceeded_deadzone: bool,
    active_edit: ActiveEdit,

    // Placement & Test popup
    placement: Option<ViewerPlacementSession>,
    test_popup: Option<ViewerPopup>,
    test_popup_webcam_yield: bool,
    status_msg: String,
}

impl PickerApp {
    fn enter_zone_editor(&mut self, ctx: &egui::Context) {
        if !self.cfg.stream.is_popup_configured() && !self.cfg.stream.is_watcher_configured() {
            self.status_msg = "Configure an Input Source first before drawing zones.".into();
            return;
        }
        if self.cfg.resolve_ffmpeg().is_none() {
            self.status_msg = "ffmpeg.exe not found — check Tool Paths.".into();
            return;
        }
        self.stop_zone_editor();
        self.screen_mode = ScreenMode::ZoneEditor;
        self.preview_paused = false;
        self.editor_view.reset();
        self.pending_points.clear();
        self.last_frame_seq = 0;

        let ctx_clone = ctx.clone();
        let sess = LivePreviewSession::start(self.cfg.clone(), move || {
            ctx_clone.request_repaint();
        });
        self.preview_session = Some(sess);
        self.status_msg = "Zone Editor active (streaming live video).".into();
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
            "GateWatch — Zone Editor".to_string(),
        ));
    }

    fn stop_zone_editor(&mut self) {
        if let Some(sess) = self.preview_session.take() {
            sess.stop();
        }
        self.pending_points.clear();
        self.active_edit = ActiveEdit::None;
        self.press_screen_pos = None;
        self.mid_dragging = false;
    }

    fn exit_zone_editor(&mut self, ctx: &egui::Context) {
        self.stop_zone_editor();
        self.screen_mode = ScreenMode::Settings;
        self.status_msg = format!("{} zone(s) configured.", self.cfg.detection.zones.len());
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
            "GateWatch — Settings".to_string(),
        ));
    }

    fn handle_synced_zoom_keys(&mut self, ctx: &egui::Context) {
        let (ctrl_plus, ctrl_minus, ctrl_zero) = ctx.input(|i| {
            let ctrl = i.modifiers.ctrl;
            let plus = ctrl
                && (i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals));
            let minus = ctrl && i.key_pressed(egui::Key::Minus);
            let zero = ctrl && i.key_pressed(egui::Key::Num0);
            (plus, minus, zero)
        });
        if ctrl_plus {
            self.cfg.ui.scale = (self.cfg.ui.scale + 0.10).clamp(0.75, 2.25);
            ctx.set_zoom_factor(self.cfg.ui.scale);
        } else if ctrl_minus {
            self.cfg.ui.scale = (self.cfg.ui.scale - 0.10).clamp(0.75, 2.25);
            ctx.set_zoom_factor(self.cfg.ui.scale);
        } else if ctrl_zero {
            self.cfg.ui.scale = 1.15;
            ctx.set_zoom_factor(self.cfg.ui.scale);
        }
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        if let Some(ref sess) = self.preview_session {
            if !self.preview_paused {
                let maybe_frame = {
                    let guard = sess.latest_frame.lock().unwrap();
                    guard.as_ref().and_then(|f| {
                        if f.seq != self.last_frame_seq {
                            Some(f.clone())
                        } else {
                            None
                        }
                    })
                };
                if let Some(f) = maybe_frame {
                    self.last_frame_seq = f.seq;
                    let color_img = egui::ColorImage::from_rgba_unmultiplied(
                        [f.width as usize, f.height as usize],
                        &f.rgba,
                    );
                    self.preview_tex = Some(ctx.load_texture(
                        "live_zone_preview",
                        color_img,
                        egui::TextureOptions::LINEAR,
                    ));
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
                ctx.request_repaint_after(Duration::from_millis(150));
            }
        }
    }

    fn save_config(&mut self) {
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
        self.stop_zone_editor();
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
        self.handle_synced_zoom_keys(ctx);
        self.poll_background(ctx);

        let accent_btn = |text: &str| {
            egui::Button::new(egui::RichText::new(text).color(egui::Color32::WHITE).strong())
                .fill(egui::Color32::from_rgb(37, 99, 235))
        };

        match self.screen_mode {
            ScreenMode::Settings => {
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(24, 24, 27))
                            .inner_margin(egui::Margin::same(14.0)),
                    )
                    .show(ctx, |ui| {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("GateWatch Settings")
                                        .size(22.0)
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(&self.status_msg)
                                                .color(egui::Color32::from_rgb(165, 214, 255)),
                                        );
                                    },
                                );
                            });
                            ui.add_space(8.0);

                            win11_card(ui, "Detection Zones (4-Point Quadrilateral)", |ui| {
                                ui.horizontal(|ui| {
                                    if ui.add(accent_btn("Draw / Edit Zones...")).clicked() {
                                        self.enter_zone_editor(ctx);
                                    }
                                    if !self.cfg.detection.zones.is_empty()
                                        && ui.button("Clear All Zones").clicked()
                                    {
                                        self.cfg.detection.zones.clear();
                                    }
                                });
                                ui.add_space(4.0);
                                if self.cfg.detection.zones.is_empty() {
                                    ui.label("No zones configured yet. Click 'Draw / Edit Zones...' to draw on live video.");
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
                                }
                            });

                            win11_card(ui, "Popup Window & Zoom", |ui| {
                                if let Some(g) = self.cfg.popup.geometry {
                                    ui.label(format!(
                                        "Saved Window: {}x{} at ({}, {})",
                                        g.width, g.height, g.x, g.y
                                    ));
                                } else {
                                    ui.label("Saved Window: Default 640x360 at (40, 40)");
                                }
                                ui.horizontal(|ui| {
                                    ui.label(format!(
                                        "Saved View Zoom: {:.2}x (center {:.0}%, {:.0}%)",
                                        self.cfg.popup.view.zoom,
                                        self.cfg.popup.view.center_x * 100.0,
                                        self.cfg.popup.view.center_y * 100.0
                                    ));
                                    if self.cfg.popup.view.zoom > 1.005
                                        && ui.button("Reset View Zoom").clicked()
                                    {
                                        self.cfg.popup.view.reset();
                                        self.status_msg = "Popup view zoom reset to 1.0x.".into();
                                    }
                                });

                                if self.placement.is_none() {
                                    ui.horizontal(|ui| {
                                        if ui.button("Place / Resize Popup...").clicked() {
                                            match ViewerPlacementSession::start(&self.cfg) {
                                                Ok(sess) => {
                                                    self.placement = Some(sess);
                                                    self.status_msg = "Move/resize window & zoom/pan inside it, then click Save Placement.".into();
                                                }
                                                Err(e) => self.status_msg = e,
                                            }
                                        }
                                        if self.test_popup.is_none() {
                                            if ui.button("Test Popup").clicked() {
                                                let use_yield =
                                                    self.cfg.stream.mode == SourceMode::Webcam;
                                                if use_yield {
                                                    set_external_webcam_yield(true);
                                                    thread::sleep(Duration::from_millis(240));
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
                                                    Ok((geom, view)) => {
                                                        self.cfg.popup.geometry = Some(geom);
                                                        self.cfg.popup.view = view;
                                                        self.status_msg = format!(
                                                            "Saved {}x{} @ ({}, {}), zoom {:.2}x.",
                                                            geom.width,
                                                            geom.height,
                                                            geom.x,
                                                            geom.y,
                                                            view.zoom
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
                                ui.horizontal(|ui| {
                                    ui.radio_value(
                                        &mut self.cfg.stream.mode,
                                        SourceMode::Rtsp,
                                        "RTSP Camera",
                                    );
                                    ui.radio_value(
                                        &mut self.cfg.stream.mode,
                                        SourceMode::Webcam,
                                        "Webcam",
                                    );
                                    ui.radio_value(
                                        &mut self.cfg.stream.mode,
                                        SourceMode::VideoFile,
                                        "Video File",
                                    );
                                });

                                match self.cfg.stream.mode {
                                    SourceMode::Rtsp => {
                                        ui.label("RTSP Sub-Stream URL (background):");
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut self.cfg.stream.rtsp_sub_url,
                                            )
                                            .desired_width(f32::INFINITY),
                                        );
                                        ui.label("RTSP Main-Stream URL (popup):");
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut self.cfg.stream.rtsp_main_url,
                                            )
                                            .desired_width(f32::INFINITY),
                                        );
                                        ui.horizontal(|ui| {
                                            ui.label("Timeout (sec):");
                                            ui.add(
                                                egui::DragValue::new(
                                                    &mut self.cfg.stream.stream_timeout_seconds,
                                                )
                                                .range(3..=60),
                                            );
                                            ui.add_space(8.0);
                                            ui.label("Notify after fails:");
                                            ui.add(
                                                egui::DragValue::new(
                                                    &mut self.cfg.stream.reconnect_notify_after,
                                                )
                                                .range(1..=20),
                                            );
                                        });
                                    }
                                    SourceMode::Webcam => {
                                        ui.horizontal(|ui| {
                                            ui.label("Camera Device:");
                                            if ui.button("Refresh Devices").clicked() {
                                                if let Some(ff) = self.cfg.resolve_ffmpeg() {
                                                    self.webcam_devices =
                                                        list_dshow_video_devices(&ff);
                                                }
                                            }
                                        });
                                        let selected_label =
                                            if self.cfg.stream.webcam_device.trim().is_empty() {
                                                "Select a camera device...".to_string()
                                            } else {
                                                self.cfg.stream.webcam_device.clone()
                                            };
                                        egui::ComboBox::from_id_salt("webcam_combo")
                                            .width(ui.available_width())
                                            .selected_text(selected_label)
                                            .show_ui(ui, |ui| {
                                                for dev in &self.webcam_devices {
                                                    ui.selectable_value(
                                                        &mut self.cfg.stream.webcam_device,
                                                        dev.clone(),
                                                        dev,
                                                    );
                                                }
                                            });
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut self.cfg.stream.webcam_device,
                                            )
                                            .desired_width(f32::INFINITY),
                                        );
                                    }
                                    SourceMode::VideoFile => {
                                        ui.label("Video File Path (loops for testing):");
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut self.cfg.stream.video_file_path,
                                            )
                                            .desired_width(f32::INFINITY),
                                        );
                                    }
                                }
                            });

                            win11_card(ui, "Detection Tuning", |ui| {
                                ui.horizontal(|ui| {
                                    ui.label("Check FPS:");
                                    ui.add(
                                        egui::DragValue::new(&mut self.cfg.detection.check_fps)
                                            .range(1..=30),
                                    );
                                    ui.add_space(12.0);
                                    ui.label("Persistence (frames in a row):");
                                    ui.add(
                                        egui::DragValue::new(
                                            &mut self.cfg.detection.min_consecutive_hits,
                                        )
                                        .range(1..=10),
                                    );
                                });
                                ui.add(
                                    egui::Slider::new(
                                        &mut self.cfg.detection.pixel_diff_threshold,
                                        5..=80,
                                    )
                                    .text("Pixel Diff Threshold"),
                                );
                                let mut pct = self.cfg.detection.min_changed_ratio * 100.0;
                                if ui
                                    .add(
                                        egui::Slider::new(&mut pct, 0.5..=50.0)
                                            .text("Min Zone Change %"),
                                    )
                                    .changed()
                                {
                                    self.cfg.detection.min_changed_ratio = pct / 100.0;
                                }

                                // Inverted presentation so higher % = stricter global guard against palm / camera shake / lightning.
                                let mut guard_strength = ((1.0
                                    - self.cfg.detection.global_flash_threshold)
                                    * 100.0)
                                    .clamp(5.0, 95.0);
                                if ui
                                    .add(
                                        egui::Slider::new(&mut guard_strength, 5.0..=95.0)
                                            .text("Global Scene Guard Strength %"),
                                    )
                                    .changed()
                                {
                                    self.cfg.detection.global_flash_threshold =
                                        (1.0 - guard_strength / 100.0).clamp(0.05, 0.95);
                                }
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Higher = stricter. Suppresses trigger if >= {:.0}% of area outside zones changes at once (camera shake, palm, lightning).",
                                        self.cfg.detection.global_flash_threshold * 100.0
                                    ))
                                    .small()
                                    .color(egui::Color32::from_rgb(185, 190, 200)),
                                );
                            });

                            win11_card(ui, "Tool Paths", |ui| {
                                ui.label("ffmpeg.exe path (auto-detected from PATH if blank):");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.cfg.paths.ffmpeg_path)
                                        .desired_width(f32::INFINITY),
                                );
                            });

                            win11_card(ui, "Appearance & System", |ui| {
                                ui.horizontal(|ui| {
                                    ui.label("UI Scale:");
                                    if ui.button(" - ").clicked() {
                                        self.cfg.ui.scale =
                                            (self.cfg.ui.scale - 0.10).clamp(0.75, 2.25);
                                        ctx.set_zoom_factor(self.cfg.ui.scale);
                                    }
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{:.0}%",
                                            self.cfg.ui.scale * 100.0
                                        ))
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                    );
                                    if ui.button(" + ").clicked() {
                                        self.cfg.ui.scale =
                                            (self.cfg.ui.scale + 0.10).clamp(0.75, 2.25);
                                        ctx.set_zoom_factor(self.cfg.ui.scale);
                                    }
                                    if ui.button("Reset").clicked() {
                                        self.cfg.ui.scale = 1.15;
                                        ctx.set_zoom_factor(self.cfg.ui.scale);
                                    }
                                });
                                ui.checkbox(
                                    &mut self.start_with_windows,
                                    "Start GateWatch with Windows",
                                );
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
            }

            ScreenMode::ZoneEditor => {
                egui::TopBottomPanel::bottom("editor_bar")
                    .frame(
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(20, 20, 24))
                            .inner_margin(egui::Margin::symmetric(12.0, 8.0)),
                    )
                    .show(ctx, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui.add(accent_btn("← Done (Back to Settings)")).clicked() {
                                self.exit_zone_editor(ctx);
                                return;
                            }
                            if ui.button("Fit (F)").clicked() {
                                self.editor_view.reset();
                            }
                            let pause_lbl = if self.preview_paused { "Resume Live" } else { "Pause Frame" };
                            if ui.button(pause_lbl).clicked() {
                                self.preview_paused = !self.preview_paused;
                            }
                            if !self.pending_points.is_empty() {
                                if ui.button("Undo Pin (Backspace)").clicked() {
                                    self.pending_points.pop();
                                }
                                if ui.button("Cancel Shape (Esc)").clicked() {
                                    self.pending_points.clear();
                                }
                            }
                            if !self.cfg.detection.zones.is_empty()
                                && ui.button("Clear All").clicked()
                            {
                                self.cfg.detection.zones.clear();
                                self.pending_points.clear();
                            }
                            ui.separator();
                            let stream_status = self
                                .preview_session
                                .as_ref()
                                .map(|s| s.status.lock().unwrap().clone())
                                .unwrap_or_else(|| "Idle".into());
                            ui.label(
                                egui::RichText::new(format!(
                                    "{stream_status} | Zoom {:.2}x | Zones: {} | Scroll/Ctrl+Mid: Zoom • Mid-Drag: Pan • Tap 4 corners",
                                    self.editor_view.zoom,
                                    self.cfg.detection.zones.len()
                                ))
                                .color(egui::Color32::from_rgb(190, 215, 250)),
                            );
                        });
                    });

                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(14, 14, 16))
                            .inner_margin(egui::Margin::same(6.0)),
                    )
                    .show(ctx, |ui| {
                        let Some(tex) = &self.preview_tex else {
                            let stream_status = self
                                .preview_session
                                .as_ref()
                                .map(|s| s.status.lock().unwrap().clone())
                                .unwrap_or_else(|| "Connecting...".into());
                            ui.centered_and_justified(|ui| {
                                ui.label(
                                    egui::RichText::new(stream_status)
                                        .size(17.0)
                                        .color(egui::Color32::from_rgb(220, 224, 234)),
                                );
                            });
                            return;
                        };

                        // Handle keyboard shortcuts for Zone Editor
                        let (key_f, key_bs, key_esc) = ctx.input(|i| {
                            (
                                i.key_pressed(egui::Key::F),
                                i.key_pressed(egui::Key::Backspace),
                                i.key_pressed(egui::Key::Escape),
                            )
                        });
                        if key_f {
                            self.editor_view.reset();
                        }
                        if key_bs && !self.pending_points.is_empty() {
                            self.pending_points.pop();
                        }
                        if key_esc && !self.pending_points.is_empty() {
                            self.pending_points.clear();
                            self.status_msg = "Canceled pending 4-point zone.".into();
                        }

                        let avail = ui.available_size();
                        let tex_size = tex.size_vec2();
                        let scale = (avail.x / tex_size.x).min(avail.y / tex_size.y).max(0.01);
                        let draw_size = tex_size * scale;

                        let (response, painter) =
                            ui.allocate_painter(avail, egui::Sense::click_and_drag());
                        let img_min = response.rect.min + (avail - draw_size) * 0.5;
                        let img_rect = egui::Rect::from_min_size(img_min, draw_size);

                        let view_crop = self.editor_view.crop_rect();

                        painter.image(
                            tex.id(),
                            img_rect,
                            egui::Rect::from_min_max(
                                egui::pos2(view_crop.x, view_crop.y),
                                egui::pos2(view_crop.x + view_crop.w, view_crop.y + view_crop.h),
                            ),
                            egui::Color32::WHITE,
                        );

                        let screen_to_uv = |p: egui::Pos2| -> (f32, f32) {
                            (
                                ((p.x - img_rect.min.x) / img_rect.width()).clamp(0.0, 1.0),
                                ((p.y - img_rect.min.y) / img_rect.height()).clamp(0.0, 1.0),
                            )
                        };
                        let to_norm = |p: egui::Pos2| -> NormPoint {
                            let (u, v) = screen_to_uv(p);
                            NormPoint::clamped(
                                view_crop.x + u * view_crop.w,
                                view_crop.y + v * view_crop.h,
                            )
                        };
                        let to_screen_pt = |pt: NormPoint| -> egui::Pos2 {
                            let u = (pt.x - view_crop.x) / view_crop.w;
                            let v = (pt.y - view_crop.y) / view_crop.h;
                            egui::pos2(
                                img_rect.min.x + u * img_rect.width(),
                                img_rect.min.y + v * img_rect.height(),
                            )
                        };

                        // Blender-style Viewport Navigation: Scroll or Ctrl+Middle-Drag to Zoom, Middle-Drag to Pan
                        let (
                            scroll_y,
                            ctrl_held,
                            mid_pressed,
                            mid_down,
                            mid_released,
                            hover_pos,
                            primary_pressed,
                            primary_down,
                            primary_released,
                            interact_pos,
                        ) = ctx.input(|i| {
                            (
                                i.raw_scroll_delta.y,
                                i.modifiers.ctrl,
                                i.pointer.button_pressed(egui::PointerButton::Middle),
                                i.pointer.button_down(egui::PointerButton::Middle),
                                i.pointer.button_released(egui::PointerButton::Middle),
                                i.pointer.hover_pos(),
                                i.pointer.primary_pressed(),
                                i.pointer.primary_down(),
                                i.pointer.primary_released(),
                                i.pointer.interact_pos(),
                            )
                        });

                        if scroll_y.abs() > 0.1 {
                            if let Some(hp) = hover_pos {
                                if img_rect.contains(hp) {
                                    let (u, v) = screen_to_uv(hp);
                                    let factor = 1.15_f32.powf(scroll_y / 120.0);
                                    self.editor_view.zoom_around(factor, u, v);
                                }
                            }
                        }

                        if mid_pressed {
                            if let Some(pos) = interact_pos.or(hover_pos) {
                                if img_rect.contains(pos) {
                                    self.mid_dragging = true;
                                    self.mid_ctrl_zoom = ctrl_held;
                                    self.mid_last_pos = Some(pos);
                                    self.mid_anchor_uv = screen_to_uv(pos);
                                }
                            }
                        }
                        if mid_down && self.mid_dragging {
                            if let (Some(curr), Some(prev)) =
                                (interact_pos.or(hover_pos), self.mid_last_pos)
                            {
                                let dx = curr.x - prev.x;
                                let dy = curr.y - prev.y;
                                self.mid_last_pos = Some(curr);
                                if self.mid_ctrl_zoom {
                                    let factor = (-dy * 0.008).exp();
                                    let (au, av) = self.mid_anchor_uv;
                                    self.editor_view.zoom_around(factor, au, av);
                                } else {
                                    self.editor_view.pan_by_view_delta(
                                        dx / img_rect.width(),
                                        dy / img_rect.height(),
                                    );
                                }
                            }
                        }
                        if mid_released {
                            self.mid_dragging = false;
                            self.mid_ctrl_zoom = false;
                            self.mid_last_pos = None;
                        }

                        // Primary click/drag for 4-point Quad zones (with 6px pen-safe deadzone!)
                        if primary_pressed {
                            if let Some(pos) = interact_pos {
                                if img_rect.contains(pos) {
                                    self.press_screen_pos = Some(pos);
                                    self.drag_exceeded_deadzone = false;
                                    let n = to_norm(pos);

                                    self.active_edit = if !self.pending_points.is_empty() {
                                        ActiveEdit::None
                                    } else {
                                        let mut hit = ActiveEdit::None;
                                        'pin_search: for (zi, z) in
                                            self.cfg.detection.zones.iter().enumerate().rev()
                                        {
                                            for (pi, p) in z.points.iter().enumerate() {
                                                if to_screen_pt(*p).distance(pos) <= PIN_HIT_RADIUS_PX
                                                {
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
                                    };
                                }
                            }
                        }

                        if primary_down {
                            if let (Some(press_pos), Some(curr_pos)) =
                                (self.press_screen_pos, interact_pos)
                            {
                                if !self.drag_exceeded_deadzone
                                    && press_pos.distance(curr_pos) >= DRAG_DEADZONE_PX
                                {
                                    self.drag_exceeded_deadzone = true;
                                }
                                if self.drag_exceeded_deadzone {
                                    let curr_norm = to_norm(curr_pos);
                                    match &self.active_edit {
                                        ActiveEdit::Pin { zone_idx, pin_idx } => {
                                            if let Some(z) =
                                                self.cfg.detection.zones.get_mut(*zone_idx)
                                            {
                                                z.points[*pin_idx] = curr_norm;
                                            }
                                        }
                                        ActiveEdit::QuadMove {
                                            zone_idx,
                                            start_norm,
                                            orig_points,
                                        } => {
                                            if let Some(z) =
                                                self.cfg.detection.zones.get_mut(*zone_idx)
                                            {
                                                z.points = *orig_points;
                                                z.translate_clamped(
                                                    curr_norm.x - start_norm.x,
                                                    curr_norm.y - start_norm.y,
                                                );
                                            }
                                        }
                                        ActiveEdit::None => {}
                                    }
                                }
                            }
                        }

                        if primary_released {
                            if let Some(press_pos) = self.press_screen_pos.take() {
                                if !self.drag_exceeded_deadzone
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
                                    }
                                } else if let ActiveEdit::Pin { zone_idx, .. } = self.active_edit {
                                    if let Some(z) = self.cfg.detection.zones.get_mut(zone_idx) {
                                        z.sanitize();
                                    }
                                }
                            }
                            self.drag_exceeded_deadzone = false;
                            self.active_edit = ActiveEdit::None;
                        }

                        // Clip painted overlay strictly inside img_rect so zoomed shapes don't spill onto the bottom bar.
                        let clipped = painter.with_clip_rect(img_rect);

                        for (zi, z) in self.cfg.detection.zones.iter().enumerate() {
                            let screen_pts: Vec<egui::Pos2> =
                                z.points.iter().map(|p| to_screen_pt(*p)).collect();
                            let cx = screen_pts.iter().map(|p| p.x).sum::<f32>() * 0.25;
                            let cy = screen_pts.iter().map(|p| p.y).sum::<f32>() * 0.25;
                            let center = egui::pos2(cx, cy);
                            let fill = egui::Color32::from_rgba_unmultiplied(235, 55, 55, 55);
                            for k in 0..4 {
                                clipped.add(egui::Shape::convex_polygon(
                                    vec![center, screen_pts[k], screen_pts[(k + 1) % 4]],
                                    fill,
                                    egui::Stroke::NONE,
                                ));
                            }
                            clipped.add(egui::Shape::closed_line(
                                screen_pts.clone(),
                                egui::Stroke::new(2.2_f32, egui::Color32::from_rgb(248, 80, 80)),
                            ));
                            for sp in &screen_pts {
                                clipped.circle(
                                    *sp,
                                    5.5,
                                    egui::Color32::from_rgb(248, 80, 80),
                                    egui::Stroke::new(1.5_f32, egui::Color32::WHITE),
                                );
                            }
                            clipped.text(
                                center,
                                egui::Align2::CENTER_CENTER,
                                format!("#{}", zi + 1),
                                egui::FontId::proportional(15.0),
                                egui::Color32::WHITE,
                            );
                        }

                        if !self.pending_points.is_empty() {
                            let pts: Vec<egui::Pos2> = self
                                .pending_points
                                .iter()
                                .map(|p| to_screen_pt(*p))
                                .collect();
                            if pts.len() >= 2 {
                                clipped.add(egui::Shape::line(
                                    pts.clone(),
                                    egui::Stroke::new(
                                        2.0_f32,
                                        egui::Color32::from_rgb(252, 165, 165),
                                    ),
                                ));
                            }
                            if let Some(hover) = hover_pos {
                                if img_rect.contains(hover) {
                                    clipped.line_segment(
                                        [*pts.last().unwrap(), hover],
                                        egui::Stroke::new(
                                            1.5_f32,
                                            egui::Color32::from_rgba_unmultiplied(
                                                252, 165, 165, 180,
                                            ),
                                        ),
                                    );
                                }
                            }
                            for (i, sp) in pts.iter().enumerate() {
                                clipped.circle(
                                    *sp,
                                    6.0,
                                    egui::Color32::from_rgb(250, 204, 21),
                                    egui::Stroke::new(1.5_f32, egui::Color32::BLACK),
                                );
                                clipped.text(
                                    *sp + egui::vec2(8.0, -8.0),
                                    egui::Align2::LEFT_BOTTOM,
                                    format!("{}", i + 1),
                                    egui::FontId::proportional(14.0),
                                    egui::Color32::from_rgb(253, 224, 71),
                                );
                            }
                        }
                    });
            }
        }
    }
}

use crate::config::{Config, NormPoint, QuadZone, RtspMode, RtspTransport, SourceMode, ViewTransform};
use crate::detector::{list_dshow_video_devices, LivePreviewSession};
use crate::shm::ShmReader;
use crate::startup;
use crate::viewer::{set_external_webcam_yield, ViewerPlacementSession, ViewerPopup};
use eframe::egui;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DRAG_DEADZONE_PX: f32 = 6.0;
const PIN_HIT_RADIUS_PX: f32 = 13.0;
const DEFAULT_UI_SCALE: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Zones,
    Popup,
    Input,
    Tuning,
    FFmpeg,
    System,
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
    style.spacing.item_spacing = egui::vec2(10.0, 10.0);
    style.spacing.button_padding = egui::vec2(14.0, 7.0);
    style.spacing.interact_size.y = 30.0;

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
        .with_inner_size([980.0, 680.0])
        .with_min_inner_size([680.0, 500.0])
        .with_title("GateWatch");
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
                active_tab: SettingsTab::Popup,
                preview_session: None,
                preview_tex: None,
                last_frame_seq: 0,
                preview_paused: false,
                editor_view: ViewTransform::default(),
                mid_dragging: false,
                mid_ctrl_zoom: false,
                mid_last_pos: None,
                mid_anchor_uv: (0.5, 0.5),
                selected_zone: None,
                pending_points: Vec::new(),
                press_screen_pos: None,
                drag_exceeded_deadzone: false,
                active_edit: ActiveEdit::None,
                placement: None,
                test_popup: None,
                test_popup_webcam_yield: false,
                downloading_ffmpeg: false,
                ffmpeg_dl_rx: None,
                ffmpeg_dl_status: String::new(),
                temp_title_until: None,
                showing_temp_title: false,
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
    active_tab: SettingsTab,

    // Inline Zones tab live preview
    preview_session: Option<LivePreviewSession>,
    preview_tex: Option<egui::TextureHandle>,
    last_frame_seq: u64,
    preview_paused: bool,
    editor_view: ViewTransform,
    mid_dragging: bool,
    mid_ctrl_zoom: bool,
    mid_last_pos: Option<egui::Pos2>,
    mid_anchor_uv: (f32, f32),
    selected_zone: Option<usize>,
    pending_points: Vec<NormPoint>,
    press_screen_pos: Option<egui::Pos2>,
    drag_exceeded_deadzone: bool,
    active_edit: ActiveEdit,

    // Placement & Test popup
    placement: Option<ViewerPlacementSession>,
    test_popup: Option<ViewerPopup>,
    test_popup_webcam_yield: bool,

    // FFmpeg download
    downloading_ffmpeg: bool,
    ffmpeg_dl_rx: Option<Receiver<Result<String, String>>>,
    ffmpeg_dl_status: String,

    // Temporary dynamic title bar status
    temp_title_until: Option<Instant>,
    showing_temp_title: bool,
}

impl PickerApp {
    fn flash_title(&mut self, ctx: &egui::Context, msg: &str) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("GateWatch — {msg}")));
        self.temp_title_until = Some(Instant::now() + Duration::from_secs(3));
        self.showing_temp_title = true;
    }

    fn start_zones_preview(&mut self, ctx: &egui::Context) {
        self.stop_zones_preview();
        if !self.cfg.stream.is_popup_configured() && !self.cfg.stream.is_watcher_configured() {
            self.flash_title(ctx, "Configure Input first");
            return;
        }
        if self.cfg.resolve_ffmpeg().is_none() {
            self.flash_title(ctx, "ffmpeg.exe not found");
            return;
        }
        self.preview_paused = false;
        self.last_frame_seq = 0;
        let ctx_clone = ctx.clone();
        self.preview_session = Some(LivePreviewSession::start(self.cfg.clone(), move || {
            ctx_clone.request_repaint();
        }));
    }

    fn stop_zones_preview(&mut self) {
        if let Some(sess) = self.preview_session.take() {
            sess.stop();
        }
        self.pending_points.clear();
        self.active_edit = ActiveEdit::None;
        self.press_screen_pos = None;
        self.mid_dragging = false;
    }

    fn switch_tab(&mut self, ctx: &egui::Context, next: SettingsTab) {
        if self.active_tab == next {
            return;
        }
        if self.active_tab == SettingsTab::Zones {
            self.stop_zones_preview();
        }
        self.active_tab = next;
        if next == SettingsTab::Zones {
            self.start_zones_preview(ctx);
        }
    }

    fn start_ffmpeg_download(&mut self, ctx: &egui::Context) {
        if self.downloading_ffmpeg {
            return;
        }
        self.downloading_ffmpeg = true;
        self.ffmpeg_dl_status = "Installing FFmpeg via winget...".into();
        let (tx, rx) = mpsc::channel();
        self.ffmpeg_dl_rx = Some(rx);
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let out = Command::new("winget")
                .creation_flags(CREATE_NO_WINDOW)
                .args([
                    "install",
                    "--id",
                    "Gyan.FFmpeg",
                    "-e",
                    "--accept-source-agreements",
                    "--accept-package-agreements",
                ])
                .output();
            let msg = match out {
                Ok(res) if res.status.success() => Ok("FFmpeg installed successfully.".into()),
                Ok(res) => {
                    let stderr = String::from_utf8_lossy(&res.stderr);
                    let stdout = String::from_utf8_lossy(&res.stdout);
                    let detail = if !stderr.trim().is_empty() {
                        stderr.trim().to_string()
                    } else {
                        stdout.lines().last().unwrap_or("Install failed").to_string()
                    };
                    Err(format!("winget failed: {detail}"))
                }
                Err(e) => Err(format!("Could not run winget: {e}")),
            };
            let _ = tx.send(msg);
            ctx_clone.request_repaint();
        });
    }

    fn handle_synced_zoom_keys(&mut self, ctx: &egui::Context) {
        let (ctrl_plus, ctrl_minus, ctrl_zero) = ctx.input(|i| {
            let ctrl = i.modifiers.ctrl;
            let plus = ctrl && (i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals));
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
            self.cfg.ui.scale = DEFAULT_UI_SCALE;
            ctx.set_zoom_factor(self.cfg.ui.scale);
        }
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        if self.showing_temp_title {
            if let Some(until) = self.temp_title_until {
                if Instant::now() >= until {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title("GateWatch".to_string()));
                    self.temp_title_until = None;
                    self.showing_temp_title = false;
                } else {
                    ctx.request_repaint_after(Duration::from_millis(250));
                }
            }
        }

        if let Some(ref rx) = self.ffmpeg_dl_rx {
            if let Ok(res) = rx.try_recv() {
                self.downloading_ffmpeg = false;
                self.ffmpeg_dl_rx = None;
                match res {
                    Ok(msg) => {
                        self.ffmpeg_dl_status = msg.clone();
                        self.cfg.paths.ffmpeg_path.clear();
                        if let Some(p) = self.cfg.resolve_ffmpeg() {
                            self.cfg.paths.ffmpeg_path = p;
                        }
                        self.flash_title(ctx, &msg);
                    }
                    Err(e) => {
                        self.ffmpeg_dl_status = e;
                        self.flash_title(ctx, "FFmpeg install failed");
                    }
                }
            }
        }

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
                self.flash_title(ctx, "Placement canceled");
            }
        }

        if let Some(tp) = self.test_popup.take() {
            if tp.is_expired() || !tp.is_alive() {
                tp.close();
                if self.test_popup_webcam_yield {
                    set_external_webcam_yield(false);
                    self.test_popup_webcam_yield = false;
                }
                self.flash_title(ctx, "Test popup finished");
            } else {
                self.test_popup = Some(tp);
                ctx.request_repaint_after(Duration::from_millis(150));
            }
        }
    }

    fn save_config(&mut self, ctx: &egui::Context) {
        if let Err(e) = startup::set_enabled(self.start_with_windows) {
            self.flash_title(ctx, &format!("Startup warning: {e}"));
        }
        match self.cfg.save_to(&self.cfg_path) {
            Ok(()) => self.flash_title(ctx, "Saved"),
            Err(e) => self.flash_title(ctx, &format!("Save failed: {e}")),
        }
    }

    fn delete_selected_zone(&mut self) {
        if let Some(idx) = self.selected_zone.take() {
            if idx < self.cfg.detection.zones.len() {
                self.cfg.detection.zones.remove(idx);
            }
        }
    }
}

impl Drop for PickerApp {
    fn drop(&mut self) {
        self.stop_zones_preview();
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

        // Top tab bar (no duplicate "GateWatch Settings" title, no persistent status text!)
        egui::TopBottomPanel::top("tab_bar")
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(20, 20, 23))
                    .inner_margin(egui::Margin::symmetric(14.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let tabs = [
                        (SettingsTab::Zones, "Zones"),
                        (SettingsTab::Popup, "Popup"),
                        (SettingsTab::Input, "Input"),
                        (SettingsTab::Tuning, "Tuning"),
                        (SettingsTab::FFmpeg, "FFmpeg"),
                        (SettingsTab::System, "System"),
                    ];
                    for (tab, label) in tabs {
                        let selected = self.active_tab == tab;
                        let btn = egui::SelectableLabel::new(
                            selected,
                            egui::RichText::new(label).size(15.0).strong(),
                        );
                        if ui.add(btn).clicked() {
                            self.switch_tab(ctx, tab);
                        }
                    }
                });
            });

        // Bottom Save bar (always accessible)
        egui::TopBottomPanel::bottom("save_bar")
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(20, 20, 23))
                    .inner_margin(egui::Margin::symmetric(14.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.active_tab == SettingsTab::Zones {
                        if ui
                            .button("Fit (F)")
                            .on_hover_text("Reset zoom and center the live view")
                            .clicked()
                        {
                            self.editor_view.reset();
                        }
                        let pause_lbl = if self.preview_paused {
                            "Resume Live"
                        } else {
                            "Pause Frame"
                        };
                        if ui
                            .button(pause_lbl)
                            .on_hover_text("Freeze or resume the live preview frame while placing pins")
                            .clicked()
                        {
                            self.preview_paused = !self.preview_paused;
                        }
                        if !self.pending_points.is_empty() {
                            if ui.button("Undo Pin (Backspace)").clicked() {
                                self.pending_points.pop();
                            }
                            if ui.button("Cancel Shape (Esc)").clicked() {
                                self.pending_points.clear();
                            }
                        } else if self.selected_zone.is_some()
                            && ui.button("Delete Selected (Del)").clicked()
                        {
                            self.delete_selected_zone();
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(accent_btn("Save & Close")).clicked() {
                            self.save_config(ctx);
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("Save Config").clicked() {
                            self.save_config(ctx);
                        }
                    });
                });
                if self.active_tab == SettingsTab::Zones {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Scroll or Ctrl+Mid-Drag: Zoom   |   Mid-Drag: Pan   |   F: Fit   |   Tap 4 corners to add zone   |   Click zone to select & edit pins",
                        )
                        .small()
                        .color(egui::Color32::from_rgb(190, 205, 225)),
                    );
                }
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(24, 24, 27))
                    .inner_margin(egui::Margin::same(16.0)),
            )
            .show(ctx, |ui| match self.active_tab {
                SettingsTab::Zones => self.render_zones_tab(ctx, ui),
                SettingsTab::Popup => self.render_popup_tab(ctx, ui, accent_btn),
                SettingsTab::Input => self.render_input_tab(ui),
                SettingsTab::Tuning => self.render_tuning_tab(ui),
                SettingsTab::FFmpeg => self.render_ffmpeg_tab(ctx, ui, accent_btn),
                SettingsTab::System => self.render_system_tab(ctx, ui),
            });
    }
}

impl PickerApp {
    fn render_zones_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let (tex_id, tex_size) = match &self.preview_tex {
            Some(tex) => (tex.id(), tex.size_vec2()),
            None => {
                let msg = self
                    .preview_session
                    .as_ref()
                    .map(|s| s.status.lock().unwrap().clone())
                    .unwrap_or_else(|| "Configure an Input Source in the Input tab first.".into());
                ui.centered_and_justified(|ui| {
                    ui.label(
                        egui::RichText::new(msg)
                            .size(17.0)
                            .color(egui::Color32::from_rgb(215, 220, 232)),
                    );
                });
                return;
            }
        };

        let (key_f, key_bs, key_esc, key_del) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::F),
                i.key_pressed(egui::Key::Backspace),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Delete),
            )
        });
        if key_f {
            self.editor_view.reset();
        }
        if key_bs && !self.pending_points.is_empty() {
            self.pending_points.pop();
        }
        if key_esc {
            if !self.pending_points.is_empty() {
                self.pending_points.clear();
            } else {
                self.selected_zone = None;
            }
        }
        if key_del && self.selected_zone.is_some() {
            self.delete_selected_zone();
        }

        let avail = ui.available_size();
        let scale = (avail.x / tex_size.x).min(avail.y / tex_size.y).max(0.01);
        let draw_size = tex_size * scale;

        let (response, painter) = ui.allocate_painter(avail, egui::Sense::click_and_drag());
        let img_min = response.rect.min + (avail - draw_size) * 0.5;
        let img_rect = egui::Rect::from_min_size(img_min, draw_size);
        let view_crop = self.editor_view.crop_rect();

        painter.image(
            tex_id,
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
            NormPoint::clamped(view_crop.x + u * view_crop.w, view_crop.y + v * view_crop.h)
        };
        let to_screen_pt = |pt: NormPoint| -> egui::Pos2 {
            let u = (pt.x - view_crop.x) / view_crop.w;
            let v = (pt.y - view_crop.y) / view_crop.h;
            egui::pos2(
                img_rect.min.x + u * img_rect.width(),
                img_rect.min.y + v * img_rect.height(),
            )
        };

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
            if let (Some(curr), Some(prev)) = (interact_pos.or(hover_pos), self.mid_last_pos) {
                let dx = curr.x - prev.x;
                let dy = curr.y - prev.y;
                self.mid_last_pos = Some(curr);
                if self.mid_ctrl_zoom {
                    let factor = (-dy * 0.008).exp();
                    let (au, av) = self.mid_anchor_uv;
                    self.editor_view.zoom_around(factor, au, av);
                } else {
                    self.editor_view
                        .pan_by_view_delta(dx / img_rect.width(), dy / img_rect.height());
                }
            }
        }
        if mid_released {
            self.mid_dragging = false;
            self.mid_ctrl_zoom = false;
            self.mid_last_pos = None;
        }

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
                        // Only corner pins of the currently SELECTED zone are active/draggable.
                        if let Some(sel) = self.selected_zone {
                            if let Some(z) = self.cfg.detection.zones.get(sel) {
                                for (pi, p) in z.points.iter().enumerate() {
                                    if to_screen_pt(*p).distance(pos) <= PIN_HIT_RADIUS_PX {
                                        hit = ActiveEdit::Pin {
                                            zone_idx: sel,
                                            pin_idx: pi,
                                        };
                                        break;
                                    }
                                }
                            }
                        }
                        if matches!(hit, ActiveEdit::None) {
                            for (zi, z) in self.cfg.detection.zones.iter().enumerate().rev() {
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
            if let (Some(press_pos), Some(curr_pos)) = (self.press_screen_pos, interact_pos) {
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
                            self.selected_zone = Some(*zone_idx);
                            if let Some(z) = self.cfg.detection.zones.get_mut(*zone_idx) {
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
                if !self.drag_exceeded_deadzone {
                    let n = to_norm(press_pos);
                    if !self.pending_points.is_empty() {
                        // Continue placing 4-point zone.
                        self.pending_points.push(n);
                        if self.pending_points.len() == 4 {
                            let quad = QuadZone::from_points_sanitized([
                                self.pending_points[0],
                                self.pending_points[1],
                                self.pending_points[2],
                                self.pending_points[3],
                            ]);
                            self.cfg.detection.zones.push(quad);
                            self.selected_zone = Some(self.cfg.detection.zones.len() - 1);
                            self.pending_points.clear();
                        }
                    } else {
                        // Tap on an existing zone selects it (showing yellow highlight & pins).
                        let mut hit_zone = None;
                        for (zi, z) in self.cfg.detection.zones.iter().enumerate().rev() {
                            if z.contains_norm(n.x, n.y) {
                                hit_zone = Some(zi);
                                break;
                            }
                        }
                        if let Some(zi) = hit_zone {
                            self.selected_zone = Some(zi);
                        } else if !matches!(self.active_edit, ActiveEdit::Pin { .. }) {
                            // Tap empty space: start new 4-point zone.
                            self.selected_zone = None;
                            self.pending_points.push(n);
                        }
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

        let clipped = painter.with_clip_rect(img_rect);

        // Render saved zones: unselected = clean red outline, NO pins; selected = yellow highlight WITH pins!
        for (zi, z) in self.cfg.detection.zones.iter().enumerate() {
            let is_selected = self.selected_zone == Some(zi);
            let screen_pts: Vec<egui::Pos2> = z.points.iter().map(|p| to_screen_pt(*p)).collect();
            let cx = screen_pts.iter().map(|p| p.x).sum::<f32>() * 0.25;
            let cy = screen_pts.iter().map(|p| p.y).sum::<f32>() * 0.25;
            let center = egui::pos2(cx, cy);

            let (fill, stroke_color) = if is_selected {
                (
                    egui::Color32::from_rgba_unmultiplied(250, 204, 21, 65),
                    egui::Color32::from_rgb(250, 204, 21),
                )
            } else {
                (
                    egui::Color32::from_rgba_unmultiplied(235, 55, 55, 50),
                    egui::Color32::from_rgb(248, 80, 80),
                )
            };

            for k in 0..4 {
                clipped.add(egui::Shape::convex_polygon(
                    vec![center, screen_pts[k], screen_pts[(k + 1) % 4]],
                    fill,
                    egui::Stroke::NONE,
                ));
            }
            clipped.add(egui::Shape::closed_line(
                screen_pts.clone(),
                egui::Stroke::new(2.2_f32, stroke_color),
            ));

            if is_selected {
                for sp in &screen_pts {
                    clipped.circle(
                        *sp,
                        6.0,
                        egui::Color32::from_rgb(250, 204, 21),
                        egui::Stroke::new(1.5_f32, egui::Color32::BLACK),
                    );
                }
            }
        }

        // Render pending 4-point zone creation preview (yellow)
        if !self.pending_points.is_empty() {
            let pts: Vec<egui::Pos2> = self
                .pending_points
                .iter()
                .map(|p| to_screen_pt(*p))
                .collect();
            if pts.len() >= 2 {
                clipped.add(egui::Shape::line(
                    pts.clone(),
                    egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(250, 204, 21)),
                ));
            }
            if let Some(hover) = hover_pos {
                if img_rect.contains(hover) {
                    clipped.line_segment(
                        [*pts.last().unwrap(), hover],
                        egui::Stroke::new(
                            1.5_f32,
                            egui::Color32::from_rgba_unmultiplied(250, 204, 21, 180),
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
    }

    fn render_popup_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        accent_btn: impl Fn(&str) -> egui::Button<'static>,
    ) {
        if let Some(ref rg) = self.cfg.popup.ratio_geometry {
            ui.label(format!(
                "Window Placement: {:.0}% × {:.0}% at ({:.0}%, {:.0}%) on {}",
                rg.rel_w * 100.0,
                rg.rel_h * 100.0,
                rg.rel_x * 100.0,
                rg.rel_y * 100.0,
                rg.monitor_device
            ))
            .on_hover_text(
                "Saved as a percentage of your monitor resolution so it stays in the same corner when switching between 4K and 1080p.",
            );
        } else if let Some(g) = self.cfg.popup.geometry {
            ui.label(format!(
                "Window Placement: {} × {} at ({}, {})",
                g.width, g.height, g.x, g.y
            ));
        } else {
            ui.label("Window Placement: Default 640 × 360 at (40, 40)");
        }
        ui.label(format!(
            "View: {:.2}x, {:.1}° (press F inside Place / Resize Popup to reset all)",
            self.cfg.popup.view.zoom, self.cfg.popup.view.rotation_deg
        ));

        ui.add_space(6.0);
        if self.placement.is_none() {
            ui.horizontal(|ui| {
                if ui
                    .button("Place / Resize Popup")
                    .on_hover_text("Open a resizable live window (Left-Drag: Move video, Mid-Drag: Zoom, Right-Drag: Rotate, F: Reset All)")
                    .clicked()
                {
                    match ViewerPlacementSession::start(&self.cfg) {
                        Ok(sess) => {
                            self.placement = Some(sess);
                            self.flash_title(ctx, "Adjust placement window");
                        }
                        Err(e) => self.flash_title(ctx, &e),
                    }
                }
                if self.test_popup.is_none() {
                    if ui
                        .button("Test Popup")
                        .on_hover_text("Preview the actual borderless, click-through popup using your saved placement and zoom")
                        .clicked()
                    {
                        let has_shm = ShmReader::open().is_some();
                        let use_yield = self.cfg.stream.mode == SourceMode::Webcam && !has_shm;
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
                                self.flash_title(ctx, "Test popup active");
                            }
                            Err(e) => {
                                if use_yield {
                                    set_external_webcam_yield(false);
                                }
                                self.flash_title(ctx, &e);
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
                            Ok((geom, ratio, view)) => {
                                self.cfg.popup.geometry = Some(geom);
                                self.cfg.popup.ratio_geometry = ratio;
                                self.cfg.popup.view = view;
                                self.flash_title(ctx, "Placement saved");
                            }
                            Err(e) => self.flash_title(ctx, &e),
                        }
                    }
                }
                if ui.button("Cancel Placement").clicked() {
                    if let Some(sess) = self.placement.take() {
                        sess.cancel();
                        self.flash_title(ctx, "Placement canceled");
                    }
                }
            });
        }

        ui.add_space(12.0);
        egui::Grid::new("popup_grid")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("Auto-close (sec)")
                    .on_hover_text("How long the popup window stays visible after motion triggers");
                ui.add(egui::DragValue::new(&mut self.cfg.popup.duration_seconds).range(1..=300));
                ui.end_row();

                ui.label("Cooldown (sec)")
                    .on_hover_text("Quiet ignore period after the popup closes before motion can trigger a new popup");
                ui.add(egui::DragValue::new(&mut self.cfg.popup.cooldown_seconds).range(0..=60));
                ui.end_row();
            });

        ui.add_space(10.0);
        ui.checkbox(
            &mut self.cfg.popup.extend_on_motion,
            "Extend timer while motion continues",
        )
        .on_hover_text("Resets the auto-close countdown if someone keeps moving inside a detection zone while the popup is open");
        ui.checkbox(
            &mut self.cfg.popup.click_through,
            "Click-through & non-focusable popup",
        )
        .on_hover_text("Prevents the popup from stealing keyboard focus and lets mouse clicks pass straight through to windows underneath");
        ui.checkbox(&mut self.cfg.popup.fade_enabled, "Fade in / out")
            .on_hover_text("Smoothly fades the popup window in when triggered and out when closing");
    }

    fn render_input_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.cfg.stream.mode, SourceMode::Rtsp, "RTSP Camera");
            ui.radio_value(&mut self.cfg.stream.mode, SourceMode::Webcam, "Webcam");
            ui.radio_value(&mut self.cfg.stream.mode, SourceMode::VideoFile, "Video File");
        });
        ui.add_space(10.0);

        match self.cfg.stream.mode {
            SourceMode::Rtsp => {
                egui::Grid::new("rtsp_opts_grid")
                    .num_columns(2)
                    .spacing([18.0, 10.0])
                    .show(ui, |ui| {
                        ui.label("Stream Mode")
                            .on_hover_text("Dual-Stream LOD uses the light sub-stream for monitoring and upgrades popups to main. Single Main keeps the 1080p main stream always warm for instant HD everywhere (uses slightly more CPU/RAM, 1 connection total).");
                        ui.horizontal(|ui| {
                            ui.radio_value(
                                &mut self.cfg.stream.rtsp_mode,
                                RtspMode::DualLod,
                                "Dual-Stream LOD",
                            );
                            ui.radio_value(
                                &mut self.cfg.stream.rtsp_mode,
                                RtspMode::SingleMain,
                                "Single Main Stream",
                            );
                        });
                        ui.end_row();

                        ui.label("Transport")
                            .on_hover_text("UDP usually connects faster on local Wi-Fi/LAN; switch to TCP if you see corrupted frames or packet loss.");
                        ui.horizontal(|ui| {
                            ui.radio_value(
                                &mut self.cfg.stream.rtsp_transport,
                                RtspTransport::Udp,
                                "UDP (faster)",
                            );
                            ui.radio_value(
                                &mut self.cfg.stream.rtsp_transport,
                                RtspTransport::Tcp,
                                "TCP (reliable)",
                            );
                        });
                        ui.end_row();

                        ui.label("Timeout (sec)")
                            .on_hover_text("Seconds without RTSP packets before treating the camera as disconnected");
                        ui.add(
                            egui::DragValue::new(&mut self.cfg.stream.stream_timeout_seconds)
                                .range(3..=60),
                        );
                        ui.end_row();

                        ui.label("Notify after fails")
                            .on_hover_text("How many consecutive failed reconnect attempts before showing a Windows tray notification");
                        ui.add(
                            egui::DragValue::new(&mut self.cfg.stream.reconnect_notify_after)
                                .range(1..=20),
                        );
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.label("Sub-Stream URL (background monitoring in Dual-Stream LOD):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.stream.rtsp_sub_url)
                        .desired_width(f32::INFINITY),
                );
                ui.label("Main-Stream URL (popup display, or always-on in Single Main mode):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.stream.rtsp_main_url)
                        .desired_width(f32::INFINITY),
                );
            }
            SourceMode::Webcam => {
                ui.horizontal(|ui| {
                    ui.label("Camera Device:");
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
                            ui.selectable_value(
                                &mut self.cfg.stream.webcam_device,
                                dev.clone(),
                                dev,
                            );
                        }
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.stream.webcam_device)
                        .desired_width(f32::INFINITY),
                );
            }
            SourceMode::VideoFile => {
                ui.label("Video File Path (loops for testing):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.stream.video_file_path)
                        .desired_width(f32::INFINITY),
                );
            }
        }
    }

    fn render_tuning_tab(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().slider_width = 240.0;
        egui::Grid::new("tuning_grid")
            .num_columns(2)
            .spacing([20.0, 12.0])
            .show(ui, |ui| {
                ui.label("Check FPS")
                    .on_hover_text("How many frames per second are analyzed for motion (higher = faster reaction, slightly more CPU)");
                ui.add(egui::DragValue::new(&mut self.cfg.detection.check_fps).range(1..=30));
                ui.end_row();

                ui.label("Persistence (frames)")
                    .on_hover_text("Number of consecutive frames a zone must show change before triggering. Filters 1-frame flickers like falling rain streaks or bugs.");
                ui.add(
                    egui::DragValue::new(&mut self.cfg.detection.min_consecutive_hits).range(1..=10),
                );
                ui.end_row();

                ui.label("Pixel Diff Threshold")
                    .on_hover_text("Minimum brightness change (0-255) for a single pixel to count as changed. Higher ignores subtle compression noise.");
                ui.add(egui::Slider::new(
                    &mut self.cfg.detection.pixel_diff_threshold,
                    5..=80,
                ));
                ui.end_row();

                ui.label("Min Zone Change %")
                    .on_hover_text("Percentage of a zone's pixels that must change together to count as a motion hit.");
                let mut pct = self.cfg.detection.min_changed_ratio * 100.0;
                if ui.add(egui::Slider::new(&mut pct, 0.5..=50.0).suffix("%")).changed() {
                    self.cfg.detection.min_changed_ratio = pct / 100.0;
                }
                ui.end_row();

                ui.label("Global Scene Guard %")
                    .on_hover_text("Higher = stricter. Compares pixels OUTSIDE all zones to ignore whole-frame events like camera shake, palm covering lens, headlights, or lightning.");
                let mut guard_strength =
                    ((1.0 - self.cfg.detection.global_flash_threshold) * 100.0).clamp(5.0, 95.0);
                if ui
                    .add(egui::Slider::new(&mut guard_strength, 5.0..=95.0).suffix("%"))
                    .changed()
                {
                    self.cfg.detection.global_flash_threshold =
                        (1.0 - guard_strength / 100.0).clamp(0.05, 0.95);
                }
                ui.end_row();
            });
    }

    fn render_ffmpeg_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        accent_btn: impl Fn(&str) -> egui::Button<'static>,
    ) {
        ui.label("Executable path (auto-detected from PATH if blank):");
        ui.add(
            egui::TextEdit::singleline(&mut self.cfg.paths.ffmpeg_path)
                .desired_width(f32::INFINITY),
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.downloading_ffmpeg, accent_btn("Download FFmpeg"))
                .clicked()
            {
                self.start_ffmpeg_download(ctx);
            }
            if ui.button("Open FFmpeg Website").clicked() {
                let _ = Command::new("cmd")
                    .creation_flags(CREATE_NO_WINDOW)
                    .args(["/C", "start", "", "https://www.gyan.dev/ffmpeg/builds/"])
                    .spawn();
            }
        });
        if !self.ffmpeg_dl_status.is_empty() {
            ui.add_space(6.0);
            ui.label(&self.ffmpeg_dl_status);
        }
    }

    fn render_system_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("UI Scale:");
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
            if ui.button("Reset").clicked() {
                self.cfg.ui.scale = DEFAULT_UI_SCALE;
                ctx.set_zoom_factor(self.cfg.ui.scale);
            }
        });
        ui.add_space(8.0);
        ui.checkbox(&mut self.start_with_windows, "Start GateWatch with Windows");
    }
}

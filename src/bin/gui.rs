//! OA1 图形界面（egui/eframe）

use eframe::egui;
use egui::{Color32, RichText};
use hidapi::HidApi;
use oa1::atk;
use oa1::download::{self, Manifest};
use oa1::firmware;
use oa1::protocol::{self, app};
use oa1::snapshot::{self, CableType, CollectReport};
use oa1::transport::{recv_matching, HidTransport, Transport};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

fn load_app_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../../assets/icon_1_64x64.png");
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([640.0, 620.0])
        .with_min_inner_size([640.0, 500.0])
        .with_max_inner_size([640.0, 1200.0])
        .with_title("ATK-OA1 线阻测量");
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "ATK-OA1",
        options,
        Box::new(|cc| Ok(Box::new(GuiApp::new(cc)))),
    )
}

// 颜色（对齐参考界面）
const BG: Color32 = Color32::from_rgb(10, 12, 16);
const CARD: Color32 = Color32::from_rgb(30, 33, 42);
const CARD_BORDER: Color32 = Color32::from_rgb(52, 56, 70);
const BTN_GRAY: Color32 = Color32::from_rgb(92, 102, 122);
const ORANGE: Color32 = Color32::from_rgb(245, 130, 20);
const YELLOW: Color32 = Color32::from_rgb(245, 175, 25);
const BLUE: Color32 = Color32::from_rgb(30, 130, 240);
const OFFGRAY: Color32 = Color32::from_rgb(58, 62, 74);
const LINE_OFF_BG: Color32 = Color32::from_rgb(108, 112, 126);
const LINE_OFF_TEXT: Color32 = Color32::from_rgb(20, 22, 28);
const TEXT_LIGHT: Color32 = Color32::from_rgb(215, 218, 228);
const MUTED: Color32 = Color32::from_rgb(155, 160, 174);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Info,
    Upgrade,
    Calibration,
}

#[derive(Clone)]
struct DeviceItem {
    vid: u16,
    pid: u16,
    label: String,
}

enum UiToWorker {
    Scan,
    Connect { vid: u16, pid: u16 },
    Disconnect,
    PickFile,
    FetchManifest { locale: String },
    Upgrade {
        vid: Option<(u16, u16)>,
        remote: bool,
        fw_path: String,
        locale: String,
    },
    Calibrate {
        cmd: u8,
        vbus: u16,
        gbus: u16,
    },
    RestoreFactory,
}

enum WorkerToUi {
    Devices(Vec<DeviceItem>),
    Connected { ok: bool, msg: String },
    DevInfo { fw_ver: u8, hw_ver: u8, mode: u8 },
    Snapshot(CollectReport),
    FilePicked(String),
    ManifestLoaded(Manifest),
    UpgradeProgress(f32),
    UpgradeDone { ok: bool, msg: String },
    Log(String),
}

struct GuiApp {
    tab: Tab,
    devices: Vec<DeviceItem>,
    selected: usize,
    connected: bool,
    busy: bool,
    // 快照
    vbus: Option<u16>,
    gbus: Option<u16>,
    total: Option<u32>,
    over_range: bool,
    cable_name: String,
    lines: [bool; 6],
    // 版本
    fw_ver: Option<u8>,
    hw_ver: Option<u8>,
    mode: Option<u8>,
    // 升级
    remote: bool,
    fw_path: String,
    progress: f32,
    latest_ver: String,
    manifest: Option<Manifest>,
    // 校准
    cc_vbus: String,
    cc_gbus: String,
    ac_vbus: String,
    ac_gbus: String,
    // 日志
    log: Vec<String>,
    // 后台线程通信
    tx: Sender<UiToWorker>,
    rx: Receiver<WorkerToUi>,
}

impl GuiApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        setup_fonts(&cc.egui_ctx);
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.window_fill = CARD;
        visuals.override_text_color = Some(Color32::from_rgb(220, 222, 232));
        cc.egui_ctx.set_visuals(visuals);
        let mut style = (*cc.egui_ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
        style.spacing.button_padding = egui::vec2(8.0, 3.0);
        style.spacing.interact_size.y = 22.0;
        cc.egui_ctx.set_style(style);

        let (tx_ui, rx_worker) = mpsc::channel();
        let (tx_worker, rx_ui) = mpsc::channel();
        let ctx = cc.egui_ctx.clone();
        thread::spawn(move || worker_loop(rx_worker, tx_worker, ctx));

        let devices = scan_devices();
        let _ = tx_ui.send(UiToWorker::FetchManifest {
            locale: "cn".into(),
        });

        Self {
            tab: Tab::Info,
            devices,
            selected: 0,
            connected: false,
            busy: false,
            vbus: None,
            gbus: None,
            total: None,
            over_range: false,
            cable_name: "-".into(),
            lines: [false; 6],
            fw_ver: None,
            hw_ver: None,
            mode: None,
            remote: false,
            fw_path: String::new(),
            progress: 0.0,
            latest_ver: "V1.1".into(),
            manifest: None,
            cc_vbus: String::new(),
            cc_gbus: String::new(),
            ac_vbus: String::new(),
            ac_gbus: String::new(),
            log: vec!["界面已启动".into()],
            tx: tx_ui,
            rx: rx_ui,
        }
    }

    fn push_log(&mut self, s: impl Into<String>) {
        self.log.push(s.into());
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }

    fn clear_device_data(&mut self) {
        self.vbus = None;
        self.gbus = None;
        self.total = None;
        self.over_range = false;
        self.cable_name = "-".into();
        self.lines = [false; 6];
        self.fw_ver = None;
        self.hw_ver = None;
        self.mode = None;
    }

    fn poll_worker(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerToUi::Devices(list) => {
                    let count = list.len();
                    self.devices = list;
                    if self.selected >= self.devices.len() {
                        self.selected = 0;
                    }
                    self.push_log(format!("扫描到 {} 个设备", count));
                }
                WorkerToUi::Connected { ok, msg } => {
                    self.connected = ok;
                    if !ok {
                        self.clear_device_data();
                    }
                    self.push_log(msg);
                }
                WorkerToUi::DevInfo {
                    fw_ver,
                    hw_ver,
                    mode,
                } => {
                    self.fw_ver = Some(fw_ver);
                    self.hw_ver = Some(hw_ver);
                    self.mode = Some(mode);
                }
                WorkerToUi::Snapshot(r) => {
                    self.vbus = Some(r.vbus_mohm);
                    self.gbus = Some(r.gbus_mohm);
                    self.over_range = r.total_mohm().is_none();
                    self.total = r.total_mohm();
                    self.cable_name = match r.cable_type {
                        CableType::Ac => "A-C".into(),
                        CableType::Cc => "C-C".into(),
                        CableType::Unknown(_) => "-".into(),
                    };
                    self.lines = r.line_states();
                }
                WorkerToUi::FilePicked(path) => {
                    self.fw_path = path;
                }
                WorkerToUi::ManifestLoaded(m) => {
                    self.latest_ver = m.latest_version.clone();
                    self.manifest = Some(m);
                }
                WorkerToUi::UpgradeProgress(p) => {
                    self.progress = p.clamp(0.0, 1.0);
                }
                WorkerToUi::UpgradeDone { ok, msg } => {
                    self.busy = false;
                    if ok {
                        self.progress = 1.0;
                    }
                    self.push_log(msg);
                }
                WorkerToUi::Log(s) => {
                    self.push_log(s);
                }
            }
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(
                egui::Image::new(egui::include_image!("../../assets/icon_4_292x64.png"))
                    .max_height(20.0),
            );
            ui.add_space(6.0);
            ui.label(RichText::new("www.alientek.com").size(13.0).color(MUTED));
            ui.label(RichText::new("V1.0.3").size(12.0).color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new("中").size(14.0));
            });
        });
    }

    fn device_bar(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("设备选择")
                            .strong()
                            .size(16.0)
                            .color(Color32::WHITE),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let cur = self
                            .devices
                            .get(self.selected)
                            .map(|d| d.label.clone())
                            .unwrap_or_else(|| "未发现设备".into());
                        egui::ComboBox::from_id_salt("dev_sel")
                            .width(290.0)
                            .selected_text(cur)
                            .show_ui(ui, |ui| {
                                for i in 0..self.devices.len() {
                                    let label = self.devices[i].label.clone();
                                    ui.selectable_value(&mut self.selected, i, label);
                                }
                            });
                        let conn_img = if self.connected {
                            egui::include_image!("../../assets/icon_2_25x25.png")
                        } else {
                            egui::include_image!("../../assets/icon_3_25x25.png")
                        };
                        let conn_btn = egui::ImageButton::new(
                            egui::Image::new(conn_img).fit_to_exact_size(egui::vec2(24.0, 24.0)),
                        )
                        .frame(false);
                        if ui
                            .add_enabled(!self.busy, conn_btn)
                            .on_hover_text(if self.connected { "断开" } else { "连接" })
                            .clicked()
                        {
                            if self.connected {
                                let _ = self.tx.send(UiToWorker::Disconnect);
                            } else if let Some(dev) = self.devices.get(self.selected) {
                                let _ = self.tx.send(UiToWorker::Connect {
                                    vid: dev.vid,
                                    pid: dev.pid,
                                });
                            } else {
                                self.push_log("未发现可连接设备");
                            }
                        }
                        let refresh_btn = egui::ImageButton::new(
                            egui::Image::new(egui::include_image!("../../assets/icon_7_25x25.png"))
                                .fit_to_exact_size(egui::vec2(24.0, 24.0)),
                        )
                        .frame(false);
                        if ui
                            .add_enabled(!self.busy, refresh_btn)
                            .on_hover_text("刷新设备")
                            .clicked()
                        {
                            let _ = self.tx.send(UiToWorker::Scan);
                        }
                    });
                });

                // 使用 Align::Min 避免在 CentralPanel 中垂直居中占满剩余高度导致下方空白
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    let m = match self.mode {
                        Some(0) => "APP",
                        Some(1) => "BOOT",
                        _ => "-",
                    };
                    egui::Frame::none()
                        .stroke(egui::Stroke::new(1.0_f32, CARD_BORDER))
                        .rounding(egui::Rounding::same(6.0))
                        .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                        .show(ui, |ui| {
                            ui.set_max_width(135.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(format!("固件版本: {}", fmt_ver(self.fw_ver)))
                                        .size(13.0)
                                        .color(TEXT_LIGHT),
                                );
                                ui.label(
                                    RichText::new(format!("硬件版本: {}", fmt_ver(self.hw_ver)))
                                        .size(13.0)
                                        .color(TEXT_LIGHT),
                                );
                                ui.label(
                                    RichText::new(format!("设备状态: {}", m))
                                        .size(13.0)
                                        .color(TEXT_LIGHT),
                                );
                            });
                        });
                });
            });
        });
    }

    fn tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            for (t, name) in [
                (Tab::Info, "功能信息"),
                (Tab::Upgrade, "固件升级"),
                (Tab::Calibration, "校准功能"),
            ] {
                let selected = self.tab == t;
                let text = RichText::new(name)
                    .size(16.0)
                    .strong()
                    .color(if selected { BLUE } else { TEXT_LIGHT });
                let btn = egui::Button::new(text)
                    .fill(CARD)
                    .stroke(egui::Stroke::new(1.0_f32, CARD_BORDER))
                    .rounding(egui::Rounding::same(6.0))
                    .min_size(egui::vec2(120.0, 32.0));
                if ui.add(btn).clicked() {
                    self.tab = t;
                }
            }
        });
    }

    fn info_page(&mut self, ui: &mut egui::Ui) {
        // 线阻值卡片
        card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new("线阻值")
                    .strong()
                    .size(16.0)
                    .color(Color32::WHITE),
            );
            ui.separator();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.add_space(24.0);
                    let ac_sel = self.cable_name == "A-C";
                    let cc_sel = self.cable_name == "C-C";
                    status_badge(
                        ui,
                        "A-C",
                        egui::vec2(130.0, 32.0),
                        15.0,
                        if ac_sel { ORANGE } else { OFFGRAY },
                        Color32::WHITE,
                    );
                    ui.add_space(8.0);
                    status_badge(
                        ui,
                        "C-C",
                        egui::vec2(130.0, 32.0),
                        15.0,
                        if cc_sel { ORANGE } else { OFFGRAY },
                        Color32::WHITE,
                    );
                });
                ui.add_space(16.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "VBUS: {}          GBUS: {}",
                            fmt_mohm(self.vbus),
                            fmt_mohm(self.gbus)
                        ))
                        .strong()
                        .size(18.0)
                        .color(YELLOW),
                    );
                    ui.add_space(4.0);
                    let total = if self.over_range {
                        "0L".into()
                    } else {
                        self.total
                            .map(|v| format!("{:04}", v))
                            .unwrap_or_else(|| "--".into())
                    };
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        &total,
                        0.0,
                        egui::TextFormat {
                            font_id: egui::FontId::proportional(88.0),
                            color: YELLOW,
                            ..Default::default()
                        },
                    );
                    job.append(
                        " mΩ",
                        0.0,
                        egui::TextFormat {
                            font_id: egui::FontId::proportional(40.0),
                            color: YELLOW,
                            ..Default::default()
                        },
                    );
                    ui.label(job);
                });
            });
            ui.add_space(4.0);
        });
        ui.add_space(8.0);
        // 线缆状态卡片
        card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new("线缆状态")
                    .strong()
                    .size(16.0)
                    .color(Color32::WHITE),
            );
            ui.separator();
            ui.add_space(8.0);
            let spacing = 12.0;
            let btn_w = ((ui.available_width() - spacing * 2.0) / 3.0).max(100.0);
            egui::Grid::new("lines")
                .num_columns(3)
                .spacing([spacing, spacing])
                .show(ui, |ui| {
                    for i in 0..6 {
                        let on = self.lines[i];
                        let (fill, txt_col) = if on {
                            (BLUE, Color32::WHITE)
                        } else {
                            (LINE_OFF_BG, LINE_OFF_TEXT)
                        };
                        status_badge(
                            ui,
                            snapshot::LINE_NAMES[i],
                            egui::vec2(btn_w, 36.0),
                            16.0,
                            fill,
                            txt_col,
                        );
                        if (i % 3) == 2 {
                            ui.end_row();
                        }
                    }
                });
            ui.add_space(4.0);
        });
    }

    fn upgrade_page(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                if custom_radio(ui, self.remote, "远端") {
                    self.remote = true;
                }
                ui.add_space(20.0);
                if custom_radio(ui, !self.remote, "本地") {
                    self.remote = false;
                }
            });
            ui.separator();
            ui.add_space(24.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 28.0;
                ui.add_enabled(
                    !self.remote && !self.busy,
                    egui::TextEdit::singleline(&mut self.fw_path)
                        .desired_width(350.0)
                        .vertical_align(egui::Align::Center)
                        .hint_text("固件路径 .atk"),
                );
                if ui
                    .add_enabled(
                        !self.remote && !self.busy,
                        egui::Button::new(RichText::new("打开文件").color(Color32::WHITE))
                            .fill(BTN_GRAY)
                            .min_size(egui::vec2(88.0, 28.0)),
                    )
                    .clicked()
                {
                    let _ = self.tx.send(UiToWorker::PickFile);
                }
                if ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new(RichText::new("开始升级").color(Color32::WHITE))
                            .fill(BTN_GRAY)
                            .min_size(egui::vec2(88.0, 28.0)),
                    )
                    .clicked()
                {
                    if !self.remote && self.fw_path.trim().is_empty() {
                        self.push_log("请先选择本地固件文件 (.atk)");
                    } else if let Some(dev) = self.devices.get(self.selected) {
                        self.busy = true;
                        self.progress = 0.0;
                        let _ = self.tx.send(UiToWorker::Upgrade {
                            vid: Some((dev.vid, dev.pid)),
                            remote: self.remote,
                            fw_path: self.fw_path.clone(),
                            locale: "cn".into(),
                        });
                    } else {
                        self.push_log("未发现可升级设备");
                    }
                }
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::ProgressBar::new(self.progress)
                        .desired_width(380.0)
                        .fill(BLUE),
                );
                ui.label(
                    RichText::new(format!("{}%", (self.progress * 100.0) as i32))
                        .color(TEXT_LIGHT),
                );
                ui.add_space(8.0);
                ui.label(RichText::new(format!("最新版本: {}", self.latest_ver)).color(BLUE));
            });
            ui.add_space(4.0);
        });
        ui.add_space(8.0);
        card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(format!("最新版本: {}", self.latest_ver))
                    .size(16.0)
                    .color(TEXT_LIGHT),
            );
            ui.add_space(8.0);
            if let Some(m) = &self.manifest {
                for r in &m.releases {
                    ui.label(RichText::new(format!("{}  {}", r.version, r.date)).color(TEXT_LIGHT));
                    for c in &r.changes {
                        ui.label(RichText::new(format!("- {}", c)).color(MUTED));
                    }
                    ui.add_space(6.0);
                }
            } else {
                ui.label(RichText::new("V1.1  2026-07-21").color(TEXT_LIGHT));
                for c in [
                    "- 1, 修复部分AC线测量值偏小的问题",
                    "- 2, 修复部分线测量一直为0Ω的问题",
                    "- 3, VBUS和GBUS测量量程增加到2.4Ω",
                    "- 4, 线阻测量超量程显示0L（需用V1.0.3上位机）",
                ] {
                    ui.label(RichText::new(c).color(MUTED));
                }
                ui.add_space(6.0);
                ui.label(RichText::new("V1.0  2026-06-23").color(TEXT_LIGHT));
                ui.label(RichText::new("- 初始固件版本").color(MUTED));
            }
        });
    }

    fn calibration_page(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            self.calib_row(ui, "CC 线校准", true);
            ui.add_space(8.0);
            self.calib_row(ui, "AC 线校准", false);
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        self.connected && !self.busy,
                        egui::Button::new(RichText::new("恢复出厂").color(Color32::WHITE))
                            .fill(BTN_GRAY)
                            .min_size(egui::vec2(140.0, 28.0)),
                    )
                    .clicked()
                {
                    let _ = self.tx.send(UiToWorker::RestoreFactory);
                }
            });
        });
    }

    fn calib_row(&mut self, ui: &mut egui::Ui, title: &str, cc: bool) {
        ui.label(
            RichText::new(title)
                .strong()
                .size(16.0)
                .color(Color32::WHITE),
        );
        ui.separator();
        ui.add_space(6.0);
        let mut send_vals: Option<(String, String)> = None;
        {
            let (vbus, gbus) = if cc {
                (&mut self.cc_vbus, &mut self.cc_gbus)
            } else {
                (&mut self.ac_vbus, &mut self.ac_gbus)
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 28.0;
                ui.label(RichText::new("VBUS").color(TEXT_LIGHT));
                ui.add(
                    egui::TextEdit::singleline(vbus)
                        .desired_width(130.0)
                        .horizontal_align(egui::Align::Center)
                        .vertical_align(egui::Align::Center)
                        .hint_text("仅整数 <= 1200"),
                );
                ui.label(RichText::new("mΩ").color(TEXT_LIGHT));
                ui.add_space(8.0);
                ui.label(RichText::new("GBUS").color(TEXT_LIGHT));
                ui.add(
                    egui::TextEdit::singleline(gbus)
                        .desired_width(130.0)
                        .horizontal_align(egui::Align::Center)
                        .vertical_align(egui::Align::Center)
                        .hint_text("仅整数 <= 1200"),
                );
                ui.label(RichText::new("mΩ").color(TEXT_LIGHT));
                ui.add_space(8.0);
                if ui
                    .add_enabled(
                        self.connected && !self.busy,
                        egui::Button::new(RichText::new("发送").color(Color32::WHITE))
                            .fill(BTN_GRAY)
                            .min_size(egui::vec2(90.0, 28.0)),
                    )
                    .clicked()
                {
                    send_vals = Some((vbus.clone(), gbus.clone()));
                }
            });
        }
        if let Some((v_str, g_str)) = send_vals {
            let label = if cc { "CC" } else { "AC" };
            match (v_str.trim().parse::<u16>(), g_str.trim().parse::<u16>()) {
                (Ok(v), Ok(g)) if v <= 1200 && g <= 1200 => {
                    let cmd = if cc { app::CALIB_CC } else { app::CALIB_AC };
                    let _ = self.tx.send(UiToWorker::Calibrate {
                        cmd,
                        vbus: v,
                        gbus: g,
                    });
                }
                _ => {
                    self.push_log(format!("{} 校准参数无效：请输入 0~1200 的整数", label));
                }
            }
        }
    }
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker();

        egui::TopBottomPanel::top("top")
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::symmetric(10.0, 6.0)))
            .show(ctx, |ui| self.top_bar(ui));

        egui::TopBottomPanel::bottom("log")
            .resizable(true)
            .default_height(64.0)
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::same(8.0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                    for l in &self.log {
                        ui.label(RichText::new(l).size(12.0).color(MUTED));
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::same(8.0)))
            .show(ctx, |ui| {
                self.device_bar(ui);
                ui.add_space(6.0);
                self.tabs(ui);
                ui.add_space(6.0);
                let tab = self.tab;
                egui::ScrollArea::vertical().show(ui, |ui| match tab {
                    Tab::Info => self.info_page(ui),
                    Tab::Upgrade => self.upgrade_page(ui),
                    Tab::Calibration => self.calibration_page(ui),
                });
            });
    }
}

fn worker_loop(rx: Receiver<UiToWorker>, tx: Sender<WorkerToUi>, ctx: egui::Context) {
    let mut transport: Option<HidTransport> = None;
    let mut connected_id: Option<(u16, u16)> = None;
    let mut mode: Option<u8> = None;
    let mut last_poll = Instant::now();

    let notify = || ctx.request_repaint();

    loop {
        // 有连接且在 APP 模式时，周期性读取实时快照
        let timeout = if transport.is_some() {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(200)
        };

        match rx.recv_timeout(timeout) {
            Ok(cmd) => match cmd {
                UiToWorker::Scan => {
                    let list = scan_devices();
                    let _ = tx.send(WorkerToUi::Devices(list));
                    notify();
                }
                UiToWorker::Connect { vid, pid } => {
                    transport = None;
                    connected_id = None;
                    mode = None;
                    match HidApi::new()
                        .map_err(anyhow::Error::from)
                        .and_then(|api| HidTransport::open(&api, vid, pid))
                    {
                        Ok(mut t) => {
                            let name = t.name().to_string();
                            if let Ok(info) = firmware::read_app_devinfo(&mut t) {
                                mode = Some(info.mode);
                                let _ = tx.send(WorkerToUi::DevInfo {
                                    fw_ver: info.fw_version,
                                    hw_ver: info.hw_version,
                                    mode: info.mode,
                                });
                            } else if let Ok(info) = firmware::read_devinfo(&mut t) {
                                mode = Some(1);
                                let _ = tx.send(WorkerToUi::DevInfo {
                                    fw_ver: info.fw_version,
                                    hw_ver: info.hw_version,
                                    mode: 1,
                                });
                            }
                            transport = Some(t);
                            connected_id = Some((vid, pid));
                            let _ = tx.send(WorkerToUi::Connected {
                                ok: true,
                                msg: format!("已连接: {}", name),
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(WorkerToUi::Connected {
                                ok: false,
                                msg: format!("连接失败: {}", e),
                            });
                        }
                    }
                    notify();
                }
                UiToWorker::Disconnect => {
                    transport = None;
                    connected_id = None;
                    mode = None;
                    let _ = tx.send(WorkerToUi::Connected {
                        ok: false,
                        msg: "已断开连接".into(),
                    });
                    notify();
                }
                UiToWorker::PickFile => {
                    if let Some(path) = pick_atk_file() {
                        let _ = tx.send(WorkerToUi::FilePicked(path));
                        notify();
                    }
                }
                UiToWorker::FetchManifest { locale } => {
                    if let Ok((m, _)) = download::fetch_manifest(&locale, true) {
                        let _ = tx.send(WorkerToUi::ManifestLoaded(m));
                        notify();
                    }
                }
                UiToWorker::Upgrade {
                    vid,
                    remote,
                    fw_path,
                    locale,
                } => {
                    let was_connected = connected_id;
                    // 释放已有句柄，避免与升级流程竞争 HID 设备
                    transport = None;

                    let res = (|| -> anyhow::Result<String> {
                        let (v, p) = vid.ok_or_else(|| anyhow::anyhow!("未选择设备"))?;
                        let _ = tx.send(WorkerToUi::UpgradeProgress(0.05));
                        notify();

                        let bytes = if remote {
                            let _ = tx.send(WorkerToUi::Log("正在获取在线固件列表...".into()));
                            notify();
                            let (m, _) = download::fetch_manifest(&locale, true)?;
                            let _ = tx.send(WorkerToUi::ManifestLoaded(m.clone()));
                            let _ = tx.send(WorkerToUi::UpgradeProgress(0.15));
                            let _ = tx.send(WorkerToUi::Log(format!(
                                "正在下载固件 {}...",
                                m.latest_version
                            )));
                            notify();
                            let (b, _) = download::fetch_firmware(&m, &locale, true)?;
                            b
                        } else {
                            let _ = tx.send(WorkerToUi::Log(format!("读取本地固件: {}", fw_path)));
                            notify();
                            std::fs::read(&fw_path)?
                        };

                        let atk_file = atk::AtkFile::parse(&bytes)?;
                        let _ = tx.send(WorkerToUi::UpgradeProgress(0.25));
                        notify();

                        let info = firmware::upgrade_with_progress(
                            v,
                            p,
                            &atk_file,
                            &|msg| {
                                let _ = tx.send(WorkerToUi::Log(msg.to_string()));
                                notify();
                            },
                            &|pct| {
                                let _ = tx.send(WorkerToUi::UpgradeProgress(pct));
                                notify();
                            },
                        )?;
                        let _ = tx.send(WorkerToUi::DevInfo {
                            fw_ver: info.fw_version,
                            hw_ver: info.hw_version,
                            mode: 0,
                        });
                        Ok(format!(
                            "升级完成！当前固件版本: V{}.{}",
                            info.fw_version / 10,
                            info.fw_version % 10
                        ))
                    })();

                    match res {
                        Ok(msg) => {
                            let _ = tx.send(WorkerToUi::UpgradeDone { ok: true, msg });
                        }
                        Err(e) => {
                            let _ = tx.send(WorkerToUi::UpgradeDone {
                                ok: false,
                                msg: format!("升级失败: {}", e),
                            });
                        }
                    }

                    // 如果升级前处于连接状态，尝试重连
                    if let Some((v, p)) = was_connected {
                        if let Ok(api) = HidApi::new() {
                            if let Ok(t) = HidTransport::open(&api, v, p) {
                                transport = Some(t);
                                mode = Some(0);
                            }
                        }
                    }
                    notify();
                }
                UiToWorker::Calibrate { cmd, vbus, gbus } => {
                    if let Some(t) = transport.as_mut() {
                        let ch = if cmd == app::CALIB_CC { "CC" } else { "AC" };
                        let mut data = Vec::with_capacity(5);
                        data.push(0u8); // 用户校准
                        data.extend_from_slice(&vbus.to_le_bytes());
                        data.extend_from_slice(&gbus.to_le_bytes());
                        let frame = protocol::build_app_frame(cmd, &data);
                        let res = t
                            .send(&frame)
                            .and_then(|_| recv_matching(t, cmd, Duration::from_millis(2000)));
                        match res {
                            Ok(resp) => match protocol::parse_app_response(&resp) {
                                Some((c, _)) if c == cmd => {
                                    let _ = tx.send(WorkerToUi::Log(format!(
                                        "{} 校准成功：VBUS={} mΩ, GBUS={} mΩ",
                                        ch, vbus, gbus
                                    )));
                                }
                                _ => {
                                    let _ = tx.send(WorkerToUi::Log(format!(
                                        "{} 校准响应异常",
                                        ch
                                    )));
                                }
                            },
                            Err(e) => {
                                let _ = tx.send(WorkerToUi::Log(format!("{} 校准失败: {}", ch, e)));
                            }
                        }
                        notify();
                    }
                }
                UiToWorker::RestoreFactory => {
                    if let Some(t) = transport.as_mut() {
                        let frame = protocol::build_app_frame(app::RESTORE_FACTORY, &[0x01]);
                        let res = t.send(&frame).and_then(|_| {
                            recv_matching(t, app::RESTORE_FACTORY, Duration::from_millis(2000))
                        });
                        match res {
                            Ok(resp) => match protocol::parse_app_response(&resp) {
                                Some((c, _)) if c == app::RESTORE_FACTORY => {
                                    let _ = tx.send(WorkerToUi::Log("已恢复出厂校准".into()));
                                }
                                _ => {
                                    let _ = tx.send(WorkerToUi::Log("恢复出厂响应异常".into()));
                                }
                            },
                            Err(e) => {
                                let _ = tx.send(WorkerToUi::Log(format!("恢复出厂失败: {}", e)));
                            }
                        }
                        notify();
                    }
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if let Some(t) = transport.as_mut() {
            if mode == Some(0) && last_poll.elapsed() >= Duration::from_millis(200) {
                last_poll = Instant::now();
                let frame = protocol::build_app_frame(app::COLLECT_REPORT, &[]);
                match t
                    .send(&frame)
                    .and_then(|_| recv_matching(t, app::COLLECT_REPORT, Duration::from_millis(400)))
                {
                    Ok(resp) => {
                        if let Some((cmd, data)) = protocol::parse_app_response(&resp) {
                            if cmd == app::COLLECT_REPORT {
                                if let Some(report) = CollectReport::parse(data) {
                                    let _ = tx.send(WorkerToUi::Snapshot(report));
                                    notify();
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        // 若设备断开或句柄失效，自动退出连接态
                        if msg.contains("HID") || msg.contains("设备") {
                            transport = None;
                            connected_id = None;
                            mode = None;
                            let _ = tx.send(WorkerToUi::Connected {
                                ok: false,
                                msg: format!("设备连接中断: {}", msg),
                            });
                            notify();
                        }
                    }
                }
            }
        }
    }
}

fn pick_atk_file() -> Option<String> {
    rfd::FileDialog::new()
        .add_filter("ATK Firmware", &["atk"])
        .pick_file()
        .map(|p| p.to_string_lossy().into_owned())
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for path in [
        // Windows
        "C:/Windows/Fonts/simhei.ttf",
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/simsun.ttc",
        // macOS
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/System/Library/Fonts/Supplemental/Songti.ttc",
        // Linux
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ] {
        if let Ok(data) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(data).into());
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts
                    .families
                    .entry(fam)
                    .or_default()
                    .insert(0, "cjk".to_owned());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
}

fn scan_devices() -> Vec<DeviceItem> {
    match HidApi::new() {
        Ok(api) => HidTransport::list(&api)
            .into_iter()
            .filter_map(|(vid, pid, product, _serial)| {
                let p = product.as_str();
                if p.contains("ATK") || p.contains("OA1") || vid == 0x36B7 {
                    let name = if p.is_empty() { "ATK-OA1" } else { p };
                    Some(DeviceItem {
                        vid,
                        pid,
                        label: format!("{} ({:04X}:{:04X})", name, vid, pid),
                    })
                } else {
                    None
                }
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn fmt_ver(v: Option<u8>) -> String {
    match v {
        Some(b) => format!("V{}.{}", b / 10, b % 10),
        None => "-".into(),
    }
}

fn status_badge(
    ui: &mut egui::Ui,
    text: &str,
    size: egui::Vec2,
    font_size: f32,
    fill: Color32,
    text_color: Color32,
) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, 6.0, fill);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(font_size),
        text_color,
    );
}

fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0_f32, CARD_BORDER))
        .rounding(egui::Rounding::same(8.0))
        .inner_margin(egui::Margin::same(12.0))
}

fn custom_radio(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
        let center = rect.center();
        if selected {
            ui.painter().circle_filled(center, 7.0, Color32::WHITE);
        } else {
            ui.painter()
                .circle_stroke(center, 6.5, egui::Stroke::new(2.0_f32, Color32::WHITE));
        }
        let lbl = ui.add(
            egui::Label::new(
                RichText::new(label)
                    .strong()
                    .size(15.0)
                    .color(Color32::WHITE),
            )
            .sense(egui::Sense::click()),
        );
        if resp.clicked() || lbl.clicked() {
            clicked = true;
        }
    });
    clicked
}

fn fmt_mohm(v: Option<u16>) -> String {
    match v {
        Some(x) if x == snapshot::OVER_RANGE => "0L".into(),
        Some(x) => format!("{:04}mΩ", x),
        None => "--".into(),
    }
}

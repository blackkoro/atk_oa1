//! OA1 图形界面（egui/eframe）

use eframe::egui;
use egui::{Color32, RichText};

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 720.0])
            .with_min_inner_size([720.0, 560.0])
            .with_title("ATK-OA1 线阻测量"),
        ..Default::default()
    };
    eframe::run_native(
        "ATK-OA1",
        options,
        Box::new(|cc| Ok(Box::new(GuiApp::new(cc)))),
    )
}

// 颜色
const BG: Color32 = Color32::from_rgb(26, 28, 36);
const CARD: Color32 = Color32::from_rgb(36, 39, 50);
const ORANGE: Color32 = Color32::from_rgb(245, 152, 40);
const YELLOW: Color32 = Color32::from_rgb(250, 198, 56);
const BLUE: Color32 = Color32::from_rgb(52, 122, 226);
const OFFGRAY: Color32 = Color32::from_rgb(74, 77, 90);
const MUTED: Color32 = Color32::from_rgb(150, 154, 168);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Info,
    Upgrade,
    Calibration,
}

const LINE_NAMES: [&str; 6] = ["DP", "DM", "CC1", "CC2", "SBU1", "SBU2"];

struct GuiApp {
    tab: Tab,
    devices: Vec<String>,
    selected: usize,
    connected: bool,
    // 快照
    vbus: Option<u16>,
    gbus: Option<u16>,
    total: Option<u32>,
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
    // 校准
    cc_vbus: String,
    cc_gbus: String,
    ac_vbus: String,
    ac_gbus: String,
    // 日志
    log: Vec<String>,
}

impl GuiApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.window_fill = CARD;
        visuals.override_text_color = Some(Color32::from_rgb(220, 222, 232));
        cc.egui_ctx.set_visuals(visuals);

        // 扫描设备（简单填充）
        let devices = scan_devices();

        Self {
            tab: Tab::Info,
            devices,
            selected: 0,
            connected: false,
            vbus: None,
            gbus: None,
            total: None,
            cable_name: "-".into(),
            lines: [false; 6],
            fw_ver: None,
            hw_ver: None,
            mode: None,
            remote: false,
            fw_path: String::new(),
            progress: 0.0,
            latest_ver: "V1.1".into(),
            cc_vbus: String::new(),
            cc_gbus: String::new(),
            ac_vbus: String::new(),
            ac_gbus: String::new(),
            log: vec!["界面已启动".into()],
        }
    }

    fn push_log(&mut self, s: impl Into<String>) {
        self.log.push(s.into());
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("◉ 正点原子").strong().size(20.0).color(Color32::WHITE));
            ui.add_space(8.0);
            ui.label(RichText::new("www.alientek.com").size(13.0).color(MUTED));
            ui.label(RichText::new("V0.1").size(12.0).color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new("中").size(14.0));
            });
        });
    }

    fn device_bar(&mut self, ui: &mut egui::Ui) {
        egui::Frame::none()
            .fill(CARD)
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(12.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("设备选择").strong().size(16.0));
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let cur = self
                                .devices
                                .get(self.selected)
                                .cloned()
                                .unwrap_or_else(|| "未发现设备".into());
                            egui::ComboBox::from_id_salt("dev_sel")
                                .width(280.0)
                                .selected_text(cur)
                                .show_ui(ui, |ui| {
                                    for i in 0..self.devices.len() {
                                        ui.selectable_value(&mut self.selected, i, &self.devices[i]);
                                    }
                                });
                            let conn_txt = if self.connected { "断开" } else { "连接" };
                            if ui.button(conn_txt).clicked() {
                                self.connected = !self.connected;
                                self.push_log(if self.connected { "已连接（占位）" } else { "已断开" });
                            }
                            if ui.button("刷新").clicked() {
                                self.devices = scan_devices();
                                self.push_log(format!("扫描到 {} 个设备", self.devices.len()));
                            }
                        });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                        egui::Frame::none()
                            .stroke(egui::Stroke::new(1.0_f32, OFFGRAY))
                            .rounding(egui::Rounding::same(6.0))
                            .inner_margin(egui::Margin::same(8.0))
                            .show(ui, |ui| {
                                ui.label(format!("固件版本: {}", fmt_ver(self.fw_ver)));
                                ui.label(format!("硬件版本: {}", fmt_ver(self.hw_ver)));
                                let m = match self.mode {
                                    Some(0) => "APP",
                                    Some(1) => "BOOT",
                                    _ => "-",
                                };
                                ui.label(format!("设备状态: {}", m));
                            });
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::TOP), |_ui| {});
                    });
                });
            });
    }

    fn tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (t, name) in [
                (Tab::Info, "功能信息"),
                (Tab::Upgrade, "固件升级"),
                (Tab::Calibration, "校准功能"),
            ] {
                let selected = self.tab == t;
                let text = RichText::new(name).size(15.0).color(if selected { BLUE } else { MUTED });
                if ui.selectable_label(selected, text).clicked() {
                    self.tab = t;
                }
            }
        });
    }

    fn info_page(&mut self, ui: &mut egui::Ui) {
        // 线阻值卡片
        egui::Frame::none()
            .fill(CARD)
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(16.0))
            .show(ui, |ui| {
                ui.label(RichText::new("线阻值").strong().size(16.0));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.add_space(40.0);
                        let ac_sel = self.cable_name == "A-C";
                        let cc_sel = self.cable_name == "C-C";
                        let _ = ui.add_sized(
                            [120.0, 28.0],
                            egui::Button::new(RichText::new("A-C").color(Color32::WHITE))
                                .fill(if ac_sel { ORANGE } else { OFFGRAY }),
                        );
                        ui.add_space(8.0);
                        let _ = ui.add_sized(
                            [120.0, 28.0],
                            egui::Button::new(RichText::new("C-C").color(Color32::WHITE))
                                .fill(if cc_sel { ORANGE } else { OFFGRAY }),
                        );
                    });
                    ui.vertical_centered(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("VBUS: {}", fmt_mohm(self.vbus)))
                                    .size(18.0)
                                    .color(YELLOW),
                            );
                            ui.add_space(60.0);
                            ui.label(
                                RichText::new(format!("GBUS: {}", fmt_mohm(self.gbus)))
                                    .size(18.0)
                                    .color(YELLOW),
                            );
                        });
                        ui.horizontal(|ui| {
                            let total = self
                                .total
                                .map(|v| format!("{:04}", v))
                                .unwrap_or_else(|| "--".into());
                            ui.label(RichText::new(total).size(96.0).strong().color(YELLOW));
                            ui.label(RichText::new("mΩ").size(32.0).color(YELLOW));
                        });
                    });
                });
            });
        ui.add_space(12.0);
        // 线缆状态卡片
        egui::Frame::none()
            .fill(CARD)
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(16.0))
            .show(ui, |ui| {
                ui.label(RichText::new("线缆状态").strong().size(16.0));
                ui.add_space(8.0);
                egui::Grid::new("lines")
                    .num_columns(3)
                    .spacing([10.0, 10.0])
                    .show(ui, |ui| {
                        for i in 0..6 {
                            let on = self.lines[i];
                            let btn = egui::Button::new(
                                RichText::new(LINE_NAMES[i]).size(16.0).color(Color32::WHITE),
                            )
                            .fill(if on { BLUE } else { OFFGRAY })
                            .min_size(egui::vec2(150.0, 44.0));
                            ui.add(btn);
                            if (i % 3) == 2 {
                                ui.end_row();
                            }
                        }
                    });
            });
    }

    fn upgrade_page(&mut self, ui: &mut egui::Ui) {
        egui::Frame::none()
            .fill(CARD)
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(16.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.remote, false, "远端");
                    ui.add_space(20.0);
                    ui.radio_value(&mut self.remote, true, "本地");
                });
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_sized([420.0, 26.0], egui::TextEdit::singleline(&mut self.fw_path).hint_text("固件路径 .atk"));
                    if ui.button("打开文件").clicked() {
                        self.push_log("打开文件（占位）");
                    }
                    if ui.button("开始升级").clicked() {
                        self.push_log("开始升级（占位）");
                    }
                });
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add(egui::ProgressBar::new(self.progress).desired_width(500.0));
                    ui.label(format!("{}%", (self.progress * 100.0) as i32));
                    ui.label(RichText::new(format!("最新版本: {}", self.latest_ver)).color(BLUE));
                });
            });
        ui.add_space(12.0);
        egui::Frame::none()
            .fill(CARD)
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(16.0))
            .show(ui, |ui| {
                ui.label(RichText::new(format!("最新版本: {}", self.latest_ver)).size(15.0));
                ui.add_space(6.0);
                ui.label("V1.1  2026-07-21");
                for c in [
                    "- 1, 修复部分AC线测量值偏小的问题",
                    "- 2, 修复部分线测量一直为0Ω的问题",
                    "- 3, VBUS和GBUS测量量程增加到2.4Ω",
                    "- 4, 线阻测量超量程显示0L（需用V1.0.3上位机）",
                ] {
                    ui.label(RichText::new(c).color(MUTED));
                }
                ui.add_space(6.0);
                ui.label("V1.0  2026-06-23");
                ui.label(RichText::new("- 初始固件版本").color(MUTED));
            });
    }

    fn calibration_page(&mut self, ui: &mut egui::Ui) {
        egui::Frame::none()
            .fill(CARD)
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(16.0))
            .show(ui, |ui| {
                self.calib_row(ui, "CC 线校准", true);
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(12.0);
                self.calib_row(ui, "AC 线校准", false);
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);
                if ui.button("恢复出厂").clicked() {
                    self.push_log("恢复出厂（占位）");
                }
            });
    }

    fn calib_row(&mut self, ui: &mut egui::Ui, title: &str, cc: bool) {
        ui.label(RichText::new(title).strong().size(16.0));
        ui.add_space(4.0);
        let mut clicked = false;
        {
            let (vbus, gbus) = if cc {
                (&mut self.cc_vbus, &mut self.cc_gbus)
            } else {
                (&mut self.ac_vbus, &mut self.ac_gbus)
            };
            ui.horizontal(|ui| {
                ui.label("VBUS");
                ui.add_sized([110.0, 24.0], egui::TextEdit::singleline(vbus).hint_text("仅整数 <= 1200"));
                ui.label("mΩ");
                ui.add_space(20.0);
                ui.label("GBUS");
                ui.add_sized([110.0, 24.0], egui::TextEdit::singleline(gbus).hint_text("仅整数 <= 1200"));
                ui.label("mΩ");
                ui.add_space(20.0);
                if ui.button("发送").clicked() {
                    clicked = true;
                }
            });
        }
        if clicked {
            self.push_log(format!("{}发送（占位）", if cc { "CC" } else { "AC" }));
        }
    }
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("top")
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::symmetric(12.0, 8.0)))
            .show(ctx, |ui| self.top_bar(ui));

        egui::TopBottomPanel::bottom("log")
            .resizable(true)
            .default_height(120.0)
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::same(8.0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                    for l in &self.log {
                        ui.label(RichText::new(l).size(12.0).color(MUTED));
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::same(12.0)))
            .show(ctx, |ui| {
                self.device_bar(ui);
                ui.add_space(10.0);
                self.tabs(ui);
                ui.add_space(10.0);
                let tab = self.tab;
                egui::ScrollArea::vertical().show(ui, |ui| match tab {
                    Tab::Info => self.info_page(ui),
                    Tab::Upgrade => self.upgrade_page(ui),
                    Tab::Calibration => self.calibration_page(ui),
                });
            });
    }
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for path in [
        "C:/Windows/Fonts/simhei.ttf",
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/simsun.ttc",
    ] {
        if let Ok(data) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(data).into());
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().insert(0, "cjk".to_owned());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
}

fn scan_devices() -> Vec<String> {
    match hidapi::HidApi::new() {
        Ok(api) => api
            .device_list()
            .filter_map(|d| {
                let p = d.product_string().unwrap_or("");
                if p.contains("ATK") || p.contains("OA1") {
                    Some(format!("{} ({:04X}:{:04X})", p, d.vendor_id(), d.product_id()))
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

fn fmt_mohm(v: Option<u16>) -> String {
    match v {
        Some(x) if x == 0xFFFF => "0L".into(),
        Some(x) => format!("{:04}mΩ", x),
        None => "--".into(),
    }
}

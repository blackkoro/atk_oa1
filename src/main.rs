use oa1::atk;
use oa1::device::Device;
use oa1::download;
use oa1::firmware;
use oa1::protocol::{self, app, boot};
use oa1::snapshot;
use oa1::transport::{recv_matching, HidTransport, SerialTransport, Transport};

use anyhow::{anyhow, Result};
use clap::{Args, Parser, Subcommand};
use hidapi::HidApi;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// OA1 CLI — 协议验证工具
#[derive(Parser)]
#[command(name = "oa1", version, about = "正点原子 USB 线阻测量模块 OA1 — 协议验证 CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

/// 解析 VID/PID：支持 0x 前缀十六进制与十进制
fn parse_id(s: &str) -> std::result::Result<u16, String> {
    let t = s.trim();
    let (radix, digits) = if let Some(rest) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        (16, rest)
    } else {
        (10, t)
    };
    u16::from_str_radix(digits, radix).map_err(|_| format!("无效的设备 ID: '{}'", s))
}

/// 设备定位参数（VID/PID），各子命令复用
#[derive(Args)]
struct DevArgs {
    /// HID VID（支持 0x36B7 或十进制 14007）
    #[arg(long, value_parser = parse_id)]
    vid: u16,
    /// HID PID（支持 0xFFFF 或十进制 65535）
    #[arg(long, value_parser = parse_id)]
    pid: u16,
}

#[derive(Subcommand)]
enum Commands {
    /// 扫描 HID / 串口设备
    Scan,
    /// 读取设备信息（App 0x03；APP 模式不再发送 Boot 0x10）
    DevInfo(DevArgs),
    /// 轮询实时阻值快照（发 0x03，被动接收设备上报的 0x02）
    Snapshot {
        #[command(flatten)]
        dev: DevArgs,
        /// 轮询次数（默认 1）
        #[arg(long, default_value = "1")]
        count: u32,
    },
    /// 原始调试：发送 hex 帧并打印完整收发字节
    Raw {
        #[command(flatten)]
        dev: DevArgs,
        /// 要发送的 hex 帧（如 AF0301014CFF）
        frame: String,
        /// 读取次数
        #[arg(long, default_value = "3")]
        reads: u32,
        /// Report ID（默认 0）
        #[arg(long, default_value = "0")]
        rid: u8,
    },
    /// 固件更新（下载 / 全自动升级 / 分步调试）
    Firmware {
        #[command(subcommand)]
        action: FirmwareCommands,
    },
    /// 校准（CC/AC 校准、恢复出厂校准）
    Calibration {
        #[command(subcommand)]
        action: CalibrationCommands,
    },
}

#[derive(Subcommand)]
enum FirmwareCommands {
    /// 仅在线下载固件到本地，不接触设备
    Download {
        /// 语言：cn / en / tw
        #[arg(long, default_value = "cn")]
        locale: String,
        /// 输出文件路径
        #[arg(long)]
        out: PathBuf,
        /// 跳过 TLS 证书校验（服务器为自签证书；不指定时证书失败会自动重试跳过）
        #[arg(long)]
        insecure: bool,
    },
    /// 全自动升级：有 --file 用本地包，否则在线下载
    Upgrade {
        #[command(flatten)]
        dev: DevArgs,
        /// 本地固件包 .atk（指定则跳过在线下载）
        #[arg(long)]
        file: Option<PathBuf>,
        /// 语言：cn / en / tw
        #[arg(long, default_value = "cn")]
        locale: String,
        /// 跳过 TLS 证书校验（不指定时证书失败会自动重试跳过）
        #[arg(long)]
        insecure: bool,
        /// 在线下载的固件另存路径
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 分步：进入 Bootloader
    EnterBoot(DevArgs),
    /// 分步：发送固件块（不跳 APP）
    SendFw {
        #[command(flatten)]
        dev: DevArgs,
        /// 本地固件包 .atk
        #[arg(long)]
        file: PathBuf,
        /// 只发指定块（1 起），0 = 全部
        #[arg(long, default_value = "0")]
        block: usize,
    },
    /// 分步：跳转 APP
    StartApp(DevArgs),
}

#[derive(Subcommand)]
enum CalibrationCommands {
    /// CC 线校准（App 0x05）
    Cc {
        #[command(flatten)]
        dev: DevArgs,
        /// VBUS 校准值（0~1200）
        #[arg(long)]
        vbus: u16,
        /// GBUS 校准值（0~1200）
        #[arg(long)]
        gbus: u16,
        /// 工厂校准模式（默认用户校准）
        #[arg(long)]
        factory: bool,
    },
    /// AC 线校准（App 0x06）
    Ac {
        #[command(flatten)]
        dev: DevArgs,
        /// VBUS 校准值（0~1200）
        #[arg(long)]
        vbus: u16,
        /// GBUS 校准值（0~1200）
        #[arg(long)]
        gbus: u16,
        /// 工厂校准模式（默认用户校准）
        #[arg(long)]
        factory: bool,
    },
    /// 恢复出厂校准（App 0x07）
    Reset(DevArgs),
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Scan => cmd_scan(),
        Commands::DevInfo(dev) => cmd_devinfo(dev.vid, dev.pid),
        Commands::Snapshot { dev, count } => cmd_snapshot(dev.vid, dev.pid, count),
        Commands::Raw { dev, frame, reads, rid } => cmd_raw(dev.vid, dev.pid, &frame, reads, rid),
        Commands::Firmware { action } => match action {
            FirmwareCommands::Download { locale, out, insecure } => {
                cmd_fw_download(&locale, &out, insecure)
            }
            FirmwareCommands::Upgrade { dev, file, locale, insecure, out } => {
                cmd_fw_upgrade(&dev, file.as_deref(), &locale, insecure, out.as_deref())
            }
            FirmwareCommands::EnterBoot(dev) => cmd_fw_enter_boot(&dev),
            FirmwareCommands::SendFw { dev, file, block } => cmd_fw_send_fw(&dev, &file, block),
            FirmwareCommands::StartApp(dev) => cmd_fw_start_app(&dev),
        },
        Commands::Calibration { action } => match action {
            CalibrationCommands::Cc { dev, vbus, gbus, factory } => {
                cmd_calibration(&dev, app::CALIB_CC, vbus, gbus, factory)
            }
            CalibrationCommands::Ac { dev, vbus, gbus, factory } => {
                cmd_calibration(&dev, app::CALIB_AC, vbus, gbus, factory)
            }
            CalibrationCommands::Reset(dev) => cmd_calibration_reset(&dev),
        },
    }
}

/// 解析 `raw --frame` 的 hex 字符串，非法输入返回错误而不是 panic
fn parse_hex_frame(hex: &str) -> Result<Vec<u8>> {
    let s = hex.trim();
    if !s.is_ascii() {
        return Err(anyhow!("hex 帧只能包含 ASCII 十六进制字符"));
    }
    if s.is_empty() {
        return Err(anyhow!("hex 帧不能为空"));
    }
    if !s.len().is_multiple_of(2) {
        return Err(anyhow!("hex 帧长度必须为偶数（当前 {}）", s.len()));
    }
    let mut bytes = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        let pair = &s[i..i + 2];
        bytes.push(
            u8::from_str_radix(pair, 16)
                .map_err(|_| anyhow!("非法 hex 字节：'{}'", pair))?,
        );
    }
    if bytes.len() > 64 {
        return Err(anyhow!("帧过长：{} > 64 字节", bytes.len()));
    }
    Ok(bytes)
}

fn cmd_raw(vid: u16, pid: u16, hex: &str, reads: u32, rid: u8) -> Result<()> {
    let bytes = parse_hex_frame(hex)?;

    let api = HidApi::new()?;
    let dev = api.open(vid, pid)?;
    println!("设备：{:04X}:{:04X}", vid, pid);
    println!("发送帧 ({} 字节): {}", bytes.len(), hex::encode(&bytes));

    let mut report = [0u8; 65];
    report[0] = rid;
    report[1..1 + bytes.len()].copy_from_slice(&bytes);
    dev.write(&report)?;
    println!("已写入 65 字节报告 (Report ID={:#04X})", rid);

    for i in 1..=reads {
        let mut buf = [0u8; 65];
        match dev.read_timeout(&mut buf, 500) {
            Ok(n) if n > 0 => println!("读取 #{}: {} 字节: {}", i, n, hex::encode(&buf[..n])),
            Ok(n) => println!("读取 #{}: {} 字节（超时）", i, n),
            Err(e) => println!("读取 #{} 错误: {}", i, e),
        }
    }
    Ok(())
}

fn cmd_scan() -> Result<()> {
    let api = HidApi::new()?;
    println!("=== HID 设备 ===");
    for (vid, pid, product, serial) in HidTransport::list(&api) {
        println!(
            "  {:04X}:{:04X}  product={:?}  serial={:?}",
            vid, pid, product, serial
        );
    }
    println!("\n=== 串口设备 ===");
    for port in SerialTransport::list() {
        println!("  {}", port.port_name);
    }
    Ok(())
}

fn cmd_devinfo(vid: u16, pid: u16) -> Result<()> {
    let mut t = open_hid_wait(vid, pid, Duration::from_secs(10))?;
    println!("设备：{}", t.name());

    // App 设备信息（cmd 0x03, data=[0x01]），超时 1000ms（官方 SendAppCMDWaitResult）
    let frame = protocol::build_app_frame(app::GET_APP_DEV_INFO, &[0x01]);
    t.send(&frame)?;
    let app_info = match recv_matching(&mut t, app::GET_APP_DEV_INFO, Duration::from_millis(1000)) {
        Ok(resp) => match protocol::parse_app_response(&resp) {
            Some((cmd, data)) if cmd == app::GET_APP_DEV_INFO => {
                let info = snapshot::AppDevInfo::parse(data);
                if let Some(info) = &info {
                    println!(
                        "App 设备信息：模式={} 硬件版本=V{}.{} 固件版本=V{}.{}",
                        if info.mode == 0 { "APP" } else { "BOOT" },
                        info.hw_version / 10, info.hw_version % 10,
                        info.fw_version / 10, info.fw_version % 10
                    );
                } else {
                    println!("App 设备信息：数据长度不足 raw={}", hex::encode(data));
                }
                info
            }
            _ => {
                println!("App 设备信息：解析失败 raw={}", hex::encode(&resp));
                None
            }
        },
        Err(e) => {
            println!("App 设备信息：{}", e);
            None
        }
    };

    // 官方仅在 App 0x03 失败或设备处于 BOOT 模式时才走 Boot 通道；
    // APP 模式下发送 Boot 0x10 设备不会响应。
    if app_info.as_ref().map(|i| i.mode != 0).unwrap_or(true) {
        let frame = protocol::build_boot_frame(boot::GET_DEV_INFO, 0, &[]);
        t.send(&frame)?;
        match recv_matching(&mut t, boot::GET_DEV_INFO, Duration::from_millis(1500)) {
            Ok(resp) => match protocol::parse_boot_response(&resp) {
                Some((cmd, _, data)) if cmd == boot::GET_DEV_INFO => {
                    if let Some(info) = snapshot::DevInfo::parse(data) {
                        println!(
                            "Boot 设备信息：DevType={:#06X} 硬件=V{}.{} 固件=V{}.{} APP块={} BOOT块={} Run={:#04X} SN={}",
                            info.dev_type,
                            info.hw_version / 10, info.hw_version % 10,
                            info.fw_version / 10, info.fw_version % 10,
                            info.app_blocks, info.boot_blocks, info.run_flag,
                            info.serial_string()
                        );
                    }
                }
                _ => println!("Boot 设备信息：解析失败 raw={}", hex::encode(&resp)),
            },
            Err(e) => println!("Boot 设备信息：{}", e),
        }
    } else {
        println!("（APP 模式，按官方流程跳过 Boot 0x10）");
    }

    Ok(())
}

/// 等待设备出现并打开：OA1 在 USB 枚举后约 2 秒内没有收到 0x03 就会自行断开，
/// 因此 CLI 需要在设备出现的窗口内立即打开并开始轮询。
fn open_device_wait(vid: u16, pid: u16, timeout: Duration) -> Result<Device> {
    let deadline = Instant::now() + timeout;
    loop {
        match Device::open(vid, pid) {
            Ok(d) => return Ok(d),
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(e.context(
                        "未找到设备（设备枚举后约 2 秒内需打开并发送 0x03，请插上设备后立即运行）",
                    ));
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

/// 等待 HID 设备出现并打开（用于 dev-info / 校准等一次性命令）
fn open_hid_wait(vid: u16, pid: u16, timeout: Duration) -> Result<HidTransport> {
    let deadline = Instant::now() + timeout;
    loop {
        let api = HidApi::new()?;
        match HidTransport::open(&api, vid, pid) {
            Ok(t) => return Ok(t),
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(e.context("未找到设备（请插上设备后重试）"));
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn cmd_snapshot(vid: u16, pid: u16, count: u32) -> Result<()> {
    println!("等待 OA1 设备出现（枚举后约 2 秒窗口）...");
    let mut dev = open_device_wait(vid, pid, Duration::from_secs(10))?;
    println!(
        "设备：{}，每 500ms 轮询一次，共 {} 次（0x03 查询 + 被动等待 0x02 上报）",
        dev.name(),
        count
    );

    for i in 1..=count {
        match dev.poll_snapshot() {
            Ok(Some(r)) => {
                let vbus = snapshot::CollectReport::display_mohm(r.vbus_mohm);
                let gbus = snapshot::CollectReport::display_mohm(r.gbus_mohm);
                let total = r
                    .total_mohm()
                    .map(|v| format!("{:04}", v))
                    .unwrap_or_else(|| "0L".to_string());
                let states = r.line_states();
                let line_str: String = snapshot::LINE_NAMES
                    .iter()
                    .zip(states.iter())
                    .map(|(n, s)| format!("{}:{}", n, if *s { "通" } else { "断" }))
                    .collect::<Vec<_>>()
                    .join(" ");
                println!(
                    "[{}] 类型={:?} VBUS={} mΩ GBUS={} mΩ 总={} mΩ | pair={:#04X} | {}",
                    i, r.cable_type, vbus, gbus, total, r.pair_state, line_str
                );
            }
            Ok(None) => {
                println!("[{}] 本周期无采集上报（设备可能处于 BOOT 模式）", i);
            }
            Err(e) => {
                println!("[{}] {}", i, e);
                if !dev.is_connected() {
                    println!("设备已断开，停止轮询");
                    break;
                }
            }
        }
        if i < count {
            thread::sleep(Duration::from_millis(500));
        }
    }

    Ok(())
}

// ==================== 固件更新 ====================

/// 在线固件服务器使用自签证书；未显式跳过校验时，证书失败后自动重试一次
fn fetch_manifest_compat(
    locale: &str,
    insecure: bool,
) -> Result<(download::Manifest, String)> {
    match download::fetch_manifest(locale, insecure) {
        Ok(v) => Ok(v),
        Err(e) if !insecure => {
            eprintln!("证书校验失败（{}），改为跳过校验重试...", e);
            download::fetch_manifest(locale, true)
                .map_err(|e2| anyhow!("跳过校验重试仍失败：{}（首次错误：{}）", e2, e))
        }
        Err(e) => Err(e),
    }
}

fn fetch_firmware_compat(
    manifest: &download::Manifest,
    locale: &str,
    insecure: bool,
) -> Result<(Vec<u8>, String)> {
    match download::fetch_firmware(manifest, locale, insecure) {
        Ok(v) => Ok(v),
        Err(e) if !insecure => {
            eprintln!("证书校验失败（{}），改为跳过校验重试...", e);
            download::fetch_firmware(manifest, locale, true)
                .map_err(|e2| anyhow!("跳过校验重试仍失败：{}（首次错误：{}）", e2, e))
        }
        Err(e) => Err(e),
    }
}

fn cmd_fw_download(locale: &str, out: &Path, insecure: bool) -> Result<()> {
    println!("获取 manifest（locale={}）...", locale);
    let (manifest, server) = fetch_manifest_compat(locale, insecure)?;
    println!("manifest 来自 {}：最新版本 {}", server, manifest.latest_version);
    for r in &manifest.releases {
        println!("  {}（{}）", r.version, r.date);
        for c in &r.changes {
            println!("    - {}", c);
        }
    }
    println!("下载固件 {} ...", manifest.latest_firmware_path);
    let (bytes, srv) = fetch_firmware_compat(&manifest, locale, insecure)?;
    std::fs::write(out, &bytes)?;
    println!("已保存 {} 字节到 {}（来自 {}）", bytes.len(), out.display(), srv);
    Ok(())
}

fn cmd_fw_upgrade(
    dev: &DevArgs,
    file: Option<&Path>,
    locale: &str,
    insecure: bool,
    out: Option<&Path>,
) -> Result<()> {
    let bytes = if let Some(path) = file {
        println!("读取本地固件：{}", path.display());
        std::fs::read(path)?
    } else {
        println!("在线下载固件（locale={}）...", locale);
        let (manifest, _server) = fetch_manifest_compat(locale, insecure)?;
        println!("最新版本 {}", manifest.latest_version);
        let (b, srv) = fetch_firmware_compat(&manifest, locale, insecure)?;
        println!("下载完成 {} 字节（来自 {}）", b.len(), srv);
        if let Some(o) = out {
            std::fs::write(o, &b)?;
            println!("已另存到 {}", o.display());
        }
        b
    };
    let atk = atk::AtkFile::parse(&bytes)?;
    let h = atk.first_header();
    println!(
        "固件：DevType={:#06X} 硬件=V{}.{} 固件=V{}.{} 块数={}",
        h.dev_type,
        h.hw_ver / 10,
        h.hw_ver % 10,
        h.fw_ver / 10,
        h.fw_ver % 10,
        atk.blocks.len()
    );

    let info = firmware::upgrade(dev.vid, dev.pid, &atk, &|msg| println!("  {}", msg))?;
    let ok = info.fw_version == h.fw_ver;
    println!(
        "升级后固件版本 V{}.{}{}",
        info.fw_version / 10,
        info.fw_version % 10,
        if ok { "（与目标一致）" } else { "（与目标不一致！）" }
    );
    Ok(())
}

fn cmd_fw_enter_boot(dev: &DevArgs) -> Result<()> {
    let (_t, info) = firmware::ensure_boot(dev.vid, dev.pid, &|msg| println!("{}", msg))?;
    println!(
        "已进入 Boot：DevType={:#06X} 硬件=V{}.{} 固件=V{}.{} APP块={} BOOT块={}",
        info.dev_type,
        info.hw_version / 10,
        info.hw_version % 10,
        info.fw_version / 10,
        info.fw_version % 10,
        info.app_blocks,
        info.boot_blocks
    );
    println!("设备停在 Boot 模式，可用 firmware start-app 恢复");
    Ok(())
}

fn cmd_fw_send_fw(dev: &DevArgs, file: &Path, block: usize) -> Result<()> {
    let bytes = std::fs::read(file)?;
    let atk = atk::AtkFile::parse(&bytes)?;
    let (mut t, info) = firmware::ensure_boot(dev.vid, dev.pid, &|msg| println!("{}", msg))?;
    println!("Boot 就绪 DevType={:#06X}", info.dev_type);
    if block == 0 {
        for (idx, b) in atk.blocks.iter().enumerate() {
            println!("发送块 {}/{}", idx + 1, atk.blocks.len());
            firmware::send_block(&mut t, b, idx)?;
        }
    } else {
        let idx = block - 1;
        let b = atk
            .blocks
            .get(idx)
            .ok_or_else(|| anyhow!("块索引越界：{}（共 {} 块）", block, atk.blocks.len()))?;
        println!("发送块 {}（仅此块）", block);
        firmware::send_block(&mut t, b, idx)?;
    }
    println!("发送完成（未跳 APP；可用 start-app 跳转）");
    Ok(())
}

fn cmd_fw_start_app(dev: &DevArgs) -> Result<()> {
    {
        let mut t = open_hid_wait(dev.vid, dev.pid, Duration::from_secs(10))?;
        firmware::start_app(&mut t)?;
    }
    println!("已发送跳转 APP");
    match firmware::wait_reenumerate(dev.vid, dev.pid, Duration::from_secs(5)) {
        Ok(()) => println!("设备已重新枚举"),
        Err(e) => {
            return Err(e.context("已发送跳转 APP，但设备未在 5 秒内重新枚举"));
        }
    }
    Ok(())
}

// ==================== 校准 ====================

fn cmd_calibration(dev: &DevArgs, cmd: u8, vbus: u16, gbus: u16, factory: bool) -> Result<()> {
    if vbus > 1200 || gbus > 1200 {
        return Err(anyhow!("校准值需在 0~1200 之间（vbus={} gbus={}）", vbus, gbus));
    }
    let mode: u8 = if factory { 1 } else { 0 };
    let mut t = open_hid_wait(dev.vid, dev.pid, Duration::from_secs(10))?;
    // 前置：必须在 APP 模式（原程序 GetAppDevInfo 判定 mode==0）
    let info = firmware::read_app_devinfo_timeout(&mut t, Duration::from_millis(1000))?;
    if info.mode != 0 {
        return Err(anyhow!(
            "设备不在 APP 模式（mode={}），无法校准；请先回到 APP",
            info.mode
        ));
    }
    let mut data = Vec::with_capacity(5);
    data.push(mode);
    data.extend_from_slice(&vbus.to_le_bytes());
    data.extend_from_slice(&gbus.to_le_bytes());
    let frame = protocol::build_app_frame(cmd, &data);
    t.send(&frame)?;
    let resp = recv_matching(&mut t, cmd, Duration::from_millis(2000))?;
    match protocol::parse_app_response(&resp) {
        Some((c, d)) if c == cmd => {
            let ch = if cmd == app::CALIB_CC { "CC" } else { "AC" };
            println!(
                "{} 校准已发送：mode={}({}) vbus={} gbus={}；响应 data={}",
                ch,
                mode,
                if factory { "工厂" } else { "用户" },
                vbus,
                gbus,
                hex::encode(d)
            );
            Ok(())
        }
        _ => Err(anyhow!("校准响应异常：{}", hex::encode(&resp))),
    }
}

fn cmd_calibration_reset(dev: &DevArgs) -> Result<()> {
    let mut t = open_hid_wait(dev.vid, dev.pid, Duration::from_secs(10))?;
    let info = firmware::read_app_devinfo_timeout(&mut t, Duration::from_millis(1000))?;
    if info.mode != 0 {
        return Err(anyhow!(
            "设备不在 APP 模式（mode={}），无法重置；请先回到 APP",
            info.mode
        ));
    }
    let frame = protocol::build_app_frame(app::RESTORE_FACTORY, &[0x01]);
    t.send(&frame)?;
    let resp = recv_matching(&mut t, app::RESTORE_FACTORY, Duration::from_millis(2000))?;
    match protocol::parse_app_response(&resp) {
        Some((c, d)) if c == app::RESTORE_FACTORY => {
            println!("已恢复出厂校准；响应 data={}", hex::encode(d));
            Ok(())
        }
        _ => Err(anyhow!("重置响应异常：{}", hex::encode(&resp))),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_hex_frame;

    #[test]
    fn test_parse_hex_frame_ok() {
        assert_eq!(
            parse_hex_frame("AF0301014CFF").unwrap(),
            vec![0xAF, 0x03, 0x01, 0x01, 0x4C, 0xFF]
        );
    }

    #[test]
    fn test_parse_hex_frame_invalid_input() {
        assert!(parse_hex_frame("AF0").is_err()); // 奇数长度
        assert!(parse_hex_frame("AFZZ").is_err()); // 非 hex
        assert!(parse_hex_frame("").is_err()); // 空
        assert!(parse_hex_frame(&"AB".repeat(65)).is_err()); // 超过 64 字节
        assert!(parse_hex_frame("ＡＢ").is_err()); // 非 ASCII
    }
}

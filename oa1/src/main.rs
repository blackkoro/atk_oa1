mod protocol;
mod snapshot;
mod transport;

use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};
use hidapi::HidApi;
use protocol::{app, boot};
use std::thread;
use std::time::{Duration, Instant};
use transport::{HidTransport, SerialTransport, Transport};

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

#[derive(Subcommand)]
enum Commands {
    /// 扫描 HID / 串口设备
    Scan,
    /// 读取设备信息（Boot 0x10 + App 0x03）
    DevInfo {
        /// HID VID（支持 0x36B7 或十进制 14007）
        #[arg(long, value_parser = parse_id)]
        vid: u16,
        /// HID PID（支持 0xFFFF 或十进制 65535）
        #[arg(long, value_parser = parse_id)]
        pid: u16,
    },
    /// 读取实时阻值快照（App 0x02）
    Snapshot {
        #[arg(long, value_parser = parse_id)]
        vid: u16,
        #[arg(long, value_parser = parse_id)]
        pid: u16,
        /// 轮询次数（默认 1）
        #[arg(long, default_value = "1")]
        count: u32,
    },
    /// 原始调试：发送 hex 帧并打印完整收发字节
    Raw {
        #[arg(long, value_parser = parse_id)]
        vid: u16,
        #[arg(long, value_parser = parse_id)]
        pid: u16,
        /// 要发送的 hex 帧（如 AF0301014CFF）
        frame: String,
        /// 读取次数
        #[arg(long, default_value = "3")]
        reads: u32,
        /// Report ID（默认 0）
        #[arg(long, default_value = "0")]
        rid: u8,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Scan => cmd_scan(),
        Commands::DevInfo { vid, pid } => cmd_devinfo(vid, pid),
        Commands::Snapshot { vid, pid, count } => cmd_snapshot(vid, pid, count),
        Commands::Raw { vid, pid, frame, reads, rid } => cmd_raw(vid, pid, &frame, reads, rid),
    }
}

fn cmd_raw(vid: u16, pid: u16, hex: &str, reads: u32, rid: u8) -> Result<()> {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<std::result::Result<Vec<_>, _>>()?;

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

/// 循环读取，直到收到指定 cmd 的响应帧（设备会持续周期上报其它帧）
fn recv_matching<T: Transport>(t: &mut T, expected_cmd: u8, timeout: Duration) -> Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut last = Vec::new();
    while Instant::now() < deadline {
        match t.recv(Duration::from_millis(100)) {
            Ok(resp) => {
                // 原始帧：DF cmd len data chk FF
                if resp.len() >= 2 && (resp[0] == 0xDF || resp[0] == 0xAF) {
                    if resp[1] == expected_cmd {
                        return Ok(resp);
                    }
                }
                last = resp;
            }
            Err(_) => {}
        }
    }
    Err(anyhow!(
        "超时未收到 cmd={:#04X} 响应（最后收到 {} 字节）",
        expected_cmd,
        last.len()
    ))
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
    let api = HidApi::new()?;
    let mut t = HidTransport::open(&api, vid, pid)?;
    println!("设备：{}", t.name());

    // App 设备信息（cmd 0x03, data=[0x01]）
    let frame = protocol::build_app_frame(app::GET_APP_DEV_INFO, &[0x01]);
    t.send(&frame)?;
    match recv_matching(&mut t, app::GET_APP_DEV_INFO, Duration::from_millis(1500)) {
        Ok(resp) => match protocol::parse_app_response(&resp) {
            Some((cmd, data)) if cmd == app::GET_APP_DEV_INFO => {
                if let Some(info) = snapshot::AppDevInfo::parse(data) {
                    println!(
                        "App 设备信息：模式={} 硬件版本=V{}.{} 固件版本=V{}.{}",
                        if info.mode == 0 { "APP" } else { "BOOT" },
                        info.hw_version / 10, info.hw_version % 10,
                        info.fw_version / 10, info.fw_version % 10
                    );
                }
            }
            _ => println!("App 设备信息：解析失败 raw={}", hex::encode(&resp)),
        },
        Err(e) => println!("App 设备信息：{}", e),
    }

    // Boot 设备信息（cmd 0x10）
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

    Ok(())
}

fn cmd_snapshot(vid: u16, pid: u16, count: u32) -> Result<()> {
    let api = HidApi::new()?;
    let mut t = HidTransport::open(&api, vid, pid)?;
    println!("设备：{}，读取 {} 次快照", t.name(), count);

    for i in 1..=count {
        let frame = protocol::build_app_frame(app::COLLECT_REPORT, &[]);
        t.send(&frame)?;
        match recv_matching(&mut t, app::COLLECT_REPORT, Duration::from_millis(1500)) {
            Ok(resp) => match protocol::parse_app_response(&resp) {
                Some((cmd, data)) if cmd == app::COLLECT_REPORT => {
                    if let Some(r) = snapshot::CollectReport::parse(data) {
                        let left = snapshot::CollectReport::display_mohm(r.left_mohm);
                        let right = snapshot::CollectReport::display_mohm(r.right_mohm);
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
                            "[{}] 类型={:?} 左={} mΩ 右={} mΩ 总={} mΩ | pair={:#04X} | {}",
                            i, r.cable_type, left, right, total, r.pair_state, line_str
                        );
                    } else {
                        println!("[{}] 采集报告解析失败：data 长度不足", i);
                    }
                }
                _ => println!("[{}] 解析失败 raw={}", i, hex::encode(&resp)),
            },
            Err(e) => println!("[{}] {}", i, e),
        }
        if i < count {
            thread::sleep(Duration::from_millis(200));
        }
    }

    Ok(())
}

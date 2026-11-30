//! 传输层：USB HID（主通道）与串口（备通道）

use anyhow::{anyhow, Result};
use hidapi::{HidApi, HidDevice};
use serialport::SerialPort;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

/// HID 报告长度：1 字节 Report ID + 64 字节数据
pub const HID_REPORT_LEN: usize = 65;
/// HID Report ID（固定 0）
pub const HID_REPORT_ID: u8 = 0x00;

/// 统一传输接口
pub trait Transport {
    fn send(&mut self, frame: &[u8]) -> Result<()>;
    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>>;
    fn name(&self) -> &str;
}

/// 循环读取，直到收到指定 cmd 的响应帧（设备会持续周期上报其它帧）
pub fn recv_matching<T: Transport>(
    t: &mut T,
    expected_cmd: u8,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut last = Vec::new();
    while Instant::now() < deadline {
        match t.recv(Duration::from_millis(100)) {
            Ok(resp) => {
                if resp.len() >= 2 && (resp[0] == 0xDF || resp[0] == 0xAF) && resp[1] == expected_cmd {
                    return Ok(resp);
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

// ---------------- HID ----------------

pub struct HidTransport {
    device: HidDevice,
    name: String,
}

impl HidTransport {
    /// 扫描所有 HID 设备（原程序无 VID/PID 硬编码，靠名称/序列号匹配）
    pub fn list(api: &HidApi) -> Vec<(u16, u16, String, Option<String>)> {
        api.device_list()
            .map(|d| {
                (
                    d.vendor_id(),
                    d.product_id(),
                    d.product_string().unwrap_or("").to_string(),
                    d.serial_number().map(|s| s.to_string()),
                )
            })
            .collect()
    }

    /// 按 VID/PID 打开设备
    pub fn open(api: &HidApi, vid: u16, pid: u16) -> Result<Self> {
        let device = api.open(vid, pid)?;
        let name = format!("HID {:04X}:{:04X}", vid, pid);
        Ok(Self { device, name })
    }

    /// 按名称/序列号匹配打开（复刻原程序行为，备用发现方式）
    #[allow(dead_code)]
    pub fn open_by_match(api: &HidApi, keyword: &str) -> Result<Self> {
        for info in api.device_list() {
            let product = info.product_string().unwrap_or("");
            let serial = info.serial_number().unwrap_or("");
            if product.contains(keyword) || serial.contains(keyword) {
                let device = api.open(info.vendor_id(), info.product_id())?;
                let name = format!("HID {:04X}:{:04X} {}", info.vendor_id(), info.product_id(), product);
                return Ok(Self { device, name });
            }
        }
        Err(anyhow!("未找到匹配 '{}' 的 HID 设备", keyword))
    }
}

impl Transport for HidTransport {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        if frame.len() > HID_REPORT_LEN - 1 {
            return Err(anyhow!("帧过长：{} > {}", frame.len(), HID_REPORT_LEN - 1));
        }
        let mut report = [0u8; HID_REPORT_LEN];
        report[0] = HID_REPORT_ID;
        report[1..1 + frame.len()].copy_from_slice(frame);
        self.device.write(&report)?;
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let mut buf = [0u8; HID_REPORT_LEN];
        let n = self.device.read_timeout(&mut buf, timeout.as_millis() as i32)?;
        if n <= 0 {
            return Err(anyhow!("HID 读取超时"));
        }
        // hidapi 在 Windows 上返回的第一字节已是帧头（无 Report ID 前缀）；
        // 但某些平台/设备会带 Report ID，故按帧头判断后决定剥不剥。
        let data = &buf[..n];
        if data.first() == Some(&0xAF) || data.first() == Some(&0xDF) {
            Ok(data.to_vec())
        } else {
            Ok(data[1..].to_vec())
        }
    }

    fn name(&self) -> &str {
        &self.name
    }
}

// ---------------- 串口 ----------------

pub struct SerialTransport {
    port: Box<dyn SerialPort>,
    name: String,
}

impl SerialTransport {
    pub fn list() -> Vec<serialport::SerialPortInfo> {
        serialport::available_ports().unwrap_or_default()
    }

    /// 打开串口通道（备用通道，当前设备走 HID）
    #[allow(dead_code)]
    pub fn open(path: &str) -> Result<Self> {
        let port = serialport::new(path, 115200)
            .timeout(Duration::from_secs(1))
            .open()?;
        Ok(Self {
            name: path.to_string(),
            port,
        })
    }
}

impl Transport for SerialTransport {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.port.write_all(frame)?;
        self.port.flush()?;
        Ok(())
    }

    fn recv(&mut self, _timeout: Duration) -> Result<Vec<u8>> {
        // 串口读取长度由设备决定；先读满 64 字节缓冲
        let mut buf = [0u8; 64];
        let n = self.port.read(&mut buf)?;
        if n == 0 {
            return Err(anyhow!("串口读取超时"));
        }
        Ok(buf[..n].to_vec())
    }

    fn name(&self) -> &str {
        &self.name
    }
}

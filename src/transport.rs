//! 传输层：USB HID（主通道）与串口（备通道）
//!
//! HID 采用与官方客户端一致的模型：
//! - 打开设备后立刻启动常驻 I/O 线程，**持续读取**设备主动上报的帧（尤其 0x02 采集报告），
//!   避免 IN 端点不被排空导致设备侧异常/断联；
//! - 写入通过命令通道交给同一线程执行（hidapi 的 `HidDevice` 不实现 `Sync`，不能跨线程共享）。

use crate::protocol::checksum;
use anyhow::{anyhow, Result};
use hidapi::{HidApi, HidDevice};
use serialport::SerialPort;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// HID 报告长度：1 字节 Report ID + 64 字节数据
pub const HID_REPORT_LEN: usize = 65;
/// HID Report ID（固定 0）
pub const HID_REPORT_ID: u8 = 0x00;
/// 常驻 I/O 线程单次 read 超时（官方 HidStream.ReadTimeout = 250ms）
const HID_IO_READ_TIMEOUT_MS: i32 = 250;
/// 等待 I/O 线程确认写入的超时
const HID_WRITE_ACK_TIMEOUT: Duration = Duration::from_secs(2);
/// 未被消费的帧最多缓存数量（仅用于限制内存/延迟；正常轮询下远达不到）
const HID_PENDING_LIMIT: usize = 32;

/// 判断帧是否为指定命令的响应
fn frame_matches(frame: &[u8], expected_cmd: u8) -> bool {
    frame.len() >= 2 && (frame[0] == 0xDF || frame[0] == 0xAF) && frame[1] == expected_cmd
}

/// 统一传输接口
pub trait Transport {
    fn send(&mut self, frame: &[u8]) -> Result<()>;
    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>>;
    fn name(&self) -> &str;

    /// 底层通道是否仍然存活（用于断连检测）；串口默认视为存活
    fn is_connected(&self) -> bool {
        true
    }

    /// 丢弃队列中指定命令的旧响应（官方 `DiscardPendingBuffers`），
    /// 避免把上一次超时请求的迟到响应当成本次请求的结果。
    fn discard_pending(&mut self, _cmd: u8) {}

    /// 循环读取，直到收到指定 cmd 的响应帧（设备会持续周期上报其它帧）
    ///
    /// 默认实现会丢弃不匹配帧；HID 实现会保留它们（官方 `TryDequeueMatchingBuffer`
    /// 同样会把不匹配帧重新入队），避免丢掉设备主动上报的 0x02。
    fn recv_matching(&mut self, expected_cmd: u8, timeout: Duration) -> Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut last = Vec::new();
        while Instant::now() < deadline {
            let remain = deadline.saturating_duration_since(Instant::now());
            let slice = remain.min(Duration::from_millis(100));
            if let Ok(resp) = self.recv(slice) {
                if frame_matches(&resp, expected_cmd) {
                    return Ok(resp);
                }
                last = resp;
            }
        }
        Err(anyhow!(
            "超时未收到 cmd={:#04X} 响应（最后收到 {} 字节）",
            expected_cmd,
            last.len()
        ))
    }
}

/// 循环读取，直到收到指定 cmd 的响应帧
pub fn recv_matching<T: Transport>(
    t: &mut T,
    expected_cmd: u8,
    timeout: Duration,
) -> Result<Vec<u8>> {
    t.recv_matching(expected_cmd, timeout)
}

// ---------------- HID ----------------

enum IoCommand {
    Send(Vec<u8>, SyncSender<Result<()>>),
    Stop,
}

/// 常驻 I/O 线程：独占 `HidDevice`，持续读取并转发写入命令
fn hid_io_loop(
    device: HidDevice,
    cmd_rx: Receiver<IoCommand>,
    frame_tx: Sender<std::result::Result<Vec<u8>, String>>,
    dead: Arc<AtomicBool>,
) {
    let mut buf = [0u8; HID_REPORT_LEN];
    loop {
        // 优先处理待发送命令（设备持续上报时 read 会立即返回，写入延迟很低）
        loop {
            match cmd_rx.try_recv() {
                Ok(IoCommand::Send(frame, ack)) => {
                    let mut report = [0u8; HID_REPORT_LEN];
                    report[0] = HID_REPORT_ID;
                    if frame.len() > HID_REPORT_LEN - 1 {
                        let _ = ack.send(Err(anyhow!(
                            "帧过长：{} > {}",
                            frame.len(),
                            HID_REPORT_LEN - 1
                        )));
                        continue;
                    }
                    report[1..1 + frame.len()].copy_from_slice(&frame);
                    match device.write(&report) {
                        Ok(_) => {
                            let _ = ack.send(Ok(()));
                        }
                        Err(e) => {
                            dead.store(true, Ordering::SeqCst);
                            let msg = format!("HID 写入失败: {}", e);
                            let _ = ack.send(Err(anyhow!(msg.clone())));
                            let _ = frame_tx.send(Err(msg));
                            return;
                        }
                    }
                }
                Ok(IoCommand::Stop) => return,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }

        match device.read_timeout(&mut buf, HID_IO_READ_TIMEOUT_MS) {
            // 超时：没有数据，回到循环检查写入命令
            Ok(0) => continue,
            Ok(n) => {
                let data = &buf[..n];
                // hidapi 在 Windows 上返回的第一字节已是帧头（无 Report ID 前缀）；
                // 某些平台/设备会带 Report ID，按帧头判断是否需要剥掉。
                let frame = if data.first() == Some(&0xAF) || data.first() == Some(&0xDF) {
                    data.to_vec()
                } else if n > 1 {
                    data[1..].to_vec()
                } else {
                    data.to_vec()
                };
                if frame_tx.send(Ok(frame)).is_err() {
                    return;
                }
            }
            Err(e) => {
                dead.store(true, Ordering::SeqCst);
                let _ = frame_tx.send(Err(format!("HID 读取失败: {}", e)));
                return;
            }
        }
    }
}

pub struct HidTransport {
    name: String,
    cmd_tx: Sender<IoCommand>,
    frame_rx: Receiver<std::result::Result<Vec<u8>, String>>,
    /// 本轮查询中未匹配、留待后续查询使用的帧（设备主动上报的 0x02 等）
    pending: VecDeque<Vec<u8>>,
    dead: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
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

    /// 按 VID/PID 打开设备，并启动常驻读取线程
    pub fn open(api: &HidApi, vid: u16, pid: u16) -> Result<Self> {
        let device = api.open(vid, pid)?;
        let name = format!("HID {:04X}:{:04X}", vid, pid);
        Self::spawn(device, name)
    }

    /// 按名称/序列号匹配打开（复刻原程序行为，备用发现方式）
    pub fn open_by_match(api: &HidApi, keyword: &str) -> Result<Self> {
        for info in api.device_list() {
            let product = info.product_string().unwrap_or("");
            let serial = info.serial_number().unwrap_or("");
            if product.contains(keyword) || serial.contains(keyword) {
                let device = api.open(info.vendor_id(), info.product_id())?;
                let name = format!(
                    "HID {:04X}:{:04X} {}",
                    info.vendor_id(),
                    info.product_id(),
                    product
                );
                return Self::spawn(device, name);
            }
        }
        Err(anyhow!("未找到匹配 '{}' 的 HID 设备", keyword))
    }

    fn spawn(device: HidDevice, name: String) -> Result<Self> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (frame_tx, frame_rx) = mpsc::channel();
        let dead = Arc::new(AtomicBool::new(false));
        let dead_thread = dead.clone();
        let join = thread::Builder::new()
            .name("oa1-hid-io".to_string())
            .spawn(move || hid_io_loop(device, cmd_rx, frame_tx, dead_thread))
            .map_err(|e| anyhow!("启动 HID 读取线程失败: {}", e))?;
        Ok(Self {
            name,
            cmd_tx,
            frame_rx,
            pending: VecDeque::new(),
            dead,
            join: Some(join),
        })
    }
}

impl Drop for HidTransport {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(IoCommand::Stop);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Transport for HidTransport {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        if frame.len() > HID_REPORT_LEN - 1 {
            return Err(anyhow!("帧过长：{} > {}", frame.len(), HID_REPORT_LEN - 1));
        }
        if self.dead.load(Ordering::SeqCst) {
            return Err(anyhow!("HID 设备已断开"));
        }
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        self.cmd_tx
            .send(IoCommand::Send(frame.to_vec(), ack_tx))
            .map_err(|_| anyhow!("HID 写入线程已退出"))?;
        match ack_rx.recv_timeout(HID_WRITE_ACK_TIMEOUT) {
            Ok(result) => result,
            Err(_) => Err(anyhow!("HID 写入超时")),
        }
    }

    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(frame);
        }
        match self.frame_rx.recv_timeout(timeout) {
            Ok(Ok(frame)) => Ok(frame),
            Ok(Err(e)) => Err(anyhow!(e)),
            Err(RecvTimeoutError::Timeout) => Err(anyhow!("HID 读取超时")),
            Err(RecvTimeoutError::Disconnected) => Err(anyhow!("HID 设备已断开")),
        }
    }

    fn discard_pending(&mut self, cmd: u8) {
        let buffered = self.pending.len();
        for _ in 0..buffered {
            let frame = self.pending.pop_front().expect("pending 长度已快照");
            if !frame_matches(&frame, cmd) {
                self.pending.push_back(frame);
            }
        }
        while let Ok(item) = self.frame_rx.try_recv() {
            if let Ok(frame) = item {
                if !frame_matches(&frame, cmd) {
                    if self.pending.len() >= HID_PENDING_LIMIT {
                        self.pending.pop_front();
                    }
                    self.pending.push_back(frame);
                }
            }
        }
    }

    fn recv_matching(&mut self, expected_cmd: u8, timeout: Duration) -> Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;

        // 先扫描已缓存的未匹配帧；同一命令有多条时取最新一条
        let buffered = self.pending.len();
        let mut matched: Option<Vec<u8>> = None;
        for _ in 0..buffered {
            let frame = self.pending.pop_front().expect("pending 长度已快照");
            if frame_matches(&frame, expected_cmd) {
                matched = Some(frame);
            } else {
                self.pending.push_back(frame);
            }
        }
        if let Some(frame) = matched {
            return Ok(frame);
        }

        // 再等待常驻读取线程投递新帧；底层错误立即向上传播
        loop {
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                break;
            }
            match self
                .frame_rx
                .recv_timeout(remain.min(Duration::from_millis(100)))
            {
                Ok(Ok(frame)) => {
                    if frame_matches(&frame, expected_cmd) {
                        return Ok(frame);
                    }
                    if self.pending.len() >= HID_PENDING_LIMIT {
                        self.pending.pop_front();
                    }
                    self.pending.push_back(frame);
                }
                Ok(Err(e)) => return Err(anyhow!(e)),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(anyhow!("HID 设备已断开"))
                }
            }
        }
        Err(anyhow!("超时未收到 cmd={:#04X} 响应", expected_cmd))
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn is_connected(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }
}

// ---------------- 串口 ----------------

pub struct SerialTransport {
    port: Box<dyn SerialPort>,
    name: String,
    /// 未凑成完整帧的残留字节（串口会按 UART 读取边界分包）
    buffer: Vec<u8>,
}

/// 从串口缓冲区取出一个完整帧（App 或 Boot 帧）
///
/// 通过“长度 + 校验”同时尝试两种帧布局，避免上层不知道当前是 App 还是 Boot。
fn take_serial_frame(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    loop {
        let start = match buf.iter().position(|&b| b == 0xAF || b == 0xDF) {
            Some(i) => i,
            None => {
                // 没有任何帧头，全部是噪声，清掉避免缓冲区无限增长
                buf.clear();
                return None;
            }
        };
        if start > 0 {
            buf.drain(..start);
            continue;
        }
        if buf.len() < 5 {
            return None;
        }

        // App 帧：AF/DF cmd len data[len] chk FF
        let app_len = buf[2] as usize;
        let app_total = 5 + app_len;
        if buf.len() >= app_total {
            let chk = buf[3 + app_len];
            let tail = buf[4 + app_len];
            if tail == 0xFF && checksum(&buf[..3 + app_len]) == chk {
                return Some(buf.drain(..app_total).collect());
            }
        }

        // Boot 帧：AF/DF cmd sub len data[len] chk
        let boot_len = buf[3] as usize;
        let boot_total = 5 + boot_len;
        if buf.len() >= boot_total {
            let chk = buf[4 + boot_len];
            if checksum(&buf[..4 + boot_len]) == chk {
                return Some(buf.drain(..boot_total).collect());
            }
        }

        // 两个候选都还不成立：若已收到足够长但仍无效，丢弃 1 字节重新同步
        let max_needed = app_total.max(boot_total);
        if buf.len() < max_needed {
            if buf.len() > 1024 {
                buf.drain(..1);
                continue;
            }
            return None;
        }
        buf.drain(..1);
    }
}

impl SerialTransport {
    pub fn list() -> Vec<serialport::SerialPortInfo> {
        serialport::available_ports().unwrap_or_default()
    }

    /// 打开串口通道（备用通道，当前设备走 HID）
    pub fn open(path: &str) -> Result<Self> {
        let port = serialport::new(path, 115200)
            .timeout(Duration::from_secs(1))
            .open()?;
        Ok(Self {
            name: path.to_string(),
            port,
            buffer: Vec::new(),
        })
    }
}

impl Transport for SerialTransport {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.port.write_all(frame)?;
        self.port.flush()?;
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(frame) = take_serial_frame(&mut self.buffer) {
                return Ok(frame);
            }
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                return Err(anyhow!("串口读取超时"));
            }
            self.port
                .set_timeout(remain.min(Duration::from_millis(100)))?;
            let mut tmp = [0u8; 256];
            match self.port.read(&mut tmp) {
                Ok(0) => {}
                Ok(n) => self.buffer.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(test)]
mod tests {
    use super::take_serial_frame;

    #[test]
    fn test_take_serial_frame_app_split_across_reads() {
        // 文档实测采集帧：DF 02 07 01 02 03 60 00 72 00 40 FF
        let frame = [
            0xDF, 0x02, 0x07, 0x01, 0x02, 0x03, 0x60, 0x00, 0x72, 0x00, 0x40, 0xFF,
        ];
        let mut buf = Vec::new();
        buf.extend_from_slice(&frame[..5]);
        assert!(take_serial_frame(&mut buf).is_none());
        buf.extend_from_slice(&frame[5..]);
        assert_eq!(take_serial_frame(&mut buf).unwrap(), frame);
        assert!(buf.is_empty());
    }

    #[test]
    fn test_take_serial_frame_boot_split_across_reads() {
        // Boot 响应：DF 10 00 02 12 34 C9
        let frame = [0xDF, 0x10, 0x00, 0x02, 0x12, 0x34, 0xC9];
        let mut buf = Vec::new();
        buf.extend_from_slice(&frame[..4]);
        assert!(take_serial_frame(&mut buf).is_none());
        buf.extend_from_slice(&frame[4..]);
        assert_eq!(take_serial_frame(&mut buf).unwrap(), frame);
    }

    #[test]
    fn test_take_serial_frame_drops_leading_noise() {
        let frame = [0xDF, 0x10, 0x00, 0x02, 0x12, 0x34, 0xC9];
        let mut buf = vec![0x00, 0x11, 0x22];
        assert!(take_serial_frame(&mut buf).is_none());
        assert!(buf.is_empty());
        buf.extend_from_slice(&frame);
        assert_eq!(take_serial_frame(&mut buf).unwrap(), frame);
    }
}

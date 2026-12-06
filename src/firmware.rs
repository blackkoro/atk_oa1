//! 设备端固件升级状态机
//! 流程见《OA1-固件升级逻辑.md》第 4 节

use crate::atk::{AtkFile, Block};
use crate::protocol::{self, app, boot};
use crate::snapshot::{AppDevInfo, DevInfo};
use crate::transport::{recv_matching, HidTransport, Transport};
use anyhow::{anyhow, Result};
use hidapi::HidApi;
use std::time::{Duration, Instant};

/// 单条命令响应超时
const RESP_TIMEOUT: Duration = Duration::from_millis(1500);
/// 分包发送最大重试次数
const MAX_RETRY: u32 = 3;

fn check_status(status: u8, name: &str) -> Result<()> {
    if status != 0 {
        return Err(anyhow!("{} 失败，status={:#04X}", name, status));
    }
    Ok(())
}

/// 发送 Boot 命令并等待响应，返回 status（响应 data[0]，0=成功）。
/// 注意：仅适用于 Set 类命令；GetDevInfo(0x10) 的 data[0] 不是 status。
fn boot_cmd<T: Transport>(t: &mut T, cmd: u8, seq: u8, data: &[u8]) -> Result<u8> {
    let frame = protocol::build_boot_frame(cmd, seq, data);
    t.send(&frame)?;
    let resp = recv_matching(t, cmd, RESP_TIMEOUT)?;
    let (_cmd, _seq, rdata) =
        protocol::parse_boot_response(&resp).ok_or_else(|| anyhow!("Boot 响应解析失败 cmd={:#04X}", cmd))?;
    rdata
        .first()
        .copied()
        .ok_or_else(|| anyhow!("cmd={:#04X} 响应缺少 status 字节", cmd))
}

/// 读 App 设备信息（App cmd 0x03），指定超时
/// 循环读取，跳过设备混发的 Boot 帧/其它帧，只取合法 App 帧
pub fn read_app_devinfo_timeout<T: Transport>(
    t: &mut T,
    timeout: Duration,
) -> Result<AppDevInfo> {
    let frame = protocol::build_app_frame(app::GET_APP_DEV_INFO, &[0x01]);
    t.send(&frame)?;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(Instant::now());
        if let Ok(resp) = t.recv(remain.min(Duration::from_millis(100))) {
            if let Some((cmd, data)) = protocol::parse_app_response(&resp) {
                if cmd == app::GET_APP_DEV_INFO {
                    if let Some(info) = AppDevInfo::parse(data) {
                        return Ok(info);
                    }
                }
            }
        }
    }
    Err(anyhow!("读取 App 设备信息超时或解析失败"))
}

/// 读 App 设备信息（默认 3s，兼容原有调用）
pub fn read_app_devinfo<T: Transport>(t: &mut T) -> Result<AppDevInfo> {
    read_app_devinfo_timeout(t, RESP_TIMEOUT * 2)
}

/// 单次读 Boot 设备信息（Boot cmd 0x10），对应官方 `GetDevInfo` 单次调用
pub fn read_devinfo_once<T: Transport>(t: &mut T, timeout: Duration) -> Result<DevInfo> {
    let frame = protocol::build_boot_frame(boot::GET_DEV_INFO, 0, &[]);
    t.send(&frame)?;
    let resp = recv_matching(t, boot::GET_DEV_INFO, timeout)?;
    let (cmd, _seq, data) =
        protocol::parse_boot_response(&resp).ok_or_else(|| anyhow!("Boot 设备信息响应解析失败"))?;
    if cmd != boot::GET_DEV_INFO {
        return Err(anyhow!("Boot 响应命令不匹配：{:#04X}", cmd));
    }
    DevInfo::parse(data).ok_or_else(|| anyhow!("Boot 设备信息数据不足"))
}

/// 读 Boot 设备信息（Boot cmd 0x10，21 字节），循环读到合法 Boot 帧为止，带发送重试
pub fn read_devinfo<T: Transport>(t: &mut T) -> Result<DevInfo> {
    for _ in 0..3 {
        let frame = protocol::build_boot_frame(boot::GET_DEV_INFO, 0, &[]);
        t.send(&frame)?;
        let deadline = Instant::now() + RESP_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(resp) = t.recv(Duration::from_millis(100)) {
                if let Some((cmd, _seq, data)) = protocol::parse_boot_response(&resp) {
                    if cmd == boot::GET_DEV_INFO {
                        if let Some(info) = DevInfo::parse(data) {
                            return Ok(info);
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(anyhow!("读取 Boot 设备信息失败"))
}

/// 发送一个固件块：0x11 头 → 0x12 开始 → 循环 0x13 分包 → 0x14 结束
pub fn send_block<T: Transport>(t: &mut T, block: &Block, block_index: usize) -> Result<()> {
    send_block_with_progress(t, block, block_index, &|sent, total| {
        if sent == 1 || (sent - 1) % 100 == 0 {
            eprintln!("    进度 {}/{} 包", sent - 1, total);
        }
    })
}

/// 发送一个固件块并回调分包进度 `(已发送包数, 总包数)`
pub fn send_block_with_progress<T: Transport>(
    t: &mut T,
    block: &Block,
    block_index: usize,
    on_chunk: &dyn Fn(usize, usize),
) -> Result<()> {
    check_status(boot_cmd(t, boot::SET_FW_INFO, 0, &block.header.raw)?, "SetFwInfo(0x11)")?;
    check_status(boot_cmd(t, boot::SET_START_SEND_FW, 0, &[])?, "SetStartSendFW(0x12)")?;

    let chunks = block.chunks();
    let total = chunks.len();
    for (i, chunk) in chunks.iter().enumerate() {
        let seq = i as u8;
        let mut retry = 0u32;
        loop {
            // 复刻原程序 SetSendData 返回映射：0=成功 / 4=设备拒绝(data[0]!=0) / 4096=超时或发送失败
            let code: u32 = match boot_cmd(t, boot::SET_SEND_DATA, seq, chunk) {
                Ok(0) => 0,
                Ok(_) => 4,
                Err(_) => 4096,
            };
            if code == 0 {
                break;
            }
            // 对齐 SendFwData 的 CMP #3 分支（SetSendData 实际不返回 3，防御性保留：直接中止不重试）
            if code == 3 {
                return Err(anyhow!("块{} 分包{} 发送失败(3)，中止", block_index, i));
            }
            // 其它非 0（4/4096）重试，累计超过 3 次中止（对齐 SendFwData: ++v20 > 3）
            retry += 1;
            if retry > MAX_RETRY {
                return Err(anyhow!(
                    "块{} 分包{} 重试超过{}次，中止（code={:#X}）",
                    block_index, i, MAX_RETRY, code
                ));
            }
        }
        on_chunk(i + 1, total);
    }

    check_status(boot_cmd(t, boot::SET_SEND_DATA_END, 0, &[])?, "SetSendDataEnd(0x14)")?;
    Ok(())
}

/// 跳转 APP（Boot cmd 0x15，data=[0xA0]）
pub fn start_app<T: Transport>(t: &mut T) -> Result<()> {
    check_status(boot_cmd(t, boot::SET_START_APP, 0, &[0xA0])?, "SetStartAPP(0x15)")
}

/// 等待设备重新枚举（VID/PID 可打开）
pub fn wait_reenumerate(vid: u16, pid: u16, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(api) = HidApi::new() {
            if api.open(vid, pid).is_ok() {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(anyhow!("等待设备重枚举超时（{:?}）", timeout))
}

/// 确保设备在 Boot 模式：若在 APP 则发 cmd 0x04 并等待重连，返回已连接的 transport 与 DevInfo。
/// 返回的 HidTransport 为 owned，调用方可继续用其发送块。
fn wait_boot_ready<T: Transport>(t: &mut T, progress: &dyn Fn(&str)) -> Result<()> {
    // 整体限时约 3s；每次探测用短超时，避免旧实现最坏拖到 ~45s
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(info) = read_app_devinfo_timeout(t, Duration::from_millis(300)) {
            if info.mode == 1 {
                progress("已确认 BOOT 模式");
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(anyhow!("0x03 未确认 BOOT 模式（3 秒超时）"))
}

/// 确保设备在 Boot 模式（严格复刻 UpdateFW__IntoBootloader）：
/// - App mode==1 → 已在 boot
/// - App mode==0 → 发 cmd 0x04 + sleep(100+800ms) + 重连 + WaitForBootUpgradeReady
/// - App 探测失败 → 回退 GetDevInfo(Boot 0x10)，run_flag >= 0xB0 判定已在 boot
pub fn ensure_boot(
    vid: u16,
    pid: u16,
    progress: &dyn Fn(&str),
) -> Result<(HidTransport, DevInfo)> {
    let api = HidApi::new()?;
    let mut t = HidTransport::open(&api, vid, pid)?;

    match read_app_devinfo(&mut t) {
        Ok(info) if info.mode == 1 => {
            progress("设备已在 BOOT 模式");
            let devinfo = read_devinfo(&mut t)?;
            Ok((t, devinfo))
        }
        Ok(_) => {
            let frame = protocol::build_app_frame(app::ENTER_BOOT, &[0x01]);
            t.send(&frame)?;
            progress("已发送进入 BOOT 命令，等待 900ms...");
            drop(t);
            std::thread::sleep(Duration::from_millis(900));
            wait_reenumerate(vid, pid, Duration::from_secs(5))?;
            let api2 = HidApi::new()?;
            let mut t2 = HidTransport::open(&api2, vid, pid)?;
            wait_boot_ready(&mut t2, progress)?;
            let devinfo = read_devinfo(&mut t2)?;
            Ok((t2, devinfo))
        }
        Err(e) => {
            progress(&format!("App 探测失败（{}），回退 Boot 协议", e));
            let devinfo = read_devinfo(&mut t)?;
            if devinfo.run_flag >= 0xB0 {
                progress("设备已在 boot 模式（run_flag>=0xB0）");
                Ok((t, devinfo))
            } else {
                Err(anyhow!(
                    "Boot 协议探测失败：run_flag={:#04X}（需 >=0xB0）",
                    devinfo.run_flag
                ))
            }
        }
    }
}

/// 完整升级：确保 Boot → 校验 DevType → 逐块发送 → 跳 APP → 等待重连 → 回读版本
pub fn upgrade(
    vid: u16,
    pid: u16,
    atk: &AtkFile,
    progress: &dyn Fn(&str),
) -> Result<AppDevInfo> {
    upgrade_with_progress(vid, pid, atk, progress, &|_| {})
}

/// 完整升级（带 `0.0..=1.0` 浮点进度回调）
pub fn upgrade_with_progress(
    vid: u16,
    pid: u16,
    atk: &AtkFile,
    progress: &dyn Fn(&str),
    on_progress: &dyn Fn(f32),
) -> Result<AppDevInfo> {
    let header = atk.first_header();
    progress("准备进入 Bootloader...");
    on_progress(0.10);
    let (mut t, devinfo) = ensure_boot(vid, pid, progress)?;
    progress(&format!(
        "Boot 就绪：DevType={:#06X} 硬件=V{}.{} 固件=V{}.{}",
        devinfo.dev_type,
        devinfo.hw_version / 10,
        devinfo.hw_version % 10,
        devinfo.fw_version / 10,
        devinfo.fw_version % 10
    ));
    if devinfo.dev_type != header.dev_type {
        return Err(anyhow!(
            "DevType 不匹配：设备 {:#06X} ≠ 固件 {:#06X}",
            devinfo.dev_type,
            header.dev_type
        ));
    }
    on_progress(0.15);

    let total_chunks: usize = atk
        .blocks
        .iter()
        .map(|b| b.payload.len().div_ceil(b.header.chunk.max(1) as usize))
        .sum::<usize>()
        .max(1);
    let mut sent_before = 0usize;

    for (idx, block) in atk.blocks.iter().enumerate() {
        let nchunks = block
            .payload
            .len()
            .div_ceil(block.header.chunk.max(1) as usize);
        progress(&format!(
            "发送块 {}/{}：{} 字节，{} 包",
            idx + 1,
            atk.blocks.len(),
            block.payload.len(),
            nchunks
        ));
        send_block_with_progress(&mut t, block, idx, &|sent, _block_total| {
            if sent % 10 == 0 || sent == nchunks {
                let frac = (sent_before + sent) as f32 / total_chunks as f32;
                on_progress(0.15 + 0.75 * frac);
            }
        })?;
        sent_before += nchunks;
    }

    progress("跳转 APP...");
    on_progress(0.95);
    start_app(&mut t)?;
    drop(t);

    progress("等待设备重新枚举...");
    wait_reenumerate(vid, pid, Duration::from_secs(5))?;
    let api = HidApi::new()?;
    let mut t2 = HidTransport::open(&api, vid, pid)?;
    let info = read_app_devinfo(&mut t2)?;
    if info.mode != 0 {
        return Err(anyhow!(
            "升级后设备仍处于 BOOT 模式（mode={}），跳转 APP 未生效",
            info.mode
        ));
    }
    if info.fw_version != header.fw_ver {
        progress(&format!(
            "警告：回读固件版本 V{}.{} 与固件包 V{}.{} 不一致",
            info.fw_version / 10,
            info.fw_version % 10,
            header.fw_ver / 10,
            header.fw_ver % 10
        ));
    }
    on_progress(1.0);
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atk::FirmwareHeader;

    #[test]
    fn test_check_status() {
        assert!(check_status(0, "ok").is_ok());
        assert!(check_status(4, "reject").is_err());
    }

    #[test]
    fn test_fw_info_frame_uses_13_byte_header() {
        let head = [
            0x00u8, 0x12, 0x0a, 0x0b, 0xa0, 0x20, 0x0c, 0x7a, 0x00, 0x00, 0x1a, 0x07, 0x14,
        ];
        let h = FirmwareHeader::parse(&head).unwrap();
        let frame = protocol::build_boot_frame(boot::SET_FW_INFO, 0, &h.raw);
        assert_eq!(frame[0], 0xAF);
        assert_eq!(frame[1], 0x11);
        assert_eq!(frame[3], 13);
        assert_eq!(frame.len(), 4 + 13 + 1);
        let sum: u8 = frame[..frame.len() - 1]
            .iter()
            .fold(0u8, |a, &b| a.wrapping_add(b));
        assert_eq!(frame[frame.len() - 1], sum.wrapping_neg());
    }
}

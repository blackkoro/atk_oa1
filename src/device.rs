//! OA1 设备抽象：连接管理、状态查询、实时采样、校准与固件升级

use crate::atk::AtkFile;
use crate::firmware;
use crate::protocol::{self, app, boot};
use crate::snapshot::{AppDevInfo, CollectReport, DevInfo};
use crate::transport::{recv_matching, HidTransport, Transport};
use anyhow::{anyhow, Result};
use hidapi::HidApi;
use std::time::Duration;

/// 连接时的单次探测超时（官方 GetAppDevInfo / GetDevInfo 均为单次约 1s）
const CONNECT_PROBE_TIMEOUT: Duration = Duration::from_millis(1000);

/// 扫描到的 HID 设备条目
#[derive(Debug, Clone)]
pub struct DeviceEntry {
    pub vid: u16,
    pub pid: u16,
    pub label: String,
}

/// 设备版本与运行模式信息
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceInfo {
    pub fw_ver: u8,
    pub hw_ver: u8,
    pub mode: u8,
}

/// 已连接的 OA1 设备句柄
pub struct Device {
    transport: HidTransport,
    vid: u16,
    pid: u16,
    info: DeviceInfo,
}

impl Device {
    /// 扫描当前可用的 ATK-OA1 设备
    pub fn scan() -> Vec<DeviceEntry> {
        let Ok(api) = HidApi::new() else {
            return Vec::new();
        };
        HidTransport::list(&api)
            .into_iter()
            .filter_map(|(vid, pid, product, _serial)| {
                let p = product.as_str();
                if p.contains("ATK") || p.contains("OA1") || vid == 0x36B7 {
                    let name = if p.is_empty() { "ATK-OA1" } else { p };
                    Some(DeviceEntry {
                        vid,
                        pid,
                        label: format!("{} ({:04X}:{:04X})", name, vid, pid),
                    })
                } else {
                    None
                }
            })
            .collect()
    }

    /// 打开指定 VID/PID 的设备并读取版本与模式信息
    pub fn open(vid: u16, pid: u16) -> Result<Self> {
        let api = HidApi::new()?;
        let mut transport = HidTransport::open(&api, vid, pid)?;
        let info = if let Ok(app_info) =
            firmware::read_app_devinfo_timeout(&mut transport, CONNECT_PROBE_TIMEOUT)
        {
            DeviceInfo {
                fw_ver: app_info.fw_version,
                hw_ver: app_info.hw_version,
                mode: app_info.mode,
            }
        } else if let Ok(boot_info) =
            firmware::read_devinfo_once(&mut transport, CONNECT_PROBE_TIMEOUT)
        {
            DeviceInfo {
                fw_ver: boot_info.fw_version,
                hw_ver: boot_info.hw_version,
                mode: 1,
            }
        } else {
            return Err(anyhow!("无法读取设备信息（App 0x03 / Boot 0x10 均无响应）"));
        };
        Ok(Self {
            transport,
            vid,
            pid,
            info,
        })
    }

    pub fn vid(&self) -> u16 {
        self.vid
    }

    pub fn pid(&self) -> u16 {
        self.pid
    }

    pub fn name(&self) -> &str {
        self.transport.name()
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    pub fn is_app_mode(&self) -> bool {
        self.info.mode == 0
    }

    /// 轮询一次设备状态（复刻官方 500ms 轮询）：
    /// 1. 发送 App `0x03 [0x01]` 读取设备信息/模式（官方 `GetAppDevInfo`）
    /// 2. APP 模式下被动等待设备主动周期上报的 `0x02` 采集报告（官方 `WaitCollectReport`）
    ///
    /// 注意：`0x02` 由设备主动上报，**不能主动发送**。
    /// 返回 `Ok(None)` 表示设备处于 BOOT 模式或本周期暂无采集上报。
    pub fn poll_snapshot(&mut self) -> Result<Option<CollectReport>> {
        // 丢弃上一次超时请求可能遗留的 0x03 响应（官方 DiscardPendingBuffers）
        self.transport.discard_pending(app::GET_APP_DEV_INFO);
        let frame = protocol::build_app_frame(app::GET_APP_DEV_INFO, &[0x01]);
        self.transport.send(&frame)?;
        let resp = match recv_matching(
            &mut self.transport,
            app::GET_APP_DEV_INFO,
            Duration::from_millis(1000),
        ) {
            Ok(resp) => resp,
            Err(e) => {
                // 官方 GetAppDevInfo 失败时改发 Boot 0x10（GetDevInfo）确认设备状态
                if !self.transport.is_connected() {
                    return Err(e);
                }
                return match self.read_boot_info() {
                    Some(info) => {
                        self.info = info;
                        Ok(None)
                    }
                    None => Err(e),
                };
            }
        };
        let (cmd, data) = protocol::parse_app_response(&resp)
            .ok_or_else(|| anyhow!("App 设备信息响应解析失败：{}", hex::encode(&resp)))?;
        if cmd != app::GET_APP_DEV_INFO {
            return Ok(None);
        }
        let info = AppDevInfo::parse(data)
            .ok_or_else(|| anyhow!("App 设备信息数据不足：{}", hex::encode(data)))?;
        self.info = DeviceInfo {
            fw_ver: info.fw_version,
            hw_ver: info.hw_version,
            mode: info.mode,
        };

        // BOOT 模式：官方此处只生成 Boot 快照，不发送任何新命令
        if info.mode != 0 {
            return Ok(None);
        }

        // 0x02 是设备主动上报，这里只从常驻读取线程的队列中等待
        match recv_matching(
            &mut self.transport,
            app::COLLECT_REPORT,
            Duration::from_millis(600),
        ) {
            Ok(resp) => Ok(protocol::parse_app_response(&resp)
                .filter(|(cmd, _)| *cmd == app::COLLECT_REPORT)
                .and_then(|(_, data)| CollectReport::parse(data))),
            Err(e) => {
                // 通道已断则向上传播，否则只是本周期没有上报
                if self.transport.is_connected() {
                    Ok(None)
                } else {
                    Err(e)
                }
            }
        }
    }

    /// 单次读取 Boot 设备信息（官方 `GetDevInfo`，超时 1000ms）
    fn read_boot_info(&mut self) -> Option<DeviceInfo> {
        self.transport.discard_pending(boot::GET_DEV_INFO);
        let frame = protocol::build_boot_frame(boot::GET_DEV_INFO, 0, &[]);
        if self.transport.send(&frame).is_err() {
            return None;
        }
        let resp = recv_matching(
            &mut self.transport,
            boot::GET_DEV_INFO,
            Duration::from_millis(1000),
        )
        .ok()?;
        let (cmd, _seq, data) = protocol::parse_boot_response(&resp)?;
        if cmd != boot::GET_DEV_INFO {
            return None;
        }
        let info = DevInfo::parse(data)?;
        Some(DeviceInfo {
            fw_ver: info.fw_version,
            hw_ver: info.hw_version,
            mode: 1,
        })
    }

    /// HID 底层通道是否仍然存活（供 GUI 做断连检测）
    pub fn is_connected(&self) -> bool {
        self.transport.is_connected()
    }

    /// 下发 CC / AC 校准（vbus/gbus 需在 0~1200 mΩ 之间）
    pub fn calibrate(&mut self, cmd: u8, vbus: u16, gbus: u16, factory: bool) -> Result<()> {
        if vbus > 1200 || gbus > 1200 {
            return Err(anyhow!("校准值需在 0~1200 之间（vbus={} gbus={}）", vbus, gbus));
        }
        if !self.is_app_mode() {
            return Err(anyhow!("设备不在 APP 模式（mode={}），无法校准", self.info.mode));
        }
        let mut data = Vec::with_capacity(5);
        data.push(if factory { 1 } else { 0 });
        data.extend_from_slice(&vbus.to_le_bytes());
        data.extend_from_slice(&gbus.to_le_bytes());
        let frame = protocol::build_app_frame(cmd, &data);
        self.transport.send(&frame)?;
        let resp = recv_matching(&mut self.transport, cmd, Duration::from_millis(2000))?;
        match protocol::parse_app_response(&resp) {
            Some((c, _)) if c == cmd => Ok(()),
            _ => Err(anyhow!("校准响应异常：{}", hex::encode(&resp))),
        }
    }

    /// 恢复出厂校准
    pub fn restore_factory(&mut self) -> Result<()> {
        if !self.is_app_mode() {
            return Err(anyhow!("设备不在 APP 模式（mode={}），无法重置", self.info.mode));
        }
        let frame = protocol::build_app_frame(app::RESTORE_FACTORY, &[0x01]);
        self.transport.send(&frame)?;
        let resp = recv_matching(
            &mut self.transport,
            app::RESTORE_FACTORY,
            Duration::from_millis(2000),
        )?;
        match protocol::parse_app_response(&resp) {
            Some((c, _)) if c == app::RESTORE_FACTORY => Ok(()),
            _ => Err(anyhow!("恢复出厂响应异常：{}", hex::encode(&resp))),
        }
    }

    /// 执行固件升级（释放当前 HID 句柄以配合 Boot 重枚举），完成后重新打开设备
    pub fn upgrade(
        self,
        atk: &AtkFile,
        log: &dyn Fn(&str),
        on_progress: &dyn Fn(f32),
    ) -> Result<Self> {
        let vid = self.vid;
        let pid = self.pid;
        drop(self.transport);
        let app_info = firmware::upgrade_with_progress(vid, pid, atk, log, on_progress)?;
        let mut reopened = Self::open(vid, pid)?;
        reopened.info = DeviceInfo {
            fw_ver: app_info.fw_version,
            hw_ver: app_info.hw_version,
            mode: app_info.mode,
        };
        Ok(reopened)
    }
}

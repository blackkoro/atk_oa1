//! OA1 设备抽象：连接管理、状态查询、实时采样、校准与固件升级

use crate::atk::AtkFile;
use crate::firmware;
use crate::protocol::{self, app};
use crate::snapshot::CollectReport;
use crate::transport::{recv_matching, HidTransport, Transport};
use anyhow::{anyhow, Result};
use hidapi::HidApi;
use std::time::Duration;

/// 扫描到的 HID 设备条目
#[derive(Debug, Clone)]
pub struct DeviceEntry {
    pub vid: u16,
    pub pid: u16,
    pub label: String,
}

/// 设备版本与运行模式信息
#[derive(Debug, Clone, Copy)]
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
        let info = if let Ok(app_info) = firmware::read_app_devinfo(&mut transport) {
            DeviceInfo {
                fw_ver: app_info.fw_version,
                hw_ver: app_info.hw_version,
                mode: app_info.mode,
            }
        } else if let Ok(boot_info) = firmware::read_devinfo(&mut transport) {
            DeviceInfo {
                fw_ver: boot_info.fw_version,
                hw_ver: boot_info.hw_version,
                mode: 1,
            }
        } else {
            DeviceInfo {
                fw_ver: 0,
                hw_ver: 0,
                mode: 0,
            }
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

    /// 读取一次实时采集快照（仅 APP 模式有效）
    pub fn poll_snapshot(&mut self) -> Result<Option<CollectReport>> {
        let frame = protocol::build_app_frame(app::COLLECT_REPORT, &[]);
        self.transport.send(&frame)?;
        let resp = recv_matching(
            &mut self.transport,
            app::COLLECT_REPORT,
            Duration::from_millis(400),
        )?;
        if let Some((cmd, data)) = protocol::parse_app_response(&resp) {
            if cmd == app::COLLECT_REPORT {
                return Ok(CollectReport::parse(data));
            }
        }
        Ok(None)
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

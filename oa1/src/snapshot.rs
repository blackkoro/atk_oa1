//! 设备快照解析：采集报告、设备信息

/// 超量程标记
pub const OVER_RANGE: u16 = 0xFFFF;

/// 6 路线缆名称（connectState bit0~bit5 顺序，对应原程序 LineStateItemViewModel）
pub const LINE_NAMES: [&str; 6] = ["DP", "DM", "CC1", "CC2", "SBU1", "SBU2"];

/// CC / AC 线材类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CableType {
    Cc,
    Ac,
    Unknown(u8),
}

/// 采集报告（App cmd 0x02 响应，data 7 字节）
#[derive(Debug, Clone)]
pub struct CollectReport {
    /// byte0 = pairState 线对状态位掩码
    pub pair_state: u8,
    /// byte1 = cableType（1=CC, 2=AC）
    pub cable_type: CableType,
    /// byte2 = connectState 连接状态位掩码，bit0~5 对应 DP/DM/CC1/CC2/SBU1/SBU2
    pub connect_state: u8,
    /// VBUS 线阻（u16 LE @3，快照 +16），mΩ
    pub vbus_mohm: u16,
    /// GBUS 线阻（u16 LE @5，快照 +18），mΩ
    pub gbus_mohm: u16,
}

impl CollectReport {
    /// 解析 7 字节采集报告
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 7 {
            return None;
        }
        let pair_state = data[0];
        // 线材类型在 data[1]（快照 byte25，见 ApplySnapshot 0x1007253e0）
        let cable_type = match data[1] {
            1 => CableType::Cc,
            2 => CableType::Ac,
            other => CableType::Unknown(other),
        };
        let connect_state = data[2];
        // data[3..4] = VBUS 线阻，data[5..6] = GBUS 线阻（见 CreateApp/DescribeSnapshot）
        let vbus_mohm = u16::from_le_bytes([data[3], data[4]]);
        let gbus_mohm = u16::from_le_bytes([data[5], data[6]]);
        Some(Self {
            pair_state,
            cable_type,
            connect_state,
            vbus_mohm,
            gbus_mohm,
        })
    }

    /// 6 路线缆通断状态，顺序对应 LINE_NAMES（DP/DM/CC1/CC2/SBU1/SBU2）
    pub fn line_states(&self) -> [bool; 6] {
        let mut out = [false; 6];
        for i in 0..6 {
            out[i] = self.connect_state & (1 << i) != 0;
        }
        out
    }

    /// 总阻值 = VBUS + GBUS（任一超量程则返回 None）
    pub fn total_mohm(&self) -> Option<u32> {
        if self.vbus_mohm == OVER_RANGE || self.gbus_mohm == OVER_RANGE {
            return None;
        }
        Some(self.vbus_mohm as u32 + self.gbus_mohm as u32)
    }

    /// 阻值显示：超量程显示 "0L"，否则 4 位数字
    pub fn display_mohm(v: u16) -> String {
        if v == OVER_RANGE {
            "0L".to_string()
        } else {
            format!("{:04}", v)
        }
    }
}

/// Boot 设备信息（Boot cmd 0x10 响应，data 21 字节）
#[derive(Debug, Clone)]
pub struct DevInfo {
    /// u16@0 = DevType（固件与设备型号匹配用，不是版本）
    pub dev_type: u16,
    /// byte2 = 硬件版本，byte3 = 固件版本（V{byte/10}）
    pub hw_version: u8,
    pub fw_version: u8,
    /// byte4 高/低 4bit = APP/BOOT 固件块数；byte5 = Run flag
    pub app_blocks: u8,
    pub boot_blocks: u8,
    pub run_flag: u8,
    /// byte6..17 = 序列号
    pub serial: [u8; 12],
}

impl DevInfo {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 21 {
            return None;
        }
        let mut serial = [0u8; 12];
        serial.copy_from_slice(&data[6..18]);
        Some(Self {
            dev_type: u16::from_le_bytes([data[0], data[1]]),
            hw_version: data[2],
            fw_version: data[3],
            app_blocks: data[4] & 0x0F,
            boot_blocks: data[4] >> 4,
            run_flag: data[5],
            serial,
        })
    }

    pub fn serial_string(&self) -> String {
        String::from_utf8_lossy(&self.serial).trim_end_matches('\0').to_string()
    }
}

/// App 设备信息（App cmd 0x03 响应，data 3 字节）
#[derive(Debug, Clone)]
pub struct AppDevInfo {
    /// 运行模式：0=APP, 1=BOOT（UI 据此决定是否显示版本）
    pub mode: u8,
    /// 硬件版本（byte1），显示 V{byte/10}
    pub hw_version: u8,
    /// 固件版本（byte2），显示 V{byte/10}
    pub fw_version: u8,
}

impl AppDevInfo {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 3 {
            return None;
        }
        Some(Self {
            mode: data[0],
            hw_version: data[1],
            fw_version: data[2],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_collect_report() {
        // data[1]=1 → CC；VBUS=0x0010=16，GBUS=0x0020=32（小端）
        let data = [0x01, 0x01, 0x03, 0x10, 0x00, 0x20, 0x00];
        let r = CollectReport::parse(&data).unwrap();
        assert_eq!(r.cable_type, CableType::Cc);
        assert_eq!(r.vbus_mohm, 16);
        assert_eq!(r.gbus_mohm, 32);
        assert_eq!(r.total_mohm(), Some(48));
    }

    #[test]
    fn test_collect_report_over_range() {
        // data[1]=2 → AC；左超量程 0xFFFF
        let data = [0x01, 0x02, 0x03, 0xFF, 0xFF, 0x20, 0x00];
        let r = CollectReport::parse(&data).unwrap();
        assert_eq!(r.cable_type, CableType::Ac);
        assert_eq!(r.total_mohm(), None);
        assert_eq!(CollectReport::display_mohm(r.vbus_mohm), "0L");
        assert_eq!(CollectReport::display_mohm(16), "0016");
    }

    #[test]
    fn test_dev_info() {
        let mut data = vec![0x34, 0x12]; // DevType = 0x1234
        data.extend_from_slice(&[0x0a, 0x0b]); // hw=0x0a(V1.0), fw=0x0b(V1.1)
        data.extend_from_slice(&[0x21]); // APP块=1, BOOT块=2
        data.extend_from_slice(&[0x80]); // Run flag
        data.extend_from_slice(b"SN1234567890");
        data.extend_from_slice(&[0x01, 0x02, 0x03]);
        let info = DevInfo::parse(&data).unwrap();
        assert_eq!(info.dev_type, 0x1234);
        assert_eq!(info.hw_version, 0x0a);
        assert_eq!(info.fw_version, 0x0b);
        assert_eq!(info.app_blocks, 1);
        assert_eq!(info.boot_blocks, 2);
        assert_eq!(info.serial_string(), "SN1234567890");
    }

    #[test]
    fn test_app_dev_info() {
        let info = AppDevInfo::parse(&[0x00, 0x0A, 0x0B]).unwrap();
        assert_eq!(info.mode, 0); // APP
        assert_eq!(info.hw_version, 10); // V1.0
        assert_eq!(info.fw_version, 11); // V1.1
    }
}

//! OA1 通信协议：帧编解码、校验、命令码
//! 逆向来源：atk_oa1.i64（见协议文档）

/// 主机发送帧头
pub const HEADER_TX: u8 = 0xAF;
/// 设备响应帧头
pub const HEADER_RX: u8 = 0xDF;
/// App 帧尾
pub const APP_TAIL: u8 = 0xFF;

/// Boot 命令码（完整协议定义，部分命令供后续固件升级/校准功能使用）
#[allow(dead_code)]
pub mod boot {
    pub const GET_DEV_INFO: u8 = 0x10;
    pub const SET_FW_INFO: u8 = 0x11;
    pub const SET_START_SEND_FW: u8 = 0x12;
    pub const SET_SEND_DATA: u8 = 0x13;
    pub const SET_SEND_DATA_END: u8 = 0x14;
    pub const SET_START_APP: u8 = 0x15;
}

/// App 命令码（完整协议定义，校准/进 Boot 等命令供后续功能使用）
#[allow(dead_code)]
pub mod app {
    pub const COLLECT_REPORT: u8 = 0x02;
    pub const GET_APP_DEV_INFO: u8 = 0x03;
    pub const ENTER_BOOT: u8 = 0x04;
    pub const CALIB_CC: u8 = 0x05;
    pub const CALIB_AC: u8 = 0x06;
    pub const RESTORE_FACTORY: u8 = 0x07;
}

/// 校验和：(0 - sum(bytes)) & 0xFF
/// 所有参与字节相加（含校验位）结果为 0 mod 256
pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b)).wrapping_neg()
}

/// 封装 Boot 请求帧：AF cmd sub len data chk
pub fn build_boot_frame(cmd: u8, sub: u8, data: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + data.len());
    frame.push(HEADER_TX);
    frame.push(cmd);
    frame.push(sub);
    frame.push(data.len() as u8);
    frame.extend_from_slice(data);
    let chk = checksum(&frame);
    frame.push(chk);
    frame
}

/// 封装 App 请求帧：AF cmd len data chk FF
pub fn build_app_frame(cmd: u8, data: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + data.len());
    frame.push(HEADER_TX);
    frame.push(cmd);
    frame.push(data.len() as u8);
    frame.extend_from_slice(data);
    let chk = checksum(&frame);
    frame.push(chk);
    frame.push(APP_TAIL);
    frame
}

/// 解析 Boot 响应帧：DF cmd sub len data chk
/// 返回 (cmd, sub, data)，校验失败返回 None
pub fn parse_boot_response(frame: &[u8]) -> Option<(u8, u8, &[u8])> {
    if frame.len() < 5 {
        return None;
    }
    if frame[0] != HEADER_RX {
        return None;
    }
    let cmd = frame[1];
    let sub = frame[2];
    let len = frame[3] as usize;
    if frame.len() < 4 + len + 1 {
        return None;
    }
    let data = &frame[4..4 + len];
    let chk = frame[4 + len];
    // 校验范围：帧头 + cmd + sub + len + data（不含 chk）
    if checksum(&frame[..4 + len]) != chk {
        return None;
    }
    Some((cmd, sub, data))
}

/// 解析 App 响应帧：DF cmd len data chk FF
/// 返回 (cmd, data)，校验失败返回 None
pub fn parse_app_response(frame: &[u8]) -> Option<(u8, &[u8])> {
    if frame.len() < 5 {
        return None;
    }
    if frame[0] != HEADER_RX {
        return None;
    }
    let cmd = frame[1];
    let len = frame[2] as usize;
    // 帧占 3 + len + chk + FF 字节；HID 缓冲区剩余为 0 填充，不能看 frame[len-1]
    if frame.len() < 3 + len + 2 {
        return None;
    }
    if frame[3 + len + 1] != APP_TAIL {
        return None;
    }
    let data = &frame[3..3 + len];
    let chk = frame[3 + len];
    // 校验范围：帧头 + cmd + len + data（不含 chk，不含 FF）
    if checksum(&frame[..3 + len]) != chk {
        return None;
    }
    Some((cmd, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_checksum() {
        // 例：0xAF + 0x10 + 0x00 + 0x00 = 0xBF，校验 = -0xBF = 0x41
        let bytes = [0xAF, 0x10, 0x00, 0x00];
        assert_eq!(checksum(&bytes), 0x41);
        // 全 0
        assert_eq!(checksum(&[0, 0, 0]), 0x00);
    }

    #[test]
    fn test_build_boot_frame() {
        let frame = build_boot_frame(boot::GET_DEV_INFO, 0, &[]);
        assert_eq!(frame, vec![0xAF, 0x10, 0x00, 0x00, 0x41]);
    }

    #[test]
    fn test_build_app_frame() {
        // AF 03 01 01 [chk] FF；sum = 0xAF+0x03+0x01+0x01 = 0xB4，chk = 0x4C
        let frame = build_app_frame(app::GET_APP_DEV_INFO, &[0x01]);
        assert_eq!(frame, vec![0xAF, 0x03, 0x01, 0x01, 0x4C, 0xFF]);
    }

    #[test]
    fn test_parse_boot_response() {
        // 构造响应：DF 10 00 02 12 34 [chk]；sum = 0xDF+0x10+0+2+0x12+0x34 = 0x137 -> 0x37，chk = 0xC9
        let mut frame = vec![0xDF, 0x10, 0x00, 0x02, 0x12, 0x34];
        let chk = checksum(&frame);
        frame.push(chk);
        let (cmd, sub, data) = parse_boot_response(&frame).unwrap();
        assert_eq!(cmd, 0x10);
        assert_eq!(sub, 0x00);
        assert_eq!(data, &[0x12, 0x34]);
    }

    #[test]
    fn test_parse_boot_response_bad_checksum() {
        let frame = vec![0xDF, 0x10, 0x00, 0x02, 0x12, 0x34, 0x00];
        assert!(parse_boot_response(&frame).is_none());
    }

    #[test]
    fn test_parse_app_response() {
        // DF 02 07 [data7] [chk] FF
        let mut frame = vec![0xDF, 0x02, 0x07, 0x01, 0x02, 0x01, 0x10, 0x00, 0x20, 0x00];
        let chk = checksum(&frame);
        frame.push(chk);
        frame.push(0xFF);
        let (cmd, data) = parse_app_response(&frame).unwrap();
        assert_eq!(cmd, 0x02);
        assert_eq!(data.len(), 7);
    }

    #[test]
    fn test_parse_app_response_bad_tail() {
        let frame = vec![0xDF, 0x02, 0x00, 0x00, 0x00];
        assert!(parse_app_response(&frame).is_none());
    }
}

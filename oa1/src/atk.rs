//! .atk 固件包解析
//! 格式：[13 字节头][payload] 的块序列，可包含多个块

use anyhow::{anyhow, Result};

/// 固件块头（13 字节）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareHeader {
    /// u16@0 — 设备型号，用于与设备 DevInfo 匹配
    pub dev_type: u16,
    /// byte2 — 硬件版本（显示 V{byte/10}）
    pub hw_ver: u8,
    /// byte3 — 固件版本（显示 V{byte/10}）
    pub fw_ver: u8,
    /// byte4 — 低 4bit APP 块数，高 4bit BOOT 块数
    pub app_blocks: u8,
    pub boot_blocks: u8,
    /// byte5 — 分包大小（每包字节数）
    pub chunk: u8,
    /// u32@6 — payload 长度（小端）
    pub payload_len: u32,
    /// 原始 13 字节（升级时 cmd 0x11 的 data 原样发送）
    pub raw: [u8; 13],
}

impl FirmwareHeader {
    pub const SIZE: usize = 13;

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < Self::SIZE {
            return Err(anyhow!("固件头长度不足：{} < 13", bytes.len()));
        }
        let mut raw = [0u8; 13];
        raw.copy_from_slice(&bytes[..13]);
        let payload_len = u32::from_le_bytes([raw[6], raw[7], raw[8], raw[9]]);
        let chunk = raw[5];
        if chunk == 0 || chunk as usize > 59 {
            return Err(anyhow!("无效的分包大小 byte5={}（需在 1..=59）", chunk));
        }
        Ok(Self {
            dev_type: u16::from_le_bytes([raw[0], raw[1]]),
            hw_ver: raw[2],
            fw_ver: raw[3],
            app_blocks: raw[4] & 0x0F,
            boot_blocks: raw[4] >> 4,
            chunk,
            payload_len,
            raw,
        })
    }
}

/// 一个固件块 = 头 + payload
#[derive(Debug, Clone)]
pub struct Block {
    pub header: FirmwareHeader,
    pub payload: Vec<u8>,
}

impl Block {
    /// 按头的分包大小切片
    pub fn chunks(&self) -> Vec<&[u8]> {
        self.payload.chunks(self.header.chunk as usize).collect()
    }
}

/// .atk 固件包（一个或多个块）
#[derive(Debug, Clone)]
pub struct AtkFile {
    pub blocks: Vec<Block>,
}

impl AtkFile {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < FirmwareHeader::SIZE {
            return Err(anyhow!("固件文件过短：{} 字节", data.len()));
        }
        let mut blocks = Vec::new();
        let mut off = 0usize;
        while off < data.len() {
            let header = FirmwareHeader::parse(&data[off..])?;
            let payload_len = header.payload_len as usize;
            let start = off + FirmwareHeader::SIZE;
            if start + payload_len > data.len() {
                return Err(anyhow!(
                    "块 @0x{:x} payload 越界：需要 {} 字节，剩余 {}",
                    off,
                    payload_len,
                    data.len() - start
                ));
            }
            if payload_len == 0 {
                return Err(anyhow!("块 @0x{:x} payload 长度为 0", off));
            }
            let payload = data[start..start + payload_len].to_vec();
            off = start + payload_len;
            blocks.push(Block { header, payload });
        }
        if blocks.is_empty() {
            return Err(anyhow!("未解析到任何固件块"));
        }
        Ok(Self { blocks })
    }

    /// 第一块的头（用于版本校验）
    pub fn first_header(&self) -> &FirmwareHeader {
        &self.blocks[0].header
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 实测 V1.1 固件头
    const HEAD: [u8; 13] = [
        0x00, 0x12, 0x0a, 0x0b, 0xa0, 0x20, 0x0c, 0x7a, 0x00, 0x00, 0x1a, 0x07, 0x14,
    ];

    #[test]
    fn test_header_parse() {
        let h = FirmwareHeader::parse(&HEAD).unwrap();
        assert_eq!(h.dev_type, 0x1200);
        assert_eq!(h.hw_ver, 0x0a);
        assert_eq!(h.fw_ver, 0x0b);
        assert_eq!(h.chunk, 32);
        assert_eq!(h.payload_len, 31244);
        assert_eq!(h.raw, HEAD);
    }

    #[test]
    fn test_header_bad_chunk() {
        let mut bad = HEAD;
        bad[5] = 0;
        assert!(FirmwareHeader::parse(&bad).is_err());
    }

    #[test]
    fn test_atk_single_block() {
        // 1 块：头 + 100 字节 payload（分包 32 → 4 包）
        let mut data = HEAD.to_vec();
        data[6..10].copy_from_slice(&(100u32).to_le_bytes());
        let header = FirmwareHeader::parse(&data).unwrap();
        let mut payload = vec![0u8; 100];
        payload[0] = 0xAA;
        data.extend_from_slice(&payload);
        let atk = AtkFile::parse(&data).unwrap();
        assert_eq!(atk.blocks.len(), 1);
        assert_eq!(atk.blocks[0].payload.len(), 100);
        assert_eq!(atk.blocks[0].chunks().len(), 4);
        assert_eq!(atk.blocks[0].chunks()[0][0], 0xAA);
        assert_eq!(header.fw_ver, 0x0b);
    }

    #[test]
    fn test_atk_multi_block() {
        // 2 块：每块头 + 32 字节 payload
        let mut data = Vec::new();
        for _ in 0..2 {
            let mut h = HEAD;
            h[6..10].copy_from_slice(&(32u32).to_le_bytes());
            data.extend_from_slice(&h);
            data.extend_from_slice(&[0x42u8; 32]);
        }
        let atk = AtkFile::parse(&data).unwrap();
        assert_eq!(atk.blocks.len(), 2);
        assert!(atk.blocks.iter().all(|b| b.payload.len() == 32));
    }

    #[test]
    fn test_atk_truncated() {
        let mut data = HEAD.to_vec();
        data[6..10].copy_from_slice(&(100u32).to_le_bytes());
        data.extend_from_slice(&[0u8; 10]); // 声明 100 实际 10
        assert!(AtkFile::parse(&data).is_err());
    }
}

//! OA1 共享库：协议 / 传输 / 设备快照 / 固件包 / 在线下载 / 升级 / 校准
//! CLI（src/main.rs）与 GUI（src/bin/gui.rs）共享

pub mod atk;
pub mod device;
pub mod download;
pub mod firmware;
pub mod protocol;
pub mod snapshot;
pub mod transport;

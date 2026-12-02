# ATK-OA1 上位机（Rust 跨平台版）

正点原子 USB 线阻测量模块 **ATK-OA1** 的跨平台上位机工具，使用纯 Rust 编写，提供图形界面（`oa1-gui`）与命令行工具（`oa1`），支持 Windows、macOS 与 Linux。

## 功能特性

- **设备管理**：自动扫描并连接 ATK-OA1 HID 设备，实时显示固件版本、硬件版本与运行模式（`APP` / `BOOT`）。
- **功能信息（实时测量）**：
  - 实时读取并显示 `VBUS`、`GBUS` 与总线阻值（支持超量程显示 `0L`）。
  - 自动识别 `A-C` / `C-C` 线缆类型。
  - 实时显示 `DP`、`DM`、`CC1`、`CC2`、`SBU1`、`SBU2` 六路线缆导通状态。
- **固件升级**：
  - 支持在线拉取官方版本列表（Manifest）并下载最新固件，或选择本地 `.atk` 固件包。
  - 自动完成进入 Bootloader、型号校验、分包传输（带实时进度条）与重枚举回读版本。
- **校准功能**：
  - 支持 `CC` 线与 `AC` 线的 `VBUS` / `GBUS` 用户校准（`0 ~ 1200 mΩ`）。
  - 支持一键恢复出厂校准。

## 目录结构

```text
.
├── .github/workflows/release.yml   # Tag 触发的三端自动构建与 Release 工作流
├── assets/                         # 应用图标与界面资源（Git LFS 跟踪）
├── docs/                           # 协议逆向与验证文档
├── src/
│   ├── bin/gui.rs                  # egui/eframe 图形界面 (oa1-gui)
│   ├── main.rs                     # CLI 入口 (oa1)
│   ├── lib.rs                      # 共享库导出
│   ├── device.rs                   # 设备连接、采样、校准抽象
│   ├── firmware.rs                 # Bootloader 升级状态机
│   ├── download.rs                 # 在线固件清单与包下载
│   ├── protocol.rs                 # HID 协议帧编解码
│   ├── snapshot.rs                 # 采集报告与设备信息解析
│   ├── atk.rs                      # .atk 固件包解析
│   └── transport.rs                # HID / 串口传输封装
├── Cargo.toml
└── Cargo.lock
```

## 构建与运行

### 1. 克隆仓库（含 Git LFS 资源）

项目中的 `assets/*.png` 由 Git LFS 管理，克隆或拉取时请确保已安装 `git-lfs`：

```bash
git lfs install
git clone <repo-url>
cd oa1
```

### 2. 系统依赖

- **Windows / macOS**：安装 Rust stable 工具链即可直接编译。
- **Linux（Ubuntu/Debian）**：需安装 HID、串口及图形界面依赖库：

```bash
sudo apt-get update
sudo apt-get install -y \
  pkg-config libudev-dev libusb-1.0-0-dev \
  libgtk-3-dev libxkbcommon-dev libwayland-dev \
  libgl1-mesa-dev libegl1-mesa-dev
```

### 3. 启动 GUI

```bash
cargo run --release --bin oa1-gui
```

### 4. 使用 CLI 工具

```bash
# 查看所有子命令
cargo run --bin oa1 -- --help

# 扫描 HID / 串口设备
cargo run --bin oa1 -- scan

# 读取设备信息（示例 VID/PID）
cargo run --bin oa1 -- dev-info --vid 0x36B7 --pid 0xFFFF

# 读取实时线阻快照
cargo run --bin oa1 -- snapshot --vid 0x36B7 --pid 0xFFFF --count 5

# 本地固件升级
cargo run --bin oa1 -- firmware upgrade --vid 0x36B7 --pid 0xFFFF --file path/to/firmware.atk

# CC 线校准 / 恢复出厂
cargo run --bin oa1 -- calibration cc --vid 0x36B7 --pid 0xFFFF --vbus 50 --gbus 50
cargo run --bin oa1 -- calibration reset --vid 0x36B7 --pid 0xFFFF
```

## 自动发布

仓库已配置 [GitHub Actions 工作流](.github/workflows/release.yml)，推送 `v*` 格式的 Tag 时会自动编译 Windows（`x86_64`）、macOS（`arm64`）与 Linux（`x86_64`）的 Release 二进制包并创建 GitHub Release：

```bash
git tag v0.1.0
git push origin v0.1.0
```

## 相关文档

- [通信协议逆向文档](docs/OA1-通信协议逆向文档.md)
- [固件升级逻辑](docs/OA1-固件升级逻辑.md)
- [验证方法](docs/OA1-验证方法.md)

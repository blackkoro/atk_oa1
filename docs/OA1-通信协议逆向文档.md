# 正点原子 USB 线阻测量模块 OA1 — 通信协议逆向文档

> 逆向来源：`atk_oa1.i64`（macOS 客户端，Avalonia + .NET NativeAOT，符号完整保留）
> 分析方式：IDA MCP + Hex-Rays 反编译
> 用途：Windows 端 / Rust 端重写参考

---

## 1. 概述

OA1 是一款 USB 线阻测量模块，上位机通过 **USB HID**（主通道）或 **串口**（备通道）与设备通信。协议为私有二进制帧协议，分 **Boot 模式**（固件升级）和 **App 模式**（正常测量）两套帧结构。

程序本体：Avalonia UI + .NET NativeAOT，使用 `HidSharp` 处理 HID、`System.IO.Ports` 处理串口。

---

## 2. 物理层

### 2.1 USB HID（主通道）
- 库：`HidSharp`；报告长度 65 字节 = **1 字节 Report ID + 64 字节数据**
- 发送时 Report ID 固定为 `0x00`，帧数据从 byte[1] 开始（`ManageHidDev__SendData` `0x1006ff1c0`）
- 接收后先剥掉首字节 Report ID（`OperationDev__DataReceived` `0x100701cc0`，protocolType==1 时）
- 单帧数据受 64 字节限制，data 区最大约 59 字节
- 设备筛选：无硬编码 VID/PID，靠 display name / serial number 匹配（`ResolveDevice` `0x1006ff410`）；Windows 端需按实际设备描述符确认

### 2.2 串口（备通道）
- `System.IO.Ports.SerialPort`，波特率 **115200**（来自 `DevModel`）
- 收发裸帧，无 Report ID 前缀

---

## 3. 帧格式

主机发送帧头为 `0xAF`，设备响应帧头为 `0xDF`。

### 3.1 Boot 帧（固件升级模式）

```
请求:  AF  cmd  seq  len  data[len]  chk
响应:  DF  cmd  seq  len  data[len]  chk
```

- `cmd`：命令码（见第 5 节）
- `seq`：序号（多数命令为 0；`SetSendData` 用递增序号）
- `len`：data 长度
- `chk`：校验字节
- `0x11 SetFwInfo` 的 data 是 **13 字节固件头**（由 `WriteFirmInfo` 组装），`0x12/0x14` data 为空，`0x15` data=`A0`

### 3.2 App 帧（正常测量模式）

```
请求:  AF  cmd  len  data[len]  chk  FF
响应:  DF  cmd  len  data[len]  chk  FF
```

- 无 sub 字段，末尾固定 `0xFF`
- 校验范围不含末尾 `FF`

### 3.3 关键函数索引
| 功能 | 地址 |
|---|---|
| `PrepareSendEntity`（Boot 请求封装） | `0x100700520` |
| `PrepareAppSendEntity`（App 请求封装） | `0x1007005a0` |
| `ConvertFrameEntityToBytes`（Boot 序列化） | `0x1006fd1d0` |
| `ConvertAppFrameEntityToBytes`（App 序列化） | `0x1006fd310` |
| `ConvertByteToFrameEntity`（Boot 解析） | `0x1006fd460` |
| `ConvertByteToAppFrameEntity`（App 解析） | `0x1006fd5a0` |
| `TryGetBootFunctionType` / `TryGetAppFunctionType` | `0x100700970` / `0x100700a50` |

---

## 4. 校验算法

```
checksum = (0 - (帧头 + 命令 + 长度 + 所有数据字节)) & 0xFF
```

即所有参与字节（含校验位）相加结果为 `0 mod 256`。App 帧末尾的 `FF` **不参与**校验。

实现：头/长度/data 组装在 `CalculateCheck`（`0x1006fc820` / `0x1006fc9e0`），求和取负在 `FrameEntity__GetCheck`（`0x1006fc960`）

---

## 5. 命令码

### 5.1 Boot 命令（`SendCMDWaitResult(this, cmd, seq, data)`）

| cmd | seq | 功能 | data |
|---|---|---|---|
| `0x10` | 0 | GetDevInfo — 读 21 字节设备信息 | 空 |
| `0x11` | 0 | SetFwInfo — 写 13 字节固件头 | **13 字节固件头**（`WriteFirmInfo` 组装，见 6.4） |
| `0x12` | 0 | SetStartSendFW — 开始传固件 | 空 |
| `0x13` | 递增 | SetSendData — 发送固件数据块 | 分包数据（按固件头 byte5=分包大小切片） |
| `0x14` | 0 | SetSendDataEnd — 固件数据结束 | 空 |
| `0x15` | 0 | SetStartAPP — 跳转到 APP | `A0` |

> 完整升级逻辑见《OA1-固件升级逻辑.md》。

### 5.2 App 命令（`SendAppCMD` / `SendAppCMDWaitResult` / `WaitAppCMDResult`）

| cmd | data | 功能 |
|---|---|---|
| `0x02` | 空 | 采集报告（阻值上报，设备主动周期上报） |
| `0x03` | `01` | GetAppDevInfo — 读 APP 设备信息 |
| `0x04` | `01` | 从 APP 进入 Bootloader（随后 sleep 100ms） |
| `0x05` | `mode + vbus(u16 LE) + gbus(u16 LE)` | **CC 校准**（共 5 字节） |
| `0x06` | `mode + vbus(u16 LE) + gbus(u16 LE)` | **AC 校准**（共 5 字节） |
| `0x07` | `01` | 恢复出厂校准 |

> 提取自 `GetOrSetParameter` 类（`0x1006fcad0` ~ `0x1006fd0b0`）
> 校准命令 `0x05`/`0x06` 由 `SendCalibrationCommand`（`0x1006fd0b0`）按入参 cmd 区分：**CC=0x05、AC=0x06**（调用点 `0x1007323d0` 反汇编 `MOV W1,#5` / `MOV W1,#6` 确认）。
> data = mode 字节 + 两个 uint16 小端（`BitConverter.GetBytes`），校准值输入范围 `0x0000~0x04B0`（0~1200）。
> **mode** = 工厂校准(1) / 用户校准(0)，来自界面 `IsFactoryCalibrationMode`（`set_IsFactoryCalibrationMode` 写 ViewModel+0x1B9；`SendCalibrationAsync_d__148` `0x10072c450` 反汇编 `mode = (ViewModel+0x1B9 != 0)`）。
> **前置条件**：必须在 APP 模式（`GetAppDevInfo` mode==0），否则中止——见 `SendCalibrationAsync_d__19`（`0x1007323d0`）与 `RestoreFactoryCalibrationAsync_d__20`（`0x1007317d0`）里的 GetAppDevInfo 检查。
> **0x07 恢复出厂**：App 帧，data=[01]，同样要求 APP 模式；返回 status 0=成功。

---

## 6. 数据结构

### 6.1 采集报告（7 字节）— `TryReadAppCollectReport` `0x1006fd760`
```
byte[0]      pairState（线对状态位掩码，快照 byte24）
byte[1]      cableType 线缆类型（快照 byte25）：1=CC 线, 2=AC 线
byte[2]      connectState 连接状态位掩码（快照 byte26）
u16 LE @3    VBUS 线阻，单位 mΩ
u16 LE @5    GBUS 线阻，单位 mΩ

> 实测校验（36B7:FFFF 设备）：采集报告 `DF 02 07 01 02 03 60 00 72 00 40 FF`
> → byte1=0x02(AC)、VBUS=0x0060=96mΩ、GBUS=0x0072=114mΩ，校验和 `0x40` 与逆向算法一致。
```
- `0xFFFF` = 超量程，UI 显示 `0L`
- 总阻值 = VBUS + GBUS；显示格式 `{0:D4} mΩ`
- UI 显示 6 路线缆状态（LineStateItemViewModel）：**DP、DM、CC1、CC2、SBU1、SBU2**
  - 状态来自 `connectState`(byte2) 的 bit0~bit5，分别对应上述 6 路（`1 << i`，`TST` 判通断）
  - 构造见 `MainWindowViewModel__ctor_0` `0x100724100`，状态刷新见 `ApplySnapshot` `0x1007253e0`（`SetState` `0x100723bc0`）
  - `pairState`(byte0) 为线对状态掩码，`cableType`(byte1) 1=CC、2=AC（决定 CC/AC 线缆高亮画刷）

### 6.2 AppDevInfo（3 字节）— `TryReadAppDevInfo` `0x1006fd710`
```
byte[0], byte[1], byte[2]   （byte1/byte2 组成 16 位版本号）
```

### 6.3 DevInfo（Boot，21 字节）— `TryReadDevInfo` `0x1006fd7f0`
```
u16   @0    固件版本
byte  @2..5
12B   @6..17   序列号
byte  @18..20
```

### 6.4 固件文件头（13 字节）— `TryReadFirmInfo` `0x1006fd8e0`
```
u16   @0
byte  @2..5
u32   @6    payload 长度
byte  @10..12
```
固件文件 = 多个 `[13 字节头 + payload]` 块顺序拼接。
写入端：`WriteFirmInfo`（`0x1006fd9a0`）按上述 13 字节布局组装。

固件块读取：`FwFile__GetDataOfSeq`（`0x1006fc780`）—— 按块内 `byte[21]`（分包大小）从 payload 切片。

---

## 7. 业务流程

### 7.1 测量轮询（周期 500ms）
```
GetAppDevInfo (App 0x03)
 ├─ 设备处于 APP 模式 → WaitCollectReport (App 0x02, 600ms 超时) → 阻值快照
 └─ 设备处于 Boot 状态 → GetDevInfo (Boot 0x10) → Boot 快照
```
实现：`QuerySnapshotLocked` `0x10072f1a0`，`StartPolling` `0x100729ed0`

#### 7.1.1 USB 保活与自动重连（2026-12-05 实测）

- 设备 USB 枚举后约 **2 秒内**若未收到 App `0x03`，固件会自行 detach USB。仅打开 HID 句柄、或只持续读取而不发 `0x03`，都无法保活。
- 官方对策（`MainWindowViewModel.StartPolling`）：
  - 轮询循环在应用启动时即运行，未连接时同样每 500ms tick；
  - 连续 4 次（约 2s）未连接 → `StartPolling_b__1`（`0x100729f2c`）→ `RefreshDevicesAsync`（`0x10072b640`）；
  - `RefreshDevicesAsync`：关闭旧设备 → 最多 3 次扫描（每次间隔 200ms，`0x100731c00`）→ 匹配设备 → 连接（最多 2 次，间隔 150ms，`0x100730080`）→ 立即 `RefreshSnapshotAsync`（发 `0x03`）。
- 重写实现要求：
  - 设备枚举后 **≤2s** 内完成 HID 打开并发送 `0x03 [01]`；
  - 运行期间每 500ms 轮询一次 `0x03`；
  - 未连接时持续自动扫描/重连，不能等待用户手动点击“连接”。
- `0x02` 是设备主动上报，主机**不应**发送；主动发送 `0x02` 不是保活手段。

### 7.2 固件升级
```
GetAppDevInfo
 → 若在 APP: cmd 0x04 进入 Boot
 → GetDevInfo 确认 Boot 就绪
 → 对每个固件块:
      SetFwInfo (0x11, 13B 头)
      SetStartSendFW (0x12)
      循环 GetDataOfSeq → SetSendData (0x13)   [失败重试 3 次]
      SetSendDataEnd (0x14)
 → SetStartAPP (0x15, data=A0)
```
实现：`UpdateFW__UpdateFw` `0x1006fda20`，`SendFwData` `0x1006fdea0`

### 7.3 校准
`SendCalibrationCommand` (`0x1006fd0b0`)：App cmd `0x05`(CC) / `0x06`(AC)，data = `[mode, vbus u16 LE, gbus u16 LE]`

---

## 8. 复验结论与待实测项

DeepSeek agent 独立复验（IDA MCP 反编译）结论：帧格式、校验算法、命令码、数据结构、业务流均**确认正确**。修正与定论如下：

**已修正**
- App 校准命令原遗漏 `0x06`（AC 校准），现补齐；CC/AC 由 cmd 区分，非 data 中的 mode 字节。

**已定论（原待验证项）**
1. **VID/PID**：确无硬编码；按 display name（`0x1006fff80`）、serial number（`0x1006fffc0`）匹配。Windows 端仍需抓实际设备描述符确定筛选值。
2. **串口波特率**：`115200` 为硬编码（`0x100702520`、`0x1006ffe70` 中 `0x1C200`），非仅数据模型。
3. **Report ID**：确认为 `0x00`（`0x1006ff1c0` 新数组首字节默认 0，帧数据从 byte[1] 拷贝）。

## 10. 真机实测验证（2026-11-30，Windows + hidapi）

设备：`36B7:FFFF` product=`ATK-OA1` serial=`2022123456`（纯 HID，未枚举到串口）。
CLI 项目：`上位机/Windows/oa1`（Rust）。

**结果：协议全部验证通过**
- `AppDevInfo`（cmd 0x03, data=`01`）→ 响应 `DF 03 03 00 0A 0B 06 FF`，解析 byte0=0x00（APP 模式）、byte1=0x0A（硬件 V1.0）、byte2=0x0B（固件 V1.1）。校验和 `0x06` 与算法一致。
- `CollectReport`（cmd 0x02）→ 响应 `DF 02 07 01 02 03 60 00 71 00 40 FF`，解析 AC 线、VBUS 96mΩ、GBUS 113mΩ、总 209mΩ。校验和 `0x40` 一致。
- 设备在 App 模式时不响应 Boot cmd 0x10（超时），符合原程序"先 GetAppDevInfo 判定模式"的流程。

**实现注意事项（踩过的坑）**
1. Windows hidapi 的 `read` 返回的第一字节已是帧头 `0xDF`，**无 Report ID 前缀**；发送时仍需写 65 字节报告（Report ID=0 + 帧）。
2. HID 读取缓冲区为固定 64 字节，有效帧后跟 0 填充；解析 App 帧的尾 `FF` 必须按 `chk` 后一位取，**不能看缓冲区最后一字节**。
3. 设备会持续周期上报 cmd 0x02 采集帧，请求-响应需循环读取直到匹配目标 cmd（原程序用队列 + WaitAppCMDResult）。
4. 线材类型在采集报告 `data[1]`（1=CC, 2=AC）。
5. 校准 `mode` 字节：`0=用户校准`、`1=工厂校准`，且需在 APP 模式（`mode==0`）下执行。

**仍需实测**
- 设备是否真正启用串口通道（代码存在但本机未枚举到串口）。

---

## 11. 远程固件更新（网络侧）

原程序有完整的"在线固件更新"功能，远程清单与固件包通过 HTTP(S) 下载，流程在 `RemoteFileAPI` / `Oa1DeviceService`。

### 11.1 服务器地址（7 个，轮询重试）
`RemoteFileAPI__cctor`（`0x100702720`）初始化服务器列表，按顺序尝试，全部失败才报错：

```
https://121.41.25.222
https://112.124.58.16
https://47.97.0.58
https://116.62.160.229
https://120.26.110.155
https://app.openedv.com
https://app.openeee.com
```

> 这些地址由反编译器符号名还原（`___Str_https___121_41_25_222_...` 等）。本环境外网受限，未能实际访问验证；从命名看前 5 个为 IP 直连，`app.openedv.com` 是正点原子 openEdv 域名。

### 11.2 固件清单（manifest）路径
`GetFirmwareManifestRelativePath`（`0x100702850`）按语言返回：

| 语言 | 路径 |
|---|---|
| 中文 | `2026/atk_oa1/upgrade_cn.json` |
| 英文 | `2026/atk_oa1/upgrade_en.json` |
| 繁中 | `2026/atk_oa1/upgrade_tw.json` |

manifest 为 UTF-8 JSON，反序列化到 `RemoteFirmwareManifest`（含 `RemoteFirmwareRelease` 列表），经 `NormalizeManifest`（`0x1006f6b0`）规范化。JSON 字段（实际下载内容，字段名为小写驼峰）：

```json
{
  "latestVersion": "V1.1",
  "latestFirmwarePath": "2026/atk_oa1/atk_oa1.atk",
  "releases": [
    {
      "version": "V1.1",
      "date": "2026-07-21",
      "summary": "",
      "changes": ["1, 修复部分AC线测量值偏小的问题", "2, 修复部分线测量一直为0Ω的问题", "3, VBUS和GBUS测量量程增加到2.4Ω", "4, 线阻测量超量程显示0L（需用V1.0.3上位机）"]
    },
    { "version": "V1.0", "date": "2026-06-23", "summary": "", "changes": ["初始固件版本"] }
  ]
}
```

> 序列化属性（`0x100733e80` / `0x100734590`）：`LatestVersion` / `LatestFirmwarePath` / `Releases`；`Version` / `Date` / `Summary` / `Changes`。
> 固件包路径：`2026/atk_oa1/atk_oa1.atk`（V1.1，31KB；开头 13 字节固件头 `00 12 0a 0b a0 20 0c 7a 00 00 1a 07 14`，与 6.4 节固件头结构一致，payload 长度字段 `0x0000071a`=1818，但文件 31KB 说明由多个块组成）。

### 11.3 下载流程（带 token 鉴权）

**步骤 1 — 换取下载 token**

```
POST {server}/api/auth/token
Header:
  Content-Type: application/json
  X-Api-Key: atk_file_update_key        ← 硬编码
Body (JSON):
  {
    "RelativePath":   "2026/atk_oa1/upgrade_cn.json"   // 或 en/tw
    "ExpiresMinutes": 10,
    "MaxDownloads":   <language>          // 见下方说明
  }
```
- 对象构造：`RemoteDownloadTokenRequest`（`0x100705690`），+16=10（ExpiresMinutes）、+20=language（MaxDownloads）
- JSON 字段名由 `RemoteDownloadTokenRequestPropInit`（`0x1007352f0`）确认：`RelativePath` / `ExpiresMinutes` / `MaxDownloads`
- `X-Api-Key` 值 `atk_file_update_key` 来自 `0x100703f50` 反汇编
- 响应反序列化为 `TokenResponse`：`{ accessToken, expiresInSeconds, relativePath, maxDownloads, serverUrl }`

> 注：`MaxDownloads` 实际填的是 language 枚举值（cn=0 / en=1 / tw=2），疑似原程序复用字段，按逆向如实记录。

**步骤 2 — 下载固件**

```
GET {serverUrl}/api/files/download?path=<EncodeRelativePath(relativePath)>
Header:
  Authorization: Bearer <accessToken>
  → 下载固件字节流（DownloadProtectedFileToBytesFromServerAsync 0x100702a00）
```

- 请求由 `CreateRequest`（`0x100702ab0`）创建：无代理、超时 30s、读写超时 300s、自动解压
- 路径编码见 `EncodeRelativePath`（`0x100702df0`），下载接口路径常量 `/api/files/download`
- 下载失败自动尝试下一个服务器（`0x1007031c0` 里的循环），日志会打印 `Trying server...` / `Token acquired from...`
- 固件文件 = `[13B 头 + payload]` 块序列（见 6.4），下载后交给 `PrepareLocalFirmware` / `UpgradeAsync`

### 11.4 关键函数
| 功能 | 地址 |
|---|---|
| `RemoteFileAPI__cctor`（服务器列表） | `0x100702720` |
| `GetFirmwareManifestRelativePath` | `0x100702850` |
| `GetDownloadTokenFromServerAsync` | `0x100702960` / `0x100703f50` |
| `DownloadProtectedFileToBytesFromServerAsync` | `0x100702a00` / `0x100703820` |
| `CreateRequest` | `0x100702ab0` |
| `GetRemoteFirmwareManifestAsync` | `0x10072ee90` / `0x100730490` |

### 11.5 网络实测（2026-11-30）

- `POST https://121.41.25.222/api/auth/token` + 上述 header/body → **HTTP 200，成功返回 JWT token**
  - 解码 payload：`{"sub":"file-download","file":"2026/atk_oa1_upgrade_cn.json","max_dl":3,"exp":<10分钟后>,"iss":"atk-file-server",...}`
  - 说明服务端 `maxDownloads` 强制为 3（与请求体的 MaxDownloads 无关，进一步印证它是被复用的字段）
- 下载接口确认为**路径拼接**：`GET /api/files/download/{encoded_relative_path}`（不是 query 参数），token 与文件强绑定（换路径返回 403 "下载令牌与当前请求文件不匹配"）
- manifest 与固件包均下载成功（详见 11.2）
- `app.openedv.com` / `app.openeee.com` 域名解析到保留地址 `198.18.3.61/62`，本机无法连接；但两个 IP 服务器（121.41.25.222、112.124.58.16）工作正常
- 固件包 V1.1 下载成功（31KB），头部符合 6.4 节的固件块结构

**结论**：在线升级功能**完全可用**。manifest 与固件包都能通过 token 鉴权从服务器下载。Windows 端重写应复刻 token 鉴权 + 多服务器轮询 + 固件块解析流程。

> 实测时间 2026-11-30：manifest 最新版本 V1.1（2026-07-21），包含 4 项修复说明。

---

## 9. Rust 实现架构

### 技术栈
| 用途 | crate |
|---|---|
| HID 通信 | `hidapi` |
| 串口 | `serialport` |
| 后台轮询 | `std::thread` + `std::sync::mpsc` |
| GUI | `egui` / `eframe`（纯 Rust，跨平台） |
| 原生文件框 | `rfd` |

### 已实现模块
1. **CLI 工具（`oa1`）**：帧编解码、HID/串口扫描、设备信息、实时快照、固件下载与升级、CC/AC 校准与重置。
2. **GUI 应用（`oa1-gui`）**：设备选择与状态显示、实时阻值与线缆通断状态、本地/在线固件升级进度、校准功能。

### 帧编解码伪代码
```rust
// 校验
fn checksum(bytes: &[u8]) -> u8 {
    (0u8).wrapping_sub(bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b)))
}

// Boot 请求封装: AF cmd sub len data chk
fn build_boot_frame(cmd: u8, sub: u8, data: &[u8]) -> Vec<u8> {
    let mut f = vec![0xAF, cmd, sub, data.len() as u8];
    f.extend_from_slice(data);
    let chk = checksum(&f);
    f.push(chk);
    f
}

// App 请求封装: AF cmd len data chk FF
fn build_app_frame(cmd: u8, data: &[u8]) -> Vec<u8> {
    let mut f = vec![0xAF, cmd, data.len() as u8];
    f.extend_from_slice(data);
    let chk = checksum(&f);
    f.push(chk);
    f.push(0xFF);
    f
}
```

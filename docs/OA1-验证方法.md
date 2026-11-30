# OA1 固件验证与升级成功判定方法

> 配套：《OA1-通信协议逆向文档.md》《OA1-固件升级逻辑.md》

---

## 1. 版本编码规则（判定基准）

`GetVersionDisplay(hasVersion, byte)` (`0x100726a20`)：显示 `V{byte/10.0}`，hasVersion=0 时显示 `—`。（注意：此处的 hasVersion 参数实为 AppDevInfo byte0=运行模式）

快照字段（`ApplySnapshot` `0x1007253e0`）：

| 快照偏移 | 来源 | 含义 | 显示 |
|---|---|---|---|
| +20 | AppDevInfo byte0 | 运行模式（0=APP / 1=BOOT） | 0→`—`（APP 模式 UI 不显示版本） |
| +21 | AppDevInfo byte1 | **硬件版本** | `V{byte21/10}` |
| +22 | AppDevInfo byte2 | **固件版本** | `V{byte22/10}` |

实测（2026-11-30）：抓帧响应 `DF 03 03 00 0A 0B 06 FF` → data = `[00, 0A, 0B]`
即 `byte0=0x00, byte1=0x0A, byte2=0x0B`
→ **硬件 V1.0、固件 V1.1**（byte0=0 表示 APP 模式，UI 显示 `—`）。

`AppDevInfo` 解析见 `TryReadAppDevInfo` `0x1006fd710`。
固件头对应：`CheckState`(`0x1006fdc30`) 明确 **byte2=硬件版本、byte3=固件版本**。
实测头 `00 12 0a 0b a0 20 ...` → byte2=0x0a(硬件V1.0)、byte3=0x0b(固件V1.1)。
> u16@0（实测 `0x1200`）是 **DevType**，用于固件与设备型号匹配校验（`CheckState` 中 `DevType == DevInfo.u16@0`），不是版本。

> **勘误**：早期文档把 byte1/byte2 写反（误记为硬件V1.1/固件V1.0）。以抓帧为准：设备固件已是 V1.1。

---

## 2. 三层验证体系

### 第 1 层：固件文件完整性（本地，升级前必做）

对下载到的 `.atk`（实测 V1.1，31257 字节，**单块**）逐块验证（`ATKFile__ParseFile` `0x1006fc4e0` 是循环解析多块，通用规则如下）：

```
对每一块:
1. 块头 13 字节，payloadLen = u32@6（小端），必须 > 0 且块内剩余 >= payloadLen
2. 分包大小 = byte5（实测 32），> 0
3. 分包覆盖完整：ceil(payloadLen / 分包大小) 包
4. DevType = u16@0，必须与设备型号匹配（CheckState 校验）
5. 版本：byte2=硬件、byte3=固件（0x0a/0x0b → 硬件V1.0/固件V1.1）

单块实测：13 + 31244 = 31257 ✓；976 整包 + 12 尾包 = 977 包，覆盖 31244/31244 ✓
```

> 注意：固件格式**没有内置 CRC/哈希字段**（头 13 字节已全部占用），完整性只能靠结构校验 + HTTPS 传输保证。
> 增强做法：从(token,路径,服务器)下载后对文件做 SHA256 并记录，二次下载比对。

### 第 2 层：传输正确性（升级过程中）

底层 `SendCMDWaitResult` (`0x100701110`) 直接返回 `0/1/3`（1=超时或解析失败，来自 `WaitBootResponse` `0x100700b50`；3=发送失败）；上层 `SetXxx` 封装再转成业务码 `0`/`4`/`4096`：

| 上层返回值 | 含义 | 处理 |
|---|---|---|
| `0` | 成功 | 继续 |
| `4` | 设备返回错误状态（响应首字节非0） | 重试（最多 3 次） |
| `4096 (0x1000)` | 超时/无响应 | 重试或判失败 |

`SendFwData` (`0x1006fdea0`) 中 `status==3` 会直接中止；对 `0x13 SetSendData` 的非 0 返回重试，累计 >3 次判失败。

具体检查点：
1. `cmd 0x11 SetFwInfo` 返回 0 —— 固件头被接受
2. `cmd 0x12 SetStartSendFW` 返回 0 —— 开始传输被接受
3. 每个 `cmd 0x13 SetSendData` 返回 0 —— 分包被接受（失败重试 ≤3）
4. `cmd 0x14 SetSendDataEnd` 返回 0 —— 传输结束被接受
5. 每帧的 `chk` 校验和由设备验证；HID 读缓冲需按 `chk` 后一位取 `FF`（不能看缓冲末尾）

### 第 3 层：升级结果（升级后）

**A. 版本回读（最直接）**
```
重新 GetAppDevInfo (cmd 0x03, data=[0x01])
→ 解析快照 byte21/byte22
→ 固件版本应等于目标版本
```
例：升级到 V1.1 后，固件版本字节应为 `0x0b`（11 → V1.1）。

**B. 设备重启确认**
`cmd 0x15` 后设备重启进 APP，需等待重新枚举 HID（约 100ms~1s），再执行 A。
> 注：原程序 `UpdateFw` (`0x1006fda20`) 在 `0x15` 后直接返回成功，**不主动等待重枚举**；
> 100ms 睡眠实际在 APP→Boot 的 `0x04` (`SetEnterBootFromApp` `0x1006fcf20`) 之后。
> Windows 端重写建议自行加等待重枚举，更稳妥。

**C. 功能回归**
1. 连续读取快照（cmd 0x02）5 次，阻值稳定、无 `0L` 异常（除非真的超量程）
2. 线材状态（DP/DM/CC1/CC2/SBU1/SBU2）与接入线缆一致
3. 对照 manifest 的 changes 验证修复项，例如 V1.1 修复"AC 线测量值偏小"，可接已知阻值的 AC 线复测

**D. Boot 信息辅助（含 DevType 校验）**
升级后若设备能进 Boot，读 `GetDevInfo`（21 字节，结构见 `TryReadDevInfo` `0x1006fd7f0`）：
- `u16@0` = **DevType**（不是版本！），应与固件头 u16@0 一致（型号匹配）
- `byte2` = 硬件版本、`byte3` = 固件版本（`CheckState` `0x1006fdc30` 明确）
- `byte4` 高/低 4bit = APP/BOOT 固件块数；`byte5` = Run flag

---

## 3. 推荐验证流程（Windows 端实现顺序）

```
1. 下载固件 → 第1层结构校验 → 记录 SHA256
2. 进入 Boot → 第2层逐命令检查 status
3. 分包发送 → 每包 status=0，失败重试
4. SetStartAPP → 等待设备重启
5. 第3层：GetAppDevInfo 回读版本 == 目标版本
6. 第3层：快照回归（阻值/线材状态）
```

---

## 4. 当前实测状态（2026-11-30）

- 设备当前（抓帧 `DF 03 03 00 0A 0B 06 FF`）：byte0=0x00(APP模式)、byte1=0x0A→**硬件 V1.0**、byte2=0x0B→**固件 V1.1**
- manifest 最新：V1.1（固件）——与设备当前固件版本一致
- 已下载固件包：`上位机/atk_oa1_V1.1.atk`，第 1 层校验全部通过
- 结论：设备固件**已是 V1.1**（与 manifest 最新一致），无需升级；若重刷，升级后回读固件版本字节应保持 `0x0b`

> 注意：manifest changes 第 4 条提到"线阻超量程显示 0L（需用 V1.0.3 上位机）"，说明上位机版本也需配套更新。

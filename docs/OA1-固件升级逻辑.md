# OA1 固件升级 — 完整逻辑（逆向 + 真机验证）

> 逆向来源：`atk_oa1.i64`；真机验证：macOS 客户端 + Windows Rust CLI（36B7:FFFF）
> 配套文档：`OA1-通信协议逆向文档.md`

---

## 1. 总览

固件升级分两条线：
- **在线获取固件**：HTTP token 鉴权 → 下载 manifest `.json` → 下载固件包 `.atk`
- **设备端升级**：进入 Bootloader → 发送固件头 → 分包发送固件数据 → 跳转 APP

两条线在 `Oa1DeviceService.UpgradeAsync` 里串起来。

---

## 2. 在线获取固件

### 2.1 服务器（7 个，轮询）
```
https://121.41.25.222     ← 实测可用
https://112.124.58.16     ← 实测可用
https://47.97.0.58
https://116.62.160.229    ← 实测是「原子云」前端，非文件服务
https://120.26.110.155
https://app.openedv.com   ← 本机 DNS 被污染到 198.18.3.61，不可达
https://app.openeee.com
```

### 2.2 换取 token
```
POST {server}/api/auth/token
Header: Content-Type: application/json
        X-Api-Key: atk_file_update_key
Body:   { "RelativePath": "2026/atk_oa1/upgrade_cn.json",
          "ExpiresMinutes": 10, "MaxDownloads": 0 }
Response: { "accessToken": "<JWT>", "expiresInSeconds": 600,
            "relativePath": "...", "maxDownloads": 3 }
```
JWT 里 `file` 字段与请求的 RelativePath 一致（服务器强制 `max_dl=3`，有效期 10 分钟）。
token 与文件强绑定，换路径必须重新换 token。

### 2.3 下载文件
```
GET {server}/api/files/download/{EncodeRelativePath(path)}
Header: Authorization: Bearer <accessToken>
```
路径按 `/` 分段 `Uri.EscapeDataString` 后重新用 `/` 连接（本例无转义）。

### 2.4 manifest（实测内容，V1.1）
路径：`2026/atk_oa1/upgrade_cn.json`（en/tw 改后缀）
```json
{
  "latestVersion": "V1.1",
  "latestFirmwarePath": "2026/atk_oa1/atk_oa1.atk",
  "releases": [
    { "version": "V1.1", "date": "2026-07-21", "changes": [
        "修复部分AC线测量值偏小的问题",
        "修复部分线测量一直为0Ω的问题",
        "VBUS和GBUS测量量程增加到2.4Ω",
        "线阻测量超量程显示0L（需用V1.0.3上位机）" ] },
    { "version": "V1.0", "date": "2026-06-23", "changes": ["初始固件版本"] }
  ]
}
```
> 早期误读为 `2026/atk_oa1_upgrade_cn.json`（少一层 `atk_oa1/` 目录）导致 404。
> 真实路径来自 Mach-O 偏移 `0x27bbde5` 的 UTF-16LE 字符串。

---

## 3. 固件包格式（.atk）

实测 `atk_oa1_V1.1.atk`：31257 字节，**1 个块**。

```
[13 字节头][payload]
```

头部（实测 `00 12 0a 0b a0 20 0c 7a 00 00 1a 07 14`）：

| 偏移 | 长度 | 含义 | 实测值 |
|---|---|---|---|
| 0 | u16 | DevType（小端） | `0x1200` |
| 2 | byte | 硬件版本 hw_ver | 0x0a（V1.0） |
| 3 | byte | 固件版本 fw_ver | 0x0b（V1.1） |
| 4 | byte | 低4bit=APP块数,高4bit=BOOT块数 | 0xa0 |
| 5 | byte | 分包大小（GetDataOfSeq 用） | 0x20 = 32 字节/包 |
| 6 | u32 | payload 长度（小端） | `0x00007a0c` = 31244 |
| 10 | byte | 保留 | 0x1a |
| 11 | byte | 保留 | 0x07 |
| 12 | byte | 保留 | 0x14 |

验证：13 + 31244 = 31257 = 文件大小 ✓；分包 32 字节 → 31244/32 = 976 包 + 尾包 12 字节。

> 字段来源：`TryReadFirmInfo` `0x1006fd8e0`；`get_DevType` `0x1006fc490` 读 u16@0；
> `FwFile__GetDataOfSeq` `0x1006fc780` 读 `FwFile+21`（即头 byte5）作分包大小。

---

## 4. 设备端升级流程

### 4.1 进入 Bootloader（`IntoBootloader` `0x1006fe370`，反编译确认）
```
GetAppDevInfo (App cmd 0x03, data=[0x01]) 探测当前模式
  ├─ mode==1（已在 BOOT）→ WaitForBootUpgradeReady
  ├─ mode==0（在 APP）   → SetEnterBootFromApp (App cmd 0x04, data=[0x01])
  │                        → Sleep(100ms)（内部）+ Sleep(800ms)（IntoBootloader 内），合计约 900ms
  │                        → ReconnectCurrentDevice（按设备型号重连）
  │                        → WaitForBootUpgradeReady
  └─ 探测失败           → 回退读 GetDevInfo (Boot 0x10)，byte5(run_flag)>=0xB0 判定已在 boot
```

`WaitForBootUpgradeReady`（`0x1006fe800`）：轮询 `GetAppDevInfo` 直到 `mode==1`，最多 15 次 × 200ms（约 3s），超时报错。

实测（真机）：Boot 模式下 App 0x03 返回标准 App 帧 `DF 03 03 01 0A 0B 05 FF`，data=[mode=1, hw=0x0a, fw=0x0b]；Boot DevInfo(0x10) 的 Run 字段实测 `0xB0`（满足 >=0xB0）。

### 4.2 发送固件（`SendFwData` `0x1006fdea0`）
对每个固件块：
```
1. SetFwInfo   (Boot cmd 0x11, seq=0, data=<13 字节固件头>)   ← 关键：头作为 data 发送
2. SetStartSendFW (Boot cmd 0x12, seq=0, data=空)
3. 循环 GetDataOfSeq(块, seq, offset) 按分包大小切片:
     SetSendData (Boot cmd 0x13, seq=<递增>, data=<分包>)
     SetSendData 返回: 0=成功 / 4=设备拒绝(data[0]!=0) / 4096=超时或发送失败
     SendFwData 判定(反汇编): CMP==3→直接中止(死分支,SetSendData 不返3); 其它非0→重试, ++v20>3 中止
     实际策略: 成功推进, 否则重试最多 3 次(共 4 次尝试); seq 用 u8 累加自然回绕; 0x11/0x12/0x14 失败均不重试直接失败
4. SetSendDataEnd (Boot cmd 0x14, seq=0, data=空)
```

> **重要修正**：早期以为 Boot cmd 0x11/0x12/0x14 的 data 为空；实际 `SetFwInfo` 通过
> `WriteFirmInfo`（`0x1006fd9a0`）把 13 字节头作为 data 发送（`SendCMDWaitResult` 的 X3 参数）。

### 4.3 跳转 APP
```
SetStartAPP (Boot cmd 0x15, seq=0, data=[0xA0])
```
完成后设备重启进 APP。

### 4.4 命令函数签名（ARM64 调用约定）
```
SendCMDWaitResult(this=x0, cmd=w1, seq=w2, data=x3)
  - cmd: 0x10~0x15
  - seq: 子序号（0 或递增）
  - data: byte[] 负载（可为空）
SendAppCMD / SendAppCMDWaitResult(this=x0, cmd=w1, data=x3)   ← App 无 seq
```

---

## 5. 帧层回顾（详见协议文档）

```
Boot 请求: AF  cmd  seq  len  data[len]  chk
Boot 响应: DF  cmd  seq  len  data[len]  chk
App  请求: AF  cmd  len  data[len]  chk  FF
App  响应: DF  cmd  len  data[len]  chk  FF
chk = (0 - sum(帧头+cmd+seq/len+data)) & 0xFF
```
HID：65 字节报告（Report ID=0 + 64 字节），帧从 byte1 起；读取缓冲 64 字节带 0 填充。
设备持续周期上报 App cmd 0x02 采集帧，请求-响应需循环读取到匹配 cmd。

---

## 6. 状态/错误码（ApplicationStatus）

`SendCMDWaitResult` 返回的 `ApplicationStatus` 枚举，观察到：
- `0` = 成功
- `4` = 响应首字节非 0（设备返回错误状态）
- `4096 (0x1000)` = 超时/无响应

`SetSendData` 返回 3 时表示发送失败（触发重试）。

//! 固件在线下载：token 鉴权 + manifest + .atk 固件包
//! 协议见《OA1-固件升级逻辑.md》第 2 节

use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;

/// 固件下载服务器列表（实测前两个可用，其余为备用）
pub const SERVERS: [&str; 7] = [
    "https://121.41.25.222",
    "https://112.124.58.16",
    "https://47.97.0.58",
    "https://116.62.160.229",
    "https://120.26.110.155",
    "https://app.openedv.com",
    "https://app.openeee.com",
];

const API_KEY: &str = "atk_file_update_key";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // 协议完整字段，部分暂未使用
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub expires_in_seconds: u64,
    #[serde(default)]
    pub relative_path: String,
    #[serde(default)]
    pub max_downloads: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // summary 等字段用于完整解析
pub struct Release {
    pub version: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub changes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub latest_version: String,
    pub latest_firmware_path: String,
    #[serde(default)]
    pub releases: Vec<Release>,
}

/// 语言 → manifest 相对路径
pub fn manifest_path(locale: &str) -> String {
    let suffix = match locale.to_lowercase().as_str() {
        "en" => "en",
        "tw" => "tw",
        _ => "cn",
    };
    format!("2026/atk_oa1/upgrade_{}.json", suffix)
}

/// 路径按 `/` 分段做 URL 编码（复刻 Uri.EscapeDataString + Join("/")）
fn encode_relative_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            let mut out = String::new();
            for &b in seg.as_bytes() {
                match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                        out.push(b as char)
                    }
                    _ => out.push_str(&format!("%{:02X}", b)),
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// 构建 HTTP agent；insecure=true 时接受自签证书（native-tls / Windows schannel）
fn agent(insecure: bool) -> Result<ureq::Agent> {
    let mut builder = native_tls::TlsConnector::builder();
    if insecure {
        builder.danger_accept_invalid_certs(true);
        builder.danger_accept_invalid_hostnames(true);
    }
    let connector = builder
        .build()
        .map_err(|e| anyhow!("构建 TLS connector 失败: {}", e))?;
    Ok(ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .tls_connector(Arc::new(connector))
        .build())
}

/// 换取下载 token（token 与 relative_path 强绑定）
pub fn get_token(server: &str, relative_path: &str, insecure: bool) -> Result<String> {
    let agent = agent(insecure)?;
    let body = serde_json::json!({
        "RelativePath": relative_path,
        "ExpiresMinutes": 10,
        "MaxDownloads": 0,
    })
    .to_string();
    let resp = agent
        .post(&format!("{}/api/auth/token", server.trim_end_matches('/')))
        .set("Content-Type", "application/json")
        .set("X-Api-Key", API_KEY)
        .send_string(&body)
        .map_err(|e| anyhow!("获取 token 失败 ({}): {}", server, e))?;
    let token: TokenResponse = resp
        .into_json()
        .map_err(|e| anyhow!("解析 token 响应失败: {}", e))?;
    Ok(token.access_token)
}

/// 用 token 下载文件（路径拼接，非 query 参数）
pub fn download_file(server: &str, token: &str, path: &str, insecure: bool) -> Result<Vec<u8>> {
    let agent = agent(insecure)?;
    let url = format!(
        "{}/api/files/download/{}",
        server.trim_end_matches('/'),
        encode_relative_path(path)
    );
    let resp = agent
        .get(&url)
        .set("Authorization", &format!("Bearer {}", token))
        .call()
        .map_err(|e| anyhow!("下载失败 ({}): {}", url, e))?;
    let mut buf = Vec::new();
    resp.into_reader()
        .read_to_end(&mut buf)
        .map_err(|e| anyhow!("读取下载内容失败: {}", e))?;
    Ok(buf)
}

/// 从服务器获取 manifest（多服务器轮询）
pub fn fetch_manifest(locale: &str, insecure: bool) -> Result<(Manifest, String)> {
    let path = manifest_path(locale);
    let mut last_err = None;
    for server in SERVERS {
        match get_token(server, &path, insecure)
            .and_then(|token| download_file(server, &token, &path, insecure))
            .and_then(|bytes| {
                serde_json::from_slice::<Manifest>(&bytes)
                    .map_err(|e| anyhow!("解析 manifest 失败: {}", e))
            }) {
            Ok(m) => return Ok((m, server.to_string())),
            Err(e) => {
                eprintln!("  服务器 {} 失败：{}", server, e);
                last_err = Some(e);
            }
        }
    }
    Err(anyhow!(
        "所有服务器均失败：{}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// 下载固件包（多服务器轮询，token 与固件路径绑定，需重新获取）
pub fn fetch_firmware(
    manifest: &Manifest,
    locale: &str,
    insecure: bool,
) -> Result<(Vec<u8>, String)> {
    let path = &manifest.latest_firmware_path;
    let mut last_err = None;
    for server in SERVERS {
        match get_token(server, path, insecure)
            .and_then(|token| download_file(server, &token, path, insecure))
        {
            Ok(bytes) => return Ok((bytes, server.to_string())),
            Err(e) => {
                eprintln!("  服务器 {} 失败：{}", server, e);
                last_err = Some(e);
            }
        }
    }
    let _ = locale; // 路径来自 manifest，locale 仅用于接口对称
    Err(anyhow!(
        "所有服务器均失败：{}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

// 需要 Read trait 用于 into_reader().read_to_end
use std::io::Read;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_manifest_path() {
        assert_eq!(manifest_path("cn"), "2026/atk_oa1/upgrade_cn.json");
        assert_eq!(manifest_path("en"), "2026/atk_oa1/upgrade_en.json");
        assert_eq!(manifest_path("tw"), "2026/atk_oa1/upgrade_tw.json");
        assert_eq!(manifest_path("xx"), "2026/atk_oa1/upgrade_cn.json");
    }

    #[test]
    fn test_encode_relative_path() {
        assert_eq!(
            encode_relative_path("2026/atk_oa1/upgrade_cn.json"),
            "2026/atk_oa1/upgrade_cn.json"
        );
        assert_eq!(encode_relative_path("a b/c"), "a%20b/c");
    }

    #[test]
    fn test_manifest_deserialize() {
        let json = r#"{
            "latestVersion": "V1.1",
            "latestFirmwarePath": "2026/atk_oa1/atk_oa1.atk",
            "releases": [
                { "version": "V1.1", "date": "2026-07-21", "summary": "",
                  "changes": ["修复部分AC线测量值偏小的问题"] },
                { "version": "V1.0", "date": "2026-06-23", "summary": "", "changes": ["初始固件版本"] }
            ]
        }"#;
        let m: Manifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.latest_version, "V1.1");
        assert_eq!(m.latest_firmware_path, "2026/atk_oa1/atk_oa1.atk");
        assert_eq!(m.releases.len(), 2);
        assert_eq!(m.releases[0].changes[0], "修复部分AC线测量值偏小的问题");
    }

    #[test]
    fn test_token_deserialize() {
        let json = r#"{"accessToken":"abc","expiresInSeconds":600,"relativePath":"x","maxDownloads":3}"#;
        let t: TokenResponse = serde_json::from_str(json).unwrap();
        assert_eq!(t.access_token, "abc");
        assert_eq!(t.expires_in_seconds, 600);
    }
}

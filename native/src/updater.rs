// 自动更新模块（纯 Rust 实现，镜像旧 tauri-plugin-updater 行为）
//
// 流程：
// 1. check_for_update: 依次尝试多个镜像端点获取 latest.json，解析 manifest，
//    与当前版本做 semver 比较；仅当远端版本更高时返回 Some(UpdateInfo)。
// 2. download_and_install: 流式下载 NSIS 安装包 -> minisign 签名校验（内置公钥）
//    -> 写入临时 .exe -> 以静默模式 (/S /UPDATE /R /ARGS ...) 启动安装程序 ->
//    退出当前进程以便安装程序替换文件。
// 3. fetch_aggregated_release_notes: 从 GitHub Releases API 获取跨版本更新日志，
//    按固定分类顺序合并去重（移植自旧 src/utils/releaseNotes.ts）。

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::StreamExt;
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;

/// 更新清单镜像列表（与旧 tauri.conf.json 的 plugins.updater.endpoints 一致）。
const UPDATE_MIRRORS: [&str; 6] = [
    "https://gh-proxy.org/https://github.com/xiong9151/push-2-talk/releases/latest/download/latest.json",
    "https://hk.gh-proxy.org/https://github.com/xiong9151/push-2-talk/releases/latest/download/latest.json",
    "https://cdn.jsdelivr.net/gh/yyyzl/push-2-talk@latest/latest.json",
    "https://github.com/xiong9151/push-2-talk/releases/latest/download/latest.json",
    "https://cdn.gh-proxy.org/https://github.com/xiong9151/push-2-talk/releases/latest/download/latest.json",
    "https://edgeone.gh-proxy.org/https://github.com/xiong9151/push-2-talk/releases/latest/download/latest.json",
];

/// 嵌入式 minisign 公钥（base64 编码的 minisign 公钥文件内容，来自旧 tauri.conf.json）。
const UPDATE_PUBKEY_B64: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDcxRkY5MzUyRkE3NzY5REEKUldUYWFYZjZVcFAvY1dlaGVac2tkcWF6Y2I3WUJOcWFweUlpSTkzS3A3RVVIZVVPeUp6T1RIeTUK";

const SIGNATURE_INVALID_MSG: &str = "安装包签名验证失败，请从官方渠道下载";
const USER_AGENT: &str = concat!("PushToTalk/", env!("CARGO_PKG_VERSION"));
const MIRROR_TIMEOUT_SECS: u64 = 8;
const DOWNLOAD_TIMEOUT_SECS: u64 = 600;
const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/xiong9151/push-2-talk/releases?per_page=50";
const RELEASE_NOTES_TIMEOUT_SECS: u64 = 8;

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    /// latest.json 中的原始更新说明（对应旧 Tauri `Update::body`）。
    pub body: Option<String>,
    /// 展示用更新说明；初始与 body 相同，调用方可替换为跨版本聚合结果。
    pub notes: Option<String>,
    pub download_url: String,
    pub signature: String,
}

#[derive(Debug, Deserialize)]
struct PlatformRelease {
    #[serde(default)]
    url: String,
    #[serde(default)]
    signature: String,
}

#[derive(Debug, Deserialize)]
struct LatestJson {
    #[serde(default)]
    version: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    platforms: Option<HashMap<String, PlatformRelease>>,
    // 兼容 dynamic 格式（服务端直接返回 url / signature）
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    signature: Option<String>,
}

// ============================================================================
// 版本比较
// ============================================================================

fn normalize_version(raw: &str) -> String {
    raw.trim()
        .trim_start_matches(|c| c == 'v' || c == 'V')
        .trim()
        .to_string()
}

/// 解析 major.minor.patch；忽略前缀 `v` 以及预发布/构建元数据后缀。
fn parse_version(version: &str) -> (u64, u64, u64) {
    let normalized = normalize_version(version);
    let core = normalized
        .split(|c| c == '-' || c == '+')
        .next()
        .unwrap_or("");
    let mut parts = core.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let Some(part) = parts.next() else {
            break;
        };
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        *slot = digits.parse::<u64>().unwrap_or(0);
    }
    (out[0], out[1], out[2])
}

/// 简单 semver 比较（仅比较主/次/修订号）。
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    parse_version(a).cmp(&parse_version(b))
}

// ============================================================================
// 错误分类（中文提示，与旧 useUpdater 保持一致）
// ============================================================================

fn reqwest_error_text(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    if error.is_timeout() {
        text.push_str(" timeout");
    }
    if error.is_connect() {
        text.push_str(" connect network");
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> =
        std::error::Error::source(error);
    while let Some(err) = source {
        text.push_str(": ");
        text.push_str(&err.to_string());
        source = err.source();
    }
    text
}

fn classify_check_errors(errors: &[String]) -> String {
    let lower = errors.join(" | ").to_lowercase();
    if lower.contains("timeout") || lower.contains("timed out") {
        "检查更新超时，请检查网络连接".to_string()
    } else if lower.contains("404") || lower.contains("not found") {
        "未找到更新信息，可能尚未发布新版本".to_string()
    } else if lower.contains("certificate") || lower.contains("ssl") || lower.contains("tls") {
        "安全连接失败，请检查系统时间或网络环境".to_string()
    } else if lower.contains("network")
        || lower.contains("connect")
        || lower.contains("fetch")
        || lower.contains("request")
        || lower.contains("dns")
    {
        "网络连接失败，请检查网络设置".to_string()
    } else if lower.contains("signature") || lower.contains("verify") {
        "更新签名验证失败，请从官方渠道下载".to_string()
    } else {
        "检查更新失败，请稍后重试".to_string()
    }
}

fn classify_download_error(raw: &str) -> String {
    let lower = raw.to_lowercase();
    if lower.contains("timeout") || lower.contains("timed out") {
        "下载超时，请检查网络连接后重试".to_string()
    } else if lower.contains("space") || lower.contains("disk") || lower.contains("storage") {
        "磁盘空间不足，请清理后重试".to_string()
    } else if lower.contains("permission")
        || lower.contains("access denied")
        || lower.contains("access is denied")
        || lower.contains("os error 5")
    {
        "没有写入权限，请以管理员身份运行".to_string()
    } else if lower.contains("signature") || lower.contains("verify") {
        SIGNATURE_INVALID_MSG.to_string()
    } else if lower.contains("network")
        || lower.contains("connect")
        || lower.contains("fetch")
        || lower.contains("request")
        || lower.contains("dns")
    {
        "网络连接中断，请检查网络后重试".to_string()
    } else {
        "下载更新失败，请稍后重试".to_string()
    }
}

fn classify_write_error(error: &std::io::Error) -> String {
    let lower = error.to_string().to_lowercase();
    let disk_full = lower.contains("space")
        || lower.contains("disk")
        || lower.contains("os error 112")
        || lower.contains("os error 28");
    let permission_denied = matches!(error.kind(), std::io::ErrorKind::PermissionDenied)
        || lower.contains("access is denied")
        || lower.contains("permission")
        || lower.contains("os error 5");
    if disk_full {
        "磁盘空间不足，请清理后重试".to_string()
    } else if permission_denied {
        "没有写入权限，请以管理员身份运行".to_string()
    } else {
        format!("写入更新安装包失败: {error}")
    }
}

// ============================================================================
// 更新检查
// ============================================================================

fn parse_latest_json(body: &str) -> Result<UpdateInfo, String> {
    let manifest: LatestJson = serde_json::from_str(body).map_err(|e| format!("parse error: {e}"))?;
    let version = normalize_version(&manifest.version);
    if version.is_empty() {
        return Err("parse error: 更新信息缺少版本号".to_string());
    }

    let (download_url, signature) = if let Some(platforms) = manifest.platforms.as_ref() {
        // Tauri updater 依次查找 `{os}-{arch}-{installer}` 与 `{os}-{arch}`
        let entry = platforms
            .get("windows-x86_64-nsis")
            .or_else(|| platforms.get("windows-x86_64"))
            .ok_or_else(|| "parse error: 更新信息中没有适用于当前平台的安装包".to_string())?;
        (entry.url.trim().to_string(), entry.signature.trim().to_string())
    } else if let (Some(url), Some(sig)) = (manifest.url.as_ref(), manifest.signature.as_ref()) {
        (url.trim().to_string(), sig.trim().to_string())
    } else {
        return Err("parse error: 更新信息格式无效".to_string());
    };

    if download_url.is_empty() {
        return Err("parse error: 更新信息缺少下载地址".to_string());
    }
    if signature.is_empty() {
        return Err("parse error: 更新信息缺少签名".to_string());
    }

    let notes = manifest
        .notes
        .filter(|n| !n.trim().is_empty());
    Ok(UpdateInfo {
        version,
        body: notes.clone(),
        notes,
        download_url,
        signature,
    })
}

/// 检查各镜像的 latest.json 并与当前版本比较。
///
/// 远端版本 > 当前版本返回 `Ok(Some(info))`，否则返回 `Ok(None)`；
/// 网络/解析错误返回中文错误提示。
pub async fn check_for_update(current_version: &str) -> Result<Option<UpdateInfo>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(MIRROR_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(MIRROR_TIMEOUT_SECS))
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("检查更新失败，请稍后重试 ({e})"))?;

    let mut errors: Vec<String> = Vec::new();
    for endpoint in UPDATE_MIRRORS {
        match fetch_manifest(&client, endpoint).await {
            Ok(info) => {
                if compare_versions(&info.version, current_version) == Ordering::Greater {
                    return Ok(Some(info));
                }
                return Ok(None);
            }
            Err(err) => {
                tracing::debug!("更新镜像不可用 {}: {}", endpoint, err);
                errors.push(err);
            }
        }
    }
    Err(classify_check_errors(&errors))
}

async fn fetch_manifest(client: &reqwest::Client, endpoint: &str) -> Result<UpdateInfo, String> {
    let response = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| reqwest_error_text(&e))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("http status {}", status.as_u16()));
    }
    let body = response
        .text()
        .await
        .map_err(|e| reqwest_error_text(&e))?;
    parse_latest_json(&body)
}

// ============================================================================
// 签名校验
// ============================================================================

/// Tauri latest.json 中的 signature（以及 tauri.conf.json 中的 pubkey）是
/// base64 编码的完整 minisign 文本（"untrusted comment: ...\n...\ntrusted comment: ...\n..."）。
/// 也兼容直接传入未编码的 minisign 文本。
fn decode_minisign_text(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SIGNATURE_INVALID_MSG.to_string());
    }
    if trimmed.starts_with("untrusted comment:") {
        return Ok(trimmed.to_string());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|_| SIGNATURE_INVALID_MSG.to_string())?;
    String::from_utf8(decoded).map_err(|_| SIGNATURE_INVALID_MSG.to_string())
}

fn signed_version_from_comment(trusted_comment: &str) -> Option<&str> {
    trusted_comment
        .split('\t')
        .find_map(|field| field.strip_prefix("version:"))
}

/// 使用内置公钥验证安装包 minisign 签名；若签名 trusted comment 中带有 `version:`
/// 字段，还会校验其与清单声明的版本一致（防止降级/版本混淆）。
fn verify_update_signature(
    data: &[u8],
    signature_value: &str,
    announced_version: &str,
) -> Result<(), String> {
    let public_key_text = decode_minisign_text(UPDATE_PUBKEY_B64)?;
    let public_key = PublicKey::decode(&public_key_text)
        .map_err(|_| SIGNATURE_INVALID_MSG.to_string())?;
    let signature_text = decode_minisign_text(signature_value)?;
    let signature =
        Signature::decode(&signature_text).map_err(|_| SIGNATURE_INVALID_MSG.to_string())?;
    public_key
        .verify(data, &signature, true)
        .map_err(|_| SIGNATURE_INVALID_MSG.to_string())?;

    if let Some(signed_version) = signed_version_from_comment(signature.trusted_comment()) {
        if compare_versions(signed_version, announced_version) != Ordering::Equal {
            return Err(SIGNATURE_INVALID_MSG.to_string());
        }
    }
    Ok(())
}

// ============================================================================
// 下载与安装
// ============================================================================

/// 下载安装包、校验签名并以被动模式启动 NSIS 安装程序。
///
/// `progress(downloaded_bytes, total_bytes_opt)` 会被周期性调用（约每 80ms 或每 256KB，
/// 结束时保证调用一次最终值）。签名校验通过且安装程序成功启动后，本函数会调用
/// `std::process::exit(0)` 退出当前进程，因此成功时不会返回。
pub async fn download_and_install(
    update: &UpdateInfo,
    progress: Arc<dyn Fn(u64, Option<u64>) + Send + Sync>,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(DOWNLOAD_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(15))
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("下载更新失败，请稍后重试 ({e})"))?;

    let response = client
        .get(&update.download_url)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .map_err(|e| classify_download_error(&reqwest_error_text(&e)))?;
    let status = response.status();
    if !status.is_success() {
        return Err(classify_download_error(&format!(
            "http status {}",
            status.as_u16()
        )));
    }

    let total = response.content_length();
    progress(0, total);

    let capacity = total
        .unwrap_or(0)
        .min(64 * 1024 * 1024) as usize;
    let mut buffer: Vec<u8> = Vec::with_capacity(capacity);
    let mut downloaded: u64 = 0;
    let mut last_report = Instant::now();
    let mut last_reported: u64 = 0;

    let mut stream = response.bytes_stream();
    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result
            .map_err(|e| classify_download_error(&reqwest_error_text(&e)))?;
        buffer.extend_from_slice(&chunk);
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if last_report.elapsed() >= Duration::from_millis(80)
            || downloaded.saturating_sub(last_reported) >= 256 * 1024
        {
            progress(downloaded, total);
            last_report = Instant::now();
            last_reported = downloaded;
        }
    }
    // 无 Content-Length 时把已下载总字节数当作最终 total，便于 UI 到达 100%
    progress(downloaded, total.or(Some(downloaded)));

    // 写入磁盘前先验证签名
    verify_update_signature(&buffer, &update.signature, &update.version)?;

    // Windows PE 可执行文件魔数校验（与旧插件 infer::app::is_exe 等价的基本保护）
    if buffer.len() < 2 || &buffer[..2] != b"MZ" {
        return Err("更新包格式无效，请从官方渠道下载".to_string());
    }

    let installer_path = temp_installer_path(&update.version);
    std::fs::write(&installer_path, &buffer).map_err(|e| classify_write_error(&e))?;

    let args = current_nsis_install_args();
    launch_installer(&installer_path, &args)?;

    // 与旧 tauri-plugin-updater 一致：安装程序已启动成功，退出当前进程以便替换文件
    std::process::exit(0);
}

fn sanitize_version_for_filename(version: &str) -> String {
    let sanitized: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    // 折叠连续点号，避免文件名中出现 ".."（虽然斜杠已被替换，仍保持文件名整洁安全）
    let sanitized = sanitized.replace("..", "_");
    if sanitized.is_empty() {
        "update".to_string()
    } else {
        sanitized
    }
}

fn temp_installer_path(version: &str) -> PathBuf {
    let safe_version = sanitize_version_for_filename(version);
    let file_name = format!(
        "PushToTalk-{}-installer-{}.exe",
        safe_version,
        uuid::Uuid::new_v4().simple()
    );
    std::env::temp_dir().join(file_name)
}

/// 复刻 tauri-plugin-updater 的 NSIS 参数转义逻辑：
/// 含空格/Tab/`/` 的参数用双引号包裹，并额外转义 `/` 以避免 NSIS 将其当作自身参数。
fn escape_nsis_arg(arg: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let mut cmd: Vec<u16> = Vec::new();
    let bytes = arg.as_encoded_bytes();
    let quote = bytes.is_empty()
        || bytes
            .iter()
            .any(|c| *c == b' ' || *c == b'\t' || *c == b'/');
    if quote {
        cmd.push('"' as u16);
    }
    let mut backslashes: usize = 0;
    for x in arg.encode_wide() {
        if x == '\\' as u16 {
            backslashes += 1;
        } else {
            if x == '"' as u16 {
                cmd.extend((0..=backslashes).map(|_| '\\' as u16));
            }
            backslashes = 0;
        }
        cmd.push(x);
    }
    if quote {
        cmd.extend((0..backslashes).map(|_| '\\' as u16));
        cmd.push('"' as u16);
    }
    OsString::from_wide(&cmd)
}

fn build_nsis_install_args(current_args: &[OsString]) -> String {
    // 本重写版自带 NSIS 安装器（installer/installer.nsi）支持：
    //   /S      NSIS 静默安装标志（安装器内 SilentInstall silent）
    //   /UPDATE 更新模式标记（可跳过确认页）
    //   /R      安装完成后重启应用
    //   /ARGS   把当前启动参数传给重启后的应用
    let mut parts: Vec<OsString> = vec![
        OsString::from("/S"),
        OsString::from("/UPDATE"),
        OsString::from("/R"),
        OsString::from("/ARGS"),
    ];
    for arg in current_args {
        parts.push(escape_nsis_arg(arg));
    }
    parts
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

fn current_nsis_install_args() -> String {
    let current_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    build_nsis_install_args(&current_args)
}

fn to_wide_null(value: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn to_wide_os(value: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn launch_installer(path: &Path, args: &str) -> Result<(), String> {
    let operation = to_wide_null("open");
    let file = to_wide_os(path.as_os_str());
    let parameters = to_wide_null(args);
    let result = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(operation.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(parameters.as_ptr()),
            PCWSTR::null(),
            SW_SHOW,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        Err(format!("启动更新安装程序失败 (ShellExecuteW 错误码 {code})"))
    } else {
        Ok(())
    }
}

// ============================================================================
// 跨版本聚合 release notes
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
struct GithubRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

/// 将 "## 标题\n- 条目" 格式的 release body 拆分为 (标题, 条目列表)。
fn parse_release_body_sections(body: &str) -> Vec<(String, Vec<String>)> {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;

    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(heading) = line.strip_prefix("## ") {
            if let Some(section) = current.take() {
                sections.push(section);
            }
            current = Some((heading.trim().to_string(), Vec::new()));
        } else if let Some((_heading, items)) = current.as_mut() {
            if line.starts_with("- ") {
                items.push(line.to_string());
            }
        }
    }
    if let Some(section) = current.take() {
        sections.push(section);
    }
    sections
}

/// 纯逻辑部分：从给定 releases 中筛选 (current, latest] 的非预发布版本，
/// 按新版本在前排序并按分类顺序合并去重。
fn aggregate_release_bodies(
    current: &str,
    latest: &str,
    releases: &[GithubRelease],
) -> Option<String> {
    if compare_versions(current, latest) != Ordering::Less {
        return None;
    }

    let mut relevant: Vec<&GithubRelease> = releases
        .iter()
        .filter(|r| {
            if r.prerelease || r.draft {
                return false;
            }
            let cmp_current = compare_versions(&r.tag_name, current);
            let cmp_latest = compare_versions(&r.tag_name, latest);
            cmp_current == Ordering::Greater && cmp_latest != Ordering::Greater
        })
        .collect();

    // 新版本在前
    relevant.sort_by(|a, b| compare_versions(&b.tag_name, &a.tag_name));

    // 只有一个版本时无需聚合，调用方使用原始 notes
    if relevant.len() <= 1 {
        return None;
    }

    let category_order = ["✨ 新功能", "🐛 Bug 修复", "🚀 优化改进", "📦 其他"];
    // 保持分类首次出现的顺序（用于未知分类输出）
    let mut merged: Vec<(String, Vec<String>)> = Vec::new();

    for release in relevant {
        let body = release.body.as_deref().unwrap_or("").trim();
        if body.is_empty() {
            continue;
        }
        for (heading, items) in parse_release_body_sections(body) {
            if heading.is_empty() || items.is_empty() {
                continue;
            }
            if let Some((_, existing)) = merged.iter_mut().find(|(h, _)| *h == heading) {
                for item in items {
                    if !existing.contains(&item) {
                        existing.push(item);
                    }
                }
            } else {
                merged.push((heading, items));
            }
        }
    }

    let mut parts: Vec<String> = Vec::new();
    for category in category_order {
        if let Some((_, items)) = merged.iter().find(|(h, _)| h == category) {
            if !items.is_empty() {
                parts.push(format!("## {category}\n{}", items.join("\n")));
            }
        }
    }
    for (heading, items) in &merged {
        if !category_order.contains(&heading.as_str()) && !items.is_empty() {
            parts.push(format!("## {heading}\n{}", items.join("\n")));
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

fn fallback_notes(fallback_body: Option<&str>) -> Option<String> {
    fallback_body
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
}

/// 获取 current（不含）到 latest（含）之间所有版本的 release notes。
///
/// 当无法聚合（版本无差异、匹配到的版本 <= 1 个、GitHub API 请求/解析失败）时，
/// 回退返回 `fallback_body`（若提供）；否则返回 `None`。
pub async fn fetch_aggregated_release_notes(
    current: &str,
    latest: &str,
    fallback_body: Option<&str>,
) -> Option<String> {
    if compare_versions(current, latest) != Ordering::Less {
        return fallback_notes(fallback_body);
    }

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(RELEASE_NOTES_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(RELEASE_NOTES_TIMEOUT_SECS))
        .user_agent(USER_AGENT)
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            tracing::warn!("创建 release notes HTTP 客户端失败: {}", err);
            return fallback_notes(fallback_body);
        }
    };

    let response = match client
        .get(GITHUB_RELEASES_API)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            tracing::warn!("获取累积 release notes 失败: {}", err);
            return fallback_notes(fallback_body);
        }
    };
    if !response.status().is_success() {
        tracing::warn!("获取累积 release notes 失败: HTTP {}", response.status());
        return fallback_notes(fallback_body);
    }

    let releases: Vec<GithubRelease> = match response.json().await {
        Ok(releases) => releases,
        Err(err) => {
            tracing::warn!("解析 GitHub releases 失败: {}", err);
            return fallback_notes(fallback_body);
        }
    };

    match aggregate_release_bodies(current, latest, &releases) {
        Some(notes) => Some(notes),
        None => fallback_notes(fallback_body),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_orders_correctly() {
        assert_eq!(compare_versions("1.7.1", "1.7.0"), Ordering::Greater);
        assert_eq!(compare_versions("1.7.0", "1.7.1"), Ordering::Less);
        assert_eq!(compare_versions("1.7.1", "1.7.1"), Ordering::Equal);
        assert_eq!(compare_versions("v1.10.0", "1.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("2.0", "2.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.7.1-beta.1", "1.7.1"), Ordering::Equal);
        assert_eq!(compare_versions("v2.0.0", "1.99.99"), Ordering::Greater);
    }

    #[test]
    fn latest_json_parsing_extracts_windows_platform() {
        let json = r###"{
            "version": "1.8.0",
            "notes": "## ✨ 新功能\n- 测试",
            "pub_date": "2026-01-01T00:00:00Z",
            "platforms": {
                "windows-x86_64": {
                    "signature": "sig-base64",
                    "url": "https://github.com/xiong9151/push-2-talk/releases/download/v1.8.0/PushToTalk_1.8.0_x64-setup.exe"
                }
            }
        }"###;
        let info = parse_latest_json(json).expect("manifest should parse");
        assert_eq!(info.version, "1.8.0");
        assert_eq!(info.download_url, "https://github.com/xiong9151/push-2-talk/releases/download/v1.8.0/PushToTalk_1.8.0_x64-setup.exe");
        assert_eq!(info.signature, "sig-base64");
        assert_eq!(info.notes.as_deref(), Some("## ✨ 新功能\n- 测试"));
        assert_eq!(info.body, info.notes);
    }

    #[test]
    fn latest_json_prefers_nsis_target() {
        let json = r#"{
            "version": "v1.8.0",
            "platforms": {
                "windows-x86_64": { "signature": "generic", "url": "https://example.com/a.exe" },
                "windows-x86_64-nsis": { "signature": "nsis", "url": "https://example.com/nsis.exe" }
            }
        }"#;
        let info = parse_latest_json(json).expect("manifest should parse");
        assert_eq!(info.version, "1.8.0");
        assert_eq!(info.download_url, "https://example.com/nsis.exe");
        assert_eq!(info.signature, "nsis");
        assert!(info.notes.is_none());
    }

    #[test]
    fn latest_json_rejects_missing_platform() {
        let json = r#"{ "version": "1.8.0", "platforms": { "darwin-aarch64": { "url": "x", "signature": "y" } } }"#;
        assert!(parse_latest_json(json).is_err());
    }

    #[test]
    fn embedded_public_key_is_valid_minisign_key() {
        let text = decode_minisign_text(UPDATE_PUBKEY_B64).expect("pubkey should decode");
        assert!(text.starts_with("untrusted comment: minisign public key"));
        PublicKey::decode(&text).expect("pubkey should parse");
    }

    #[test]
    fn invalid_signature_is_rejected() {
        let err = verify_update_signature(b"hello", "not-a-valid-signature", "1.8.0")
            .expect_err("invalid signature must fail");
        assert_eq!(err, SIGNATURE_INVALID_MSG);
    }

    #[test]
    fn aggregate_release_notes_orders_dedups_and_sorts() {
        let releases = vec![
            GithubRelease {
                tag_name: "v1.4.0".into(),
                body: Some("## ✨ 新功能\n- above-latest".into()),
                prerelease: false,
                draft: false,
            },
            GithubRelease {
                tag_name: "v1.3.0".into(),
                body: Some(
                    "## ✨ 新功能\n- A\n- B\n\n## 🐛 Bug 修复\n- fix1".into(),
                ),
                prerelease: false,
                draft: false,
            },
            GithubRelease {
                tag_name: "v1.2.0".into(),
                body: Some(
                    "## ✨ 新功能\n- A\n- C\n\n## 🚀 优化改进\n- perf1".into(),
                ),
                prerelease: false,
                draft: false,
            },
            GithubRelease {
                tag_name: "v1.1.0".into(),
                body: Some(
                    "## ✨ 新功能\n- D\n\n## 📦 其他\n- misc1\n\n## 自定义分类\n- custom1".into(),
                ),
                prerelease: false,
                draft: false,
            },
            GithubRelease {
                tag_name: "v1.0.0".into(),
                body: Some("## ✨ 新功能\n- current".into()),
                prerelease: false,
                draft: false,
            },
            GithubRelease {
                tag_name: "v1.2.5-beta.1".into(),
                body: Some("## ✨ 新功能\n- prerelease".into()),
                prerelease: true,
                draft: false,
            },
            GithubRelease {
                tag_name: "v1.2.6".into(),
                body: Some("## ✨ 新功能\n- draft".into()),
                prerelease: false,
                draft: true,
            },
        ];

        let notes = aggregate_release_bodies("1.0.0", "1.3.0", &releases)
            .expect("should aggregate");
        let expected = "## ✨ 新功能\n- A\n- B\n- C\n- D\n\n## 🐛 Bug 修复\n- fix1\n\n## 🚀 优化改进\n- perf1\n\n## 📦 其他\n- misc1\n\n## 自定义分类\n- custom1";
        assert_eq!(notes, expected);
    }

    #[test]
    fn aggregate_release_notes_returns_none_for_single_or_no_release() {
        let single = vec![GithubRelease {
            tag_name: "v1.3.0".into(),
            body: Some("## ✨ 新功能\n- A".into()),
            prerelease: false,
            draft: false,
        }];
        assert!(aggregate_release_bodies("1.2.0", "1.3.0", &single).is_none());
        assert!(aggregate_release_bodies("1.3.0", "1.3.0", &single).is_none());
        assert!(aggregate_release_bodies("1.3.0", "1.2.0", &single).is_none());
    }

    #[test]
    fn nsis_install_args_match_tauri_passive_mode() {
        let args = build_nsis_install_args(&[]);
        assert_eq!(args, "/S /UPDATE /R /ARGS");

        let args = build_nsis_install_args(&[OsString::from("--minimized")]);
        assert_eq!(args, "/S /UPDATE /R /ARGS --minimized");

        // 包含 `/` 的参数会被引号包裹，避免 NSIS 当作自身参数
        let args = build_nsis_install_args(&[OsString::from("/path with space/arg")]);
        assert_eq!(args, "/S /UPDATE /R /ARGS \"/path with space/arg\"");
    }

    #[test]
    fn installer_temp_filename_is_sanitized() {
        let path = temp_installer_path("../../evil/v1.8");
        let name = path.file_name().and_then(|n| n.to_str()).unwrap();
        assert!(name.starts_with("PushToTalk-"));
        assert!(name.ends_with(".exe"));
        assert!(!name.contains('/'));
        assert!(!name.contains('\\'));
        assert!(!name.contains(".."));
    }

    #[test]
    fn error_messages_are_chinese() {
        assert_eq!(
            classify_check_errors(&["timeout".to_string()]),
            "检查更新超时，请检查网络连接"
        );
        assert_eq!(
            classify_check_errors(&["http status 404".to_string()]),
            "未找到更新信息，可能尚未发布新版本"
        );
        assert_eq!(
            classify_check_errors(&["certificate verify failed".to_string()]),
            "安全连接失败，请检查系统时间或网络环境"
        );
        assert_eq!(
            classify_download_error("timeout"),
            "下载超时，请检查网络连接后重试"
        );
        assert_eq!(
            classify_download_error("no space left"),
            "磁盘空间不足，请清理后重试"
        );
        assert_eq!(
            classify_download_error("access denied"),
            "没有写入权限，请以管理员身份运行"
        );
    }
}
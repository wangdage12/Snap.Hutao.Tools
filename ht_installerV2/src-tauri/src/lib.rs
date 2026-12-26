mod msi;

use reqwest::blocking::Client;
use reqwest::header::{CONTENT_LENGTH, RANGE, USER_AGENT};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

const API_URL: &str = "https://htserver.wdg12.work/api/download-resources";
const VC_REDIST_X64_URL: &str = "https://aka.ms/vc14/vc_redist.x64.exe";
const DOWNLOAD_THREADS: usize = 5;
const USER_AGENT_VALUE: &str = "SnapHutaoTauriInstaller/2.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageInfo {
    version: String,
    package_type: String,
    download_url: String,
    features: String,
    file_size: String,
    #[serde(default)]
    file_hash: Option<String>,
    created_at: String,
    is_active: bool,
    is_test: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstalledInfo {
    package_type: String,
    version: String,
    install_path: String,
    #[serde(default)]
    product_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstalledApps {
    msi: Option<InstalledInfo>,
    msix: Option<InstalledInfo>,
}

#[derive(Debug, Deserialize)]
struct ApiResponse {
    code: i64,
    data: Vec<ApiPackage>,
}

#[derive(Debug, Deserialize)]
struct ApiPackage {
    version: Option<String>,
    package_type: Option<String>,
    download_url: Option<String>,
    features: Option<String>,
    file_size: Option<String>,
    file_hash: Option<String>,
    created_at: Option<String>,
    is_active: Option<bool>,
    is_test: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapData {
    packages: Vec<PackageInfo>,
    installed: InstalledApps,
    default_install_dir: String,
    is_admin: bool,
    vc_redist_installed: bool,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct InstallEvent {
    kind: String,
    message: String,
    progress: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallRequest {
    package: PackageInfo,
    install_dir: String,
}

#[tauri::command]
async fn bootstrap() -> Result<BootstrapData, String> {
    tauri::async_runtime::spawn_blocking(|| {
        Ok(BootstrapData {
            packages: fetch_packages()?,
            installed: detect_installed_apps()?,
            default_install_dir: default_install_dir(),
            is_admin: is_running_as_admin(),
            vc_redist_installed: is_vc_redist_x64_installed(),
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn refresh_packages() -> Result<Vec<PackageInfo>, String> {
    tauri::async_runtime::spawn_blocking(fetch_packages)
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn refresh_installed() -> Result<InstalledApps, String> {
    tauri::async_runtime::spawn_blocking(detect_installed_apps)
        .await
        .map_err(|error| error.to_string())?
}

static INSTALLING: AtomicBool = AtomicBool::new(false);

struct InstallGuard;
impl InstallGuard {
    fn acquire() -> Result<Self, String> {
        INSTALLING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| "安装正在进行，请稍候。".to_string())
    }
}
impl Drop for InstallGuard {
    fn drop(&mut self) {
        INSTALLING.store(false, Ordering::Release);
    }
}

#[tauri::command]
async fn install_package(app: AppHandle, request: InstallRequest) -> Result<String, String> {
    let guard = InstallGuard::acquire()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        install_package_inner(&app, request)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn install_vc_redist(app: AppHandle) -> Result<String, String> {
    let guard = InstallGuard::acquire()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        install_vc_redist_inner(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn relaunch_as_admin() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        run_script(
            "Start-Process -FilePath $env:HUTAO_INSTALLER -Verb RunAs",
            &[("HUTAO_INSTALLER", &executable)],
        )
        .map(|_| ())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn fetch_packages() -> Result<Vec<PackageInfo>, String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|error| error.to_string())?;
    let payload: ApiResponse = client
        .get(API_URL)
        .header(USER_AGENT, USER_AGENT_VALUE)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| format!("获取安装包列表失败：{error}"))?
        .json()
        .map_err(|error| format!("解析安装包列表失败：{error}"))?;

    if payload.code != 0 {
        return Err(format!("接口返回异常：code={}", payload.code));
    }

    let mut packages: Vec<PackageInfo> = payload
        .data
        .into_iter()
        .filter_map(|item| {
            let package_type = item.package_type.unwrap_or_default().to_lowercase();
            let is_active = item.is_active.unwrap_or(false);
            if !is_active || !matches!(package_type.as_str(), "msix" | "msi") {
                return None;
            }
            let version = item.version?;
            version_key(&version)?;
            let download_url = item.download_url.filter(|url| !url.trim().is_empty())?;
            Some(PackageInfo {
                version,
                package_type,
                download_url,
                features: item.features.unwrap_or_default(),
                file_size: item.file_size.unwrap_or_default(),
                file_hash: item.file_hash,
                created_at: item.created_at.unwrap_or_default(),
                is_active,
                is_test: item.is_test.unwrap_or(false),
            })
        })
        .collect();

    packages.sort_by(|left, right| {
        version_key(&right.version)
            .cmp(&version_key(&left.version))
            .then_with(|| right.package_type.cmp(&left.package_type))
    });

    if packages.is_empty() {
        return Err("没有可用安装包。".to_string());
    }

    Ok(packages)
}

fn install_package_inner(app: &AppHandle, request: InstallRequest) -> Result<String, String> {
    let package = request.package;
    if !package.is_active
        || package.download_url.trim().is_empty()
        || version_key(&package.version).is_none()
    {
        return Err("安装包信息无效，请刷新安装包列表。".into());
    }
    let folder = match package.package_type.as_str() {
        "msi" => Some(msi::directory(&request.install_dir)?),
        "msix" => {
            if !is_running_as_admin() {
                return Err("MSIX 证书安装需要管理员权限，请以管理员身份重新启动安装器。".into());
            }
            if detect_msix_install()
                .is_some_and(|app| version_key(&app.version) > version_key(&package.version))
            {
                return Err("本机已安装更高版本的 MSIX，无法降级。".into());
            }
            None
        }
        other => return Err(format!("不支持的包类型：{other}")),
    };
    let work = make_temp_dir("snap_hutao_installer")?;
    let download = work.path().join("package.bin");
    download_with_fallback(app, &package.download_url, &download, DOWNLOAD_THREADS)?;
    verify_hash(&download, package.file_hash.as_deref())?;
    if let Some(folder) = folder {
        msi::install(app, &download, work.path(), &folder, &package.version)
    } else {
        install_msix_zip(app, &download, work.path())?;
        Ok("MSIX 安装完成。".into())
    }
}

fn verify_hash(path: &Path, expected: Option<&str>) -> Result<(), String> {
    let Some(expected) = expected.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).map_err(|e| e.to_string())?;
    if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected) {
        return Err("安装包 SHA-256 校验失败，请刷新列表后重新下载。".into());
    }
    Ok(())
}

fn install_msix_zip(app: &AppHandle, zip_path: &Path, work_dir: &Path) -> Result<(), String> {
    let extract_dir = work_dir.join("msix");
    emit(app, "status", "正在解压 MSIX 安装包...", 1.0);
    fs::create_dir_all(&extract_dir).map_err(|error| error.to_string())?;

    let archive_file = File::open(zip_path).map_err(|error| error.to_string())?;
    let mut archive = zip::ZipArchive::new(archive_file).map_err(|error| error.to_string())?;
    archive
        .extract(&extract_dir)
        .map_err(|error| format!("解压安装包失败：{error}"))?;

    let msix_path = find_file_with_extension(&extract_dir, "msix")
        .ok_or_else(|| "压缩包中没有找到 .msix 文件。".to_string())?;
    let cert_path = find_file_with_extension(&extract_dir, "cer")
        .ok_or_else(|| "压缩包中没有找到 .cer 证书文件。".to_string())?;

    emit(app, "log", &format!("证书：{}", cert_path.display()), 1.0);
    emit(app, "log", &format!("MSIX：{}", msix_path.display()), 1.0);
    emit(app, "status", "正在核验证书并安装 MSIX...", 1.0);
    run_script(
        include_str!("install-msix.ps1"),
        &[("HUTAO_CERT", &cert_path), ("HUTAO_MSIX", &msix_path)],
    )
    .map(|_| ())
}

fn install_vc_redist_inner(app: &AppHandle) -> Result<String, String> {
    let work_dir = make_temp_dir("snap_hutao_vc_redist")?;
    let installer_path = work_dir.path().join("vc_redist.x64.exe");
    download_with_fallback(app, VC_REDIST_X64_URL, &installer_path, 2)?;
    emit(app, "status", "正在安装 VC++ 运行库...", 1.0);
    let output = hidden_command(&installer_path)
        .args(["/install", "/passive", "/norestart"])
        .output()
        .map_err(|error| format!("启动 VC++ 安装程序失败：{error}"))?;
    let code = output.status.code().unwrap_or(-1);
    match code {
        1641 | 3010 => Ok("VC++ 运行库安装完成，请重启 Windows。".into()),
        0 => Ok("VC++ 运行库安装完成。".into()),
        1638 if is_vc_redist_x64_installed() => Ok("已安装 VC++ 运行库。".into()),
        _ => Err(command_error("VC++ 安装程序", &output)),
    }
}

fn download_with_fallback(
    app: &AppHandle,
    url: &str,
    target: &Path,
    threads: usize,
) -> Result<(), String> {
    match download_ranged(app, url, target, threads) {
        Ok(()) => Ok(()),
        Err(error) => {
            emit(
                app,
                "log",
                &format!("分片下载失败，切换兼容模式：{error}"),
                0.0,
            );
            download_stream(app, url, target)
        }
    }
}

fn download_ranged(
    app: &AppHandle,
    url: &str,
    target: &Path,
    threads: usize,
) -> Result<(), String> {
    fs::create_dir_all(target.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|error| error.to_string())?;
    let client = Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| error.to_string())?;
    let total = client
        .head(url)
        .header(USER_AGENT, USER_AGENT_VALUE)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| format!("无法获取安装包大小：{error}"))?
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| "无法获取安装包大小，不能进行分片下载。".to_string())?;

    if threads == 0 || total < threads as u64 {
        return Err("文件过小，无法分片下载。".to_string());
    }

    emit(
        app,
        "log",
        &format!("开始 {threads} 线程下载，文件大小 {}", format_size(total)),
        0.0,
    );
    emit(app, "status", "正在下载安装包...", 0.0);

    let downloaded = Arc::new(Mutex::new(0u64));
    let mut handles = Vec::new();
    let chunk = total / threads as u64;
    for index in 0..threads {
        let start = index as u64 * chunk;
        let end = if index == threads - 1 {
            total - 1
        } else {
            start + chunk - 1
        };
        let part_path = target.with_extension(format!("part{index}"));
        let downloaded = Arc::clone(&downloaded);
        let url = url.to_string();
        handles.push(thread::spawn(move || -> Result<PathBuf, String> {
            let client = Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .timeout(Duration::from_secs(300))
                .build()
                .map_err(|error| error.to_string())?;
            let mut response = client
                .get(url)
                .header(USER_AGENT, USER_AGENT_VALUE)
                .header(RANGE, format!("bytes={start}-{end}"))
                .send()
                .and_then(|response| response.error_for_status())
                .map_err(|error| error.to_string())?;
            let expected = format!("bytes {start}-{end}/{total}");
            if response.status().as_u16() != 206
                || response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|h| h.to_str().ok())
                    != Some(expected.as_str())
            {
                return Err("服务器未按 Range 请求返回分片内容。".to_string());
            }

            let mut output = File::create(&part_path).map_err(|error| error.to_string())?;
            let mut buffer = [0u8; 256 * 1024];
            loop {
                let read = response
                    .read(&mut buffer)
                    .map_err(|error| error.to_string())?;
                if read == 0 {
                    break;
                }
                output
                    .write_all(&buffer[..read])
                    .map_err(|error| error.to_string())?;
                let mut value = downloaded
                    .lock()
                    .map_err(|_| "下载进度锁定失败。".to_string())?;
                *value += read as u64;
            }
            if output.metadata().map_err(|e| e.to_string())?.len() != end - start + 1 {
                return Err("下载分片长度不符。".into());
            }
            Ok(part_path)
        }));
    }

    loop {
        let progress = *downloaded
            .lock()
            .map_err(|_| "下载进度锁定失败。".to_string())?;
        emit(
            app,
            "progress",
            &format!("已下载 {} / {}", format_size(progress), format_size(total)),
            (progress as f64 / total as f64).clamp(0.0, 1.0),
        );
        if handles.iter().all(|handle| handle.is_finished()) {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }

    let mut part_paths = Vec::new();
    for handle in handles {
        part_paths.push(
            handle
                .join()
                .map_err(|_| "下载线程异常退出。".to_string())??,
        );
    }

    let mut output = File::create(target).map_err(|error| error.to_string())?;
    for part_path in &part_paths {
        let mut part = File::open(part_path).map_err(|error| error.to_string())?;
        io::copy(&mut part, &mut output).map_err(|error| error.to_string())?;
        let _ = fs::remove_file(part_path);
    }

    let actual_size = target.metadata().map_err(|error| error.to_string())?.len();
    if actual_size != total {
        return Err(format!(
            "下载文件大小不匹配：期望 {total} 字节，实际 {actual_size} 字节。"
        ));
    }

    emit(app, "log", "下载完成", 1.0);
    Ok(())
}

fn download_stream(app: &AppHandle, url: &str, target: &Path) -> Result<(), String> {
    fs::create_dir_all(target.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|error| error.to_string())?;
    emit(app, "status", "正在使用兼容模式下载...", 0.0);
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|error| error.to_string())?;
    let mut response = client
        .get(url)
        .header(USER_AGENT, USER_AGENT_VALUE)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| format!("兼容模式下载失败：{error}"))?;
    if response.status().as_u16() != 200 {
        return Err(format!("未返回完整文件：{}", response.status()));
    }
    let total = response.content_length().unwrap_or(0);
    let mut output = File::create(target).map_err(|error| error.to_string())?;
    let mut downloaded = 0u64;
    let mut buffer = [0u8; 256 * 1024];
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        output
            .write_all(&buffer[..read])
            .map_err(|error| error.to_string())?;
        downloaded += read as u64;
        let progress = if total > 0 {
            downloaded as f64 / total as f64
        } else {
            0.0
        };
        let message = if total > 0 {
            format!(
                "已下载 {} / {}",
                format_size(downloaded),
                format_size(total)
            )
        } else {
            format!("已下载 {}", format_size(downloaded))
        };
        emit(app, "progress", &message, progress);
    }
    if downloaded == 0 || (total != 0 && downloaded != total) {
        return Err("下载文件为空或长度不符。".to_string());
    }
    emit(app, "log", "下载完成", 1.0);
    Ok(())
}

fn detect_installed_apps() -> Result<InstalledApps, String> {
    Ok(InstalledApps {
        msi: detect_msi_install()?,
        msix: detect_msix_install(),
    })
}

fn detect_msi_install() -> Result<Option<InstalledInfo>, String> {
    let output = run_powershell_script(include_str!("detect-msi.ps1"))
        .map_err(|e| format!("Windows Installer 检测失败：{e}"))?;
    if output.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&output)
        .map(Some)
        .map_err(|e| format!("无法读取 MSI 安装信息：{e}"))
}

fn detect_msix_install() -> Option<InstalledInfo> {
    let script = r#"
$pkg = Get-AppxPackage -Name '*Snap*Hutao*' -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -eq 'Snap.Hutao' -or $_.Name -like '*Snap*Hutao*' -or $_.PackageFullName -like 'Snap.Hutao_*' } |
  Sort-Object Version -Descending |
  Select-Object -First 1
if ($pkg) {
  $location = $pkg.InstallLocation
  if (-not $location) { $location = '' }
  [pscustomobject]@{ packageType='msix'; version=[string]$pkg.Version; installPath=[string]$location } |
    ConvertTo-Json -Compress
}
"#;
    let output = run_powershell_script(script).ok()?;
    if output.trim().is_empty() {
        return None;
    }
    serde_json::from_str(&output).ok()
}

fn is_vc_redist_x64_installed() -> bool {
    let script = r#"
$paths = @(
  'HKLM:\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64',
  'HKLM:\SOFTWARE\WOW6432Node\Microsoft\VisualStudio\14.0\VC\Runtimes\x64'
)
foreach ($path in $paths) {
  try {
    $item = Get-ItemProperty -Path $path -ErrorAction Stop
    if ($item.Installed -eq 1 -and $item.Major -ge 14) { 'true'; exit 0 }
  } catch {}
}
'false'
"#;
    run_powershell_script(script)
        .map(|output| output.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

fn run_powershell_script(script: &str) -> Result<String, String> {
    run_script(script, &[])
}

fn run_script(script: &str, env: &[(&str, &Path)]) -> Result<String, String> {
    let script = format!(
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); {script}"
    );
    let mut command = hidden_command(system_program(r"WindowsPowerShell\v1.0\powershell.exe"));
    for (name, path) in env {
        command.env(name, path);
    }
    let output = command
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .map_err(|error| format!("启动 PowerShell 失败：{error}"))?;
    if !output.status.success() {
        return Err(command_error("PowerShell", &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn system_program(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join("System32")
        .join(name)
}

fn hidden_command<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

fn command_error(name: &str, output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("{name} 返回码 {}", output.status.code().unwrap_or(-1))
    }
}

fn emit(app: &AppHandle, kind: &str, message: &str, progress: f64) {
    let _ = app.emit(
        "install-event",
        InstallEvent {
            kind: kind.to_string(),
            message: message.to_string(),
            progress,
        },
    );
}

fn find_file_with_extension(root: &Path, extension: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(root).ok()? {
        let path = entry.ok()?.path();
        if path.is_dir() {
            if let Some(found) = find_file_with_extension(&path, extension) {
                return Some(found);
            }
        } else if path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        {
            return Some(path);
        }
    }
    None
}

fn make_temp_dir(prefix: &str) -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .map_err(|e| format!("创建临时目录失败：{e}"))
}

fn make_temp_file_path(prefix: &str, extension: &str) -> Result<PathBuf, String> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_millis();
    Ok(std::env::temp_dir().join(format!("{prefix}_{millis}.{extension}")))
}

fn default_install_dir() -> String {
    std::env::var("ProgramFiles")
        .map(|value| {
            PathBuf::from(value)
                .join("Snap.Hutao")
                .to_string_lossy()
                .to_string()
        })
        .unwrap_or_else(|_| "C:\\Program Files\\Snap.Hutao".to_string())
}

fn format_size(size: u64) -> String {
    let mut value = size as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024.0 || unit == "GB" {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    format!("{size} B")
}

fn version_key(version: &str) -> Option<[u32; 4]> {
    let mut value = [0; 4];
    let version = version.trim();
    for (i, part) in version
        .strip_prefix(['v', 'V'])
        .unwrap_or(version)
        .split('.')
        .enumerate()
    {
        *value.get_mut(i)? = part.parse().ok()?;
    }
    Some(value)
}

fn is_running_as_admin() -> bool {
    let script = "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltinRole]::Administrator)";
    run_powershell_script(script)
        .map(|output| output.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if INSTALLING.load(Ordering::Acquire) {
                    api.prevent_close();
                    let _ = window.emit("install-close-blocked", ());
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            refresh_packages,
            refresh_installed,
            install_package,
            install_vc_redist,
            relaunch_as_admin
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

use super::{
    detect_msi_install, emit, hidden_command, make_temp_file_path, run_script, version_key,
};
use serde::Deserialize;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tauri::AppHandle;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Package {
    product_code: String,
    version: String,
    installed: bool,
}

pub(super) fn directory(input: &str) -> Result<PathBuf, String> {
    let input = input.trim().replace('/', "\\");
    let input = input.strip_prefix(r"\\?\").unwrap_or(&input);
    let trimmed = input.trim_end_matches('\\');
    let path = Path::new(trimmed);
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
        || !path.is_absolute()
        || path.file_name().is_none()
        || trimmed[2..]
            .split('\\')
            .any(|part| part.ends_with([' ', '.']))
        || trimmed[2..]
            .chars()
            .any(|c| c.is_control() || "\"<>|?*:".contains(c))
        || path.is_file()
    {
        return Err(
            "请指定本地磁盘上的完整安装目录，不能使用盘符根目录、相对路径或包含引号的路径。".into(),
        );
    }
    Ok(path.to_owned())
}

// The download endpoint may serve a direct MSI or a ZIP with a nested MSI.
// Never use a URL or an archive member as the local output path.
fn unpack(download: &Path, work: &Path) -> Result<PathBuf, String> {
    let mut file = File::open(download).map_err(|e| e.to_string())?;
    let mut magic = [0; 8];
    file.read_exact(&mut magic)
        .map_err(|_| "下载的 MSI 文件不完整。")?;
    let path = work.join("Snap.Hutao.msi");
    if magic == [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1] {
        drop(file);
        fs::rename(download, &path).map_err(|e| e.to_string())?;
    } else if magic.starts_with(b"PK\x03\x04") {
        let mut archive =
            zip::ZipArchive::new(file).map_err(|e| format!("读取 MSI 压缩包失败：{e}"))?;
        let mut selected = None;
        for index in 0..archive.len() {
            let item = archive.by_index_raw(index).map_err(|e| e.to_string())?;
            if item.is_file() && item.name().to_ascii_lowercase().ends_with(".msi") {
                if selected.replace(index).is_some() {
                    return Err("压缩包中有多个 MSI，请使用单个语言的安装包。".into());
                }
            }
        }
        let mut item = archive
            .by_index(selected.ok_or("压缩包中没有 MSI 文件。")?)
            .map_err(|e| e.to_string())?;
        let mut out = File::create(&path).map_err(|e| e.to_string())?;
        let copied = io::copy(&mut item, &mut out).map_err(|e| format!("解压 MSI 失败：{e}"))?;
        if copied != item.size() || copied == 0 {
            return Err("解压后的 MSI 文件不完整。".into());
        }
    } else {
        return Err("下载内容不是 MSI 或 ZIP，请检查下载链接。".into());
    }
    Ok(path)
}

fn inspect(path: &Path) -> Result<Package, String> {
    let data = run_script(include_str!("inspect-msi.ps1"), &[("HUTAO_MSI_PATH", path)])
        .map_err(|e| format!("无法验证 Snap.Hutao MSI 安装包：{e}"))?;
    serde_json::from_str(&data).map_err(|e| format!("无法读取 MSI 版本信息：{e}"))
}

fn arguments(cmd: &mut Command, msi: &Path, folder: &Path, log: &Path, repair: bool) {
    cmd.arg("/i")
        .arg(msi)
        .args(["/passive", "/norestart", "/L*v"])
        .arg(log);
    if repair {
        // Re-cache and repair the same ProductCode in its registered directory.
        cmd.args(["REINSTALL=ALL", "REINSTALLMODE=vomus"]);
    } else {
        // MSI requires the quotes around the property VALUE. directory() rejects
        // embedded quotes, control characters and trailing separators.
        cmd.raw_arg(format!("INSTALLFOLDER=\"{}\"", folder.display()));
    }
}

fn result(code: i32) -> Result<bool, String> {
    let reason = match code {
        0 => return Ok(false),
        1641 | 3010 => return Ok(true),
        1602 | 1223 => "用户取消了安装或管理员授权",
        1603 => "安装失败，请关闭正在运行的胡桃并检查目录权限和磁盘空间",
        1618 => "另一个安装程序正在运行，请等待完成后重试",
        1619 | 1620 => "无法打开安装包，请重新下载",
        1625 => "系统策略禁止安装",
        1633 => "当前系统不支持此安装包",
        1638 => "存在冲突的已安装版本，请刷新安装信息",
        1639 => "Windows Installer 未识别命令行参数",
        _ => "Windows Installer 安装失败",
    };
    Err(format!("{reason}（MSI {code}）"))
}

pub(super) fn install(
    app: &AppHandle,
    download: &Path,
    work: &Path,
    folder: &Path,
    version: &str,
) -> Result<String, String> {
    emit(app, "status", "正在校验 MSI 安装包...", 1.0);
    let path = unpack(download, work)?;
    let package = inspect(&path)?;
    let actual = version_key(&package.version);
    if actual.is_none() || actual != version_key(version) {
        return Err(format!(
            "选择的版本为 {version}，安装包实际版本为 {}，已停止安装。",
            package.version
        ));
    }

    if let Some(current) = detect_msi_install()? {
        if version_key(&current.version) > actual {
            return Err(format!(
                "本机已安装较新版本 {}，不支持降级。",
                current.version
            ));
        }
        if !current.install_path.is_empty()
            && !current
                .install_path
                .eq_ignore_ascii_case(&folder.to_string_lossy())
        {
            return Err(format!(
                "为避免重复安装，请使用已安装目录 {}。如需更换目录，请先卸载旧版。",
                current.install_path
            ));
        }
    }
    let log = make_temp_file_path("snap_hutao_msi", "log")?;
    emit(app, "log", &format!("MSI 日志：{}", log.display()), 1.0);
    emit(app, "log", &format!("安装路径：{}", folder.display()), 1.0);
    emit(
        app,
        "status",
        if package.installed {
            "正在修复 MSI 安装..."
        } else {
            "正在运行 MSI 安装程序..."
        },
        1.0,
    );
    let mut command = hidden_command(super::system_program("msiexec.exe"));
    arguments(&mut command, &path, folder, &log, package.installed);
    let status = command
        .status()
        .map_err(|e| format!("启动 Windows Installer 失败：{e}"))?;
    let restart = result(status.code().unwrap_or(-1))
        .map_err(|e| format!("{e}。详细日志：{}", log.display()))?;
    if restart {
        return Ok("MSI 安装成功，请重启 Windows 后使用。".into());
    }
    let current = detect_msi_install().map_err(|e| format!("MSI 已完成，安装状态核对失败：{e}"))?;
    if !current.is_some_and(|item| {
        item.product_code
            .eq_ignore_ascii_case(&package.product_code)
            && version_key(&item.version) == actual
            && item
                .install_path
                .eq_ignore_ascii_case(&folder.to_string_lossy())
    }) || !folder.join("Snap.Hutao.exe").is_file()
    {
        return Err(format!(
            "MSI 已完成，但未能在指定目录确认目标版本。请检查日志：{}",
            log.display()
        ));
    }
    Ok("MSI 安装完成，已核对版本和安装路径。".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn paths_are_local_and_unambiguous() {
        assert_eq!(
            directory(r"\\?\D:\游戏 & Apps\胡桃\").unwrap(),
            Path::new(r"D:\游戏 & Apps\胡桃")
        );
        for bad in [
            "",
            "中文",
            "D:",
            r"D:\",
            r"..\test",
            r"\\server\test",
            r"D:\a\..\b",
            "D:\\app\" REBOOT=Force",
            "D:\\app\nbad",
            "D:\\app:bad",
        ] {
            assert!(directory(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn versions_are_numeric_and_padded() {
        assert_eq!(version_key("v1.18.9"), version_key("1.18.9.0"));
        assert!(version_key("1.18.10") > version_key("1.18.9.99"));
        assert!(version_key("1.18.9.1") > version_key("1.18.9"));
        assert_eq!(version_key("1.foo"), None);
    }

    #[test]
    fn preserves_argument_boundaries_without_running_msi() {
        let folder = directory(r"D:\胡桃 & O'Brien (x64)\").unwrap();
        let path = Path::new(r"C:\temp path\胡桃.msi");
        let log = Path::new(r"C:\temp path\日志.log");
        for repair in [false, true] {
            // Read the child process command line without invoking Windows Installer.
            let mut probe = hidden_command("powershell.exe");
            probe.args(["-NoProfile","-NonInteractive","-Command",
                "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); [Environment]::GetCommandLineArgs() | ConvertTo-Json -Compress; #"]);
            arguments(&mut probe, path, &folder, log, repair);
            let out = probe.output().unwrap();
            assert!(out.status.success(), "{:?}", out);
            let args: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();
            let index = args.iter().position(|arg| arg == "/i").unwrap();
            assert_eq!(
                args[index..index + 6],
                [
                    "/i",
                    path.to_str().unwrap(),
                    "/passive",
                    "/norestart",
                    "/L*v",
                    log.to_str().unwrap()
                ]
            );
            if repair {
                assert_eq!(args[index + 6..], ["REINSTALL=ALL", "REINSTALLMODE=vomus"]);
            } else {
                assert_eq!(
                    args[index + 6..],
                    [format!("INSTALLFOLDER={}", folder.display())]
                );
            }
        }
    }

    #[test]
    fn reboot_is_success_and_errors_keep_code() {
        assert_eq!(result(0), Ok(false));
        for code in [1641, 3010] {
            assert_eq!(result(code), Ok(true));
        }
        for code in [1602, 1603, 1618, 1639, 999] {
            assert!(result(code).unwrap_err().contains(&code.to_string()));
        }
    }

    #[test]
    fn direct_msi_or_html() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("download");
        fs::write(&path, b"<html>error</html>").unwrap();
        assert!(unpack(&path, work.path()).is_err());
        fs::write(&path, [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]).unwrap();
        assert!(unpack(&path, work.path()).unwrap().is_file());
    }

    #[test]
    fn extracts_only_a_single_msi_to_a_fixed_location() {
        for count in 0..=2 {
            let work = tempfile::tempdir().unwrap();
            let path = work.path().join("download");
            let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
            zip.start_file("说明.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            for index in 0..count {
                zip.start_file(
                    format!("release/{index}.MSI"),
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
                zip.write_all(b"payload").unwrap();
            }
            drop(zip.finish().unwrap());
            let found = unpack(&path, work.path());
            if count == 1 {
                assert_eq!(fs::read(found.unwrap()).unwrap(), b"payload");
                assert!(!work.path().join("release").exists());
            } else {
                assert!(found.is_err());
            }
        }
    }

    #[test]
    fn optional_sha256() {
        let file = tempfile::NamedTempFile::new().unwrap();
        super::super::verify_hash(file.path(), None).unwrap();
        super::super::verify_hash(
            file.path(),
            Some("E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"),
        )
        .unwrap();
        assert!(super::super::verify_hash(file.path(), Some("bad")).is_err());
    }

    #[test]
    fn prevents_double_install() {
        let guard = super::super::InstallGuard::acquire().unwrap();
        assert!(super::super::InstallGuard::acquire().is_err());
        drop(guard);
        assert!(super::super::InstallGuard::acquire().is_ok());
    }

    #[test]
    fn reads_windows_installer_registration() {
        if let Some(installed) = detect_msi_install().unwrap() {
            assert!(version_key(&installed.version).is_some());
            assert!(!installed.product_code.is_empty());
            println!("{} {}", installed.version, installed.install_path);
        }
    }

    #[test]
    #[ignore = "set HUTAO_MSI_PATH to a built MSI to inspect without installing"]
    fn reads_built_package() {
        let package = inspect(Path::new(&std::env::var_os("HUTAO_MSI_PATH").unwrap())).unwrap();
        assert!(version_key(&package.version).is_some());
        println!(
            "{} {} installed={}",
            package.product_code, package.version, package.installed
        );
    }
}

# Snap Hutao Installer V2

使用 Tauri 2、Vue 和 Fluent UI 的 Windows x64 安装器。

## 构建和检查

在项目根目录运行以下命令。需要 Node.js、Rust MSVC 工具链和 Visual Studio C++ 构建工具。

```powershell
npm ci
npm run tauri -- --no-bundle
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib
```

默认产物为 `src-tauri\target\release\ht_installerv2.exe`。安装器从下载接口读取资源列表，构建 MSI 不会自动发布新版本。

要核对本地 MSI，可将环境变量 `HUTAO_MSI_PATH` 设为安装包的完整路径，运行以下命令。测试只读取安装记录和 MSI 数据库。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib -- --include-ignored --nocapture
```

## 发布约定

- 每条 MSI 资源对应一个独立 MSI，或仅含一个 MSI 的 ZIP。不同语言分别打包。版本可以写成 `1.18.9` 或 `1.18.9.0`，必须与包内版本相符。
- `file_hash` 留空时兼容旧资源。填写时使用整个下载文件的 SHA-256 十六进制值。ZIP 使用压缩包自身的哈希。
- 保持 UpgradeCode 和主程序组件 GUID 稳定。WiX 从主程序文件读取版本，Windows Installer 升级比较只使用前三段，正式发版应递增前三段之一。
- 首次安装使用 `INSTALLFOLDER` 指定本地目录。已安装时使用登记目录，同一 ProductCode 走修复流程。详细日志保存在 `%TEMP%\snap_hutao_msi_*.log`。
- MSIX 资源应包含 MSIX 和匹配的 CER。安装器核对发布者、公钥及签名证书，仅将证书导入本地计算机的 TrustedPeople。轮换密钥时需要同步更新 `src-tauri/src/install-msix.ps1`。

在隔离测试系统中验证首次安装、升级、同版本修复、取消提权、重启提示和卸载。检查自定义目录、快捷方式、系统安装记录，以及完成页退出按钮。

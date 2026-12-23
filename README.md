# PDM tools

PDM tools 是面向 CATIA / PDM 场景的桌面工具集，当前主线为 Rust 重构版（原生 Win32，无 .NET / WebView 依赖）。

## 分支说明

| 分支 / 标签 | 说明 |
| --- | --- |
| `rust` | 当前开发分支，Rust 重构版源码；仅当程序源码/构建配置变化并推送时，由 GitHub Actions 自动构建、递增版本并生成 GitHub Release（只改 README、LICENSE 等文档不会触发） |


## 目录结构

```
.github/workflows/build-rust.yml   # 自动版本递增、构建、打包并发布 GitHub Release
rust/                              # Rust workspace（详细说明见 rust/README.md）
  crates/pdm-tools                 # 主程序（PDM tools.exe）
  crates/pdm-com                   # CATIA / PDM COM 组件（pdm_com.dll）
  crates/pdm-updater               # 升级程序（PDMUpdateManager.exe）
  crates/pdm-version-publisher     # 可选：向旧 SFTP 渠道上传 ver.dat
  crates/pdm-core / pdm-automation / pdm-win
  installer/PDM.Installer          # WiX 安装包工程（PDM tools.msi）
  scripts/set-version.ps1          # 统一更新各处版本号
  package-release.ps1              # 本地测试、构建与打包脚本
  README.md                        # 构建、运行、更新机制与发布说明
```

## 版本与发布

- 版本号采用 `X.Y.Z`，从 `1.0.0` 开始；GitHub 标签为 `vX.Y.Z`，与程序版本、Release 标题一致。
- 每次向 `rust` 分支推送**程序源码或构建配置**（`rust/crates/**`、`rust/installer/**`、`rust/scripts/**`、
  `rust/package-release.ps1`、`rust/Cargo.toml`、`rust/Cargo.lock`，排除 `*.md`）时，工作流会读取已有最大
  `vX.Y.Z` 标签，将补丁号加一（首次发布为 `1.0.0`），
  回写版本号并提交回 `rust` 分支，然后构建 `PDM tools.msi` 与便携版 zip，创建新的 GitHub Release。
- 构建时会自动对 4 个可执行文件/DLL 与 MSI 安装包做代码签名（自签名证书 `CN=BeginnerWu`，私钥存于
  GitHub Actions Secrets）；其他电脑默认仍提示未知发布者，本机可运行
  `rust/scripts/trust-signing-cert.ps1` 导入公钥证书（`rust/certs/PDM-tools-code-signing.cer`）消除提示。
- 客户端启动后从 GitHub Release 检查新版本并下载安装包，详见 [rust/README.md](rust/README.md)。
  客户端不使用任何令牌访问 Release，因此仓库必须为 **Public**。
- 仓库不包含 `server_creds.bin`（本机服务器凭据，已由 `.gitignore` 忽略）；请自行放到程序同目录，
  MSI、便携 zip 与 Release 资产同样不附带该文件。
- 服务器地址不再内置默认值：首次启动时登录窗“服务器”栏为空并浅灰显示“请输入服务器地址”，
  输入后保存到本机 `config.dat`，下次打开自动回填并直接使用。

## 许可

**Copyright (c) 2026 BeginnerWu. All rights reserved.**

本仓库仅供作者个人自用，源码公开仅用于本人跨设备查看与备份，**未授予任何人使用许可**。除 GitHub 平台内浏览及按平台功能创建 Fork 外，任何人不得使用、复制、修改、分发、运行、部署或商用本作品的任何部分。详见 [LICENSE](LICENSE)。

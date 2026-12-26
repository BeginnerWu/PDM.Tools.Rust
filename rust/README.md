# PDM tools — Rust 重构版（原生 Win32 + windows-rs）

本目录是用 Rust 对原 C# 版 PDM tools 的完整重构：保持原软件功能不删减，复用原有数据文件与
COM ProgID/CLSID，主程序不依赖 .NET 运行时。

## 1. 工程结构（Cargo workspace）

| crate | 产物 | 说明 |
| --- | --- | --- |
| `pdm-core` | 库 | 用户/设置/配置/凭据、AES-256-CBC 与 DPAPI 加解密、SFTP（russh）、版本比较、旧版上传与 GitHub Release 检查/下载（ureq） |
| `pdm-automation` | 库 | COM 客户端：`CLSIDFromProgID`/`CoCreateInstance`/`GetActiveObject` + IDispatch 晚绑定 |
| `pdm-win` | 库 | 轻量 Win32 界面封装（窗口、控件、消息框、字体、DPI 缩放、工作线程投递等） |
| `pdm-tools` | `pdm-tools.exe` | 分发客户端：登录（调用鉴权服务，不持 SFTP 凭据）、修改密码、主窗体 Form1、单实例唤醒、`--version-file-upload` 模式 |
| `pdm-com` | `pdm_com.dll` | 7 个 COM 类（全部 CATIA/Excel 自动化逻辑），手写 IDispatch/IClassFactory，`HKCU\Software\Classes` 注册 |
| `pdm-updater` | `PDMUpdateManager.exe` | 独立升级程序：从 GitHub 最新 Release 下载 MSI 并静默安装（对应原 UpdaterApp） |
| `pdm-version-publisher` | `VersionPublisher.exe` | 版本发布命令行工具（可上传安装包并更新 ver.dat） |
| `installer/PDM.Installer` | `PDM tools.msi` | WiX v6 安装工程：打包主程序、COM DLL、升级器、快捷方式与安装路径注册表 |
| `package-release.ps1` | — | 本地一键脚本：测试 → 构建 → 生成 MSI（可选上传旧 SFTP ver.dat 渠道） |
| `scripts/set-version.ps1` | — | 同步更新 Cargo.toml / APP_VERSION / app.rc / WiX 默认版本 |

> 管理员工具 `pdm-setting.exe` 与鉴权服务（Cloudflare Worker）源码位于独立的**私有仓库**，不随本仓库分发，
> 也不包含在客户端安装包/便携包中。客户端只通过 `https://pdm.wurunxiang.cloudns.be` 调用鉴权服务登录并取 setting attrs。

## 2. 构建

环境：Rust stable（本机为 GNU 工具链 `x86_64-pc-windows-gnu`，需把 MSYS2 的 `ucrt64\bin` 放入 PATH 以便链接）：

```bash
export PATH="/c/msys64/ucrt64/bin:$HOME/.cargo/bin:$PATH"
cargo test --workspace          # 单元测试全部通过
cargo build --release --workspace
```

产物位于 `target/release/`：

| 文件 | 大小（本机实测） | 说明 |
| --- | --- | --- |
| `pdm-tools.exe` | 2.27 MB | 主程序，分发时重命名为 `PDM tools.exe`（升级程序按进程名 `PDM tools` 关闭主程序） |
| `pdm_com.dll` | 4.80 MB | 7 个 COM 类的进程内组件 |
| `PDMUpdateManager.exe` | 478 KB | 升级程序 |
| `VersionPublisher.exe` | 1.76 MB | 版本发布 CLI |

可选：`cargo run -p pdm-com --example com_smoke` 运行 COM 端到端冒烟测试（需先注册 `pdm_com.dll`）。

### GitHub Actions 自动构建与发布（rust 分支）

仓库根目录的工作流 `.github/workflows/build-rust.yml`（要求本目录位于仓库根的 `rust/` 下）：

- **触发**：仅当程序源码或构建配置（`crates/**`、`installer/**`、`scripts/**`、`package-release.ps1`、
  `Cargo.toml`、`Cargo.lock`，排除 `*.md`）变化并推送到 `rust` 分支，以及在 Actions 页面手动 `workflow_dispatch`；
  只修改 README、LICENSE、`.gitignore` 等非程序文件不会构建或发布新版本。
- **环境**（`windows-latest`）：MSYS2 UCRT64（`gcc` 与 `windres`）+ Rust GNU 工具链
  `stable-x86_64-pc-windows-gnu` + .NET 8 SDK；WiX v6 由 NuGet 自动还原。
- **版本规则**：从 `1.0.0` 开始；每次推送在已有最大 `vX.Y.Z` 标签基础上自动把补丁号加 1
  （`v1.0.0` → `v1.0.1` → `v1.0.2` …），首次无标签时使用 `1.0.0`。
- **自动版本回写**：`scripts/set-version.ps1` 同步写入 `Cargo.toml`、`pdm-core/src/lib.rs` 的
  `APP_VERSION`、`app.rc` 的 FileVersion/ProductVersion 与 WiX 默认 ProductVersion（四段式），
  然后由工作流把改动提交回 `rust` 分支（提交信息 `chore: release vX.Y.Z [skip ci]`）。
  使用 `GITHUB_TOKEN` 推送不会再次触发工作流；任务带 `github.actor != 'github-actions[bot]'` 保护，
  并使用串行 concurrency，避免同一次推送产生重复发布。
- **构建与校验**：调用 `package-release.ps1 -NoUpload`（单元测试 → release 构建 → 同步 `dist` → 可选代码签名 →
  生成 `PDM tools.msi` → 签名 MSI），并生成带版本号的安装包 `PDM-tools-<版本>-win-x64.msi` 与便携版
  `PDM-tools-<版本>-win-x64-portable.zip`，同时上传 Actions Artifact `PDM-tools-<版本>-win-x64`
  （含 MSI、4 个可执行文件/DLL、README、便携 zip）。
- **代码签名**：工作流使用仓库 Secrets `WINDOWS_SIGN_PFX_BASE64` 与 `WINDOWS_SIGN_PFX_PASSWORD` 提供的
  自签名代码签名证书（`CN=BeginnerWu`，有效期至 2036-12-20，指纹
  `9BF6AF2498267B8A9C3AC1AE45EFB1F4CD3E7580`），在打包阶段自动给 `PDM tools.exe`、`pdm_com.dll`、
  `PDMUpdateManager.exe`、`VersionPublisher.exe` 与 `PDM tools.msi` 签名（SHA256 + RFC3161 时间戳，
  时间戳服务不可用时回退为不带时间戳），发布前逐个校验签名，缺签名会直接失败。公钥证书位于
  `rust/certs/PDM-tools-code-signing.cer`。
  - **MSI 安装时自动信任（本机所有用户）**：安装包内附带公钥证书
    `PDM-tools-code-signing.cer`，安装阶段以管理员权限执行延迟自定义操作
    `certutil -addstore`，把证书写入本机 `LocalMachine\Root` 与
    `LocalMachine\TrustedPublisher`，装一次后本机所有用户都信任发布者。安装前按证书指纹检查
    对应存储：已存在则跳过（升级时不会重复导入，缺失其中一个会只补另一个）；卸载时只移除
    安装目录里的 `.cer` 文件，证书存储中的信任保留；修复安装时若证书被删会重新导入。
    首次安装的 UAC 提示发生在证书导入之前，仍可能显示“未知发布者”，接受后安装完成即写入信任，
    后续升级、运行及文件属性中显示发布者 `BeginnerWu`。
  - 未通过 MSI 安装（便携版）或只需要当前用户信任时，可手动运行
    `powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\trust-signing-cert.ps1`
    （仅把公钥证书导入当前用户的 `Root` 与 `TrustedPublisher` 存储，无需管理员权限）。
  - 从未导入该证书的电脑仍会显示未知发布者/SmartScreen 提示（自签名证书的固有限制）。
  - 本地签名构建：设置环境变量 `PDM_SIGN_PFX_PATH`（PFX 路径）与 `PDM_SIGN_PFX_PASSWORD` 后运行
    `package-release.ps1`；不设置则跳过签名。私钥 PFX 仅保存在 GitHub Secrets，`.gitignore` 已忽略
    `*.pfx`/`*.p12`/`*.pvk`。
- **GitHub Release**：每次运行都会创建一个新的 Release，标签与名称均为 `vX.Y.Z`，附带
  `PDM-tools-<版本>-win-x64.msi` 与 `PDM-tools-<版本>-win-x64-portable.zip`；标签指向本次版本提交
  （`target_commitish`），自动生成 Release Notes。
- **客户端更新**：见下文「登录与更新」，不再依赖 SFTP 上的 `update/ver.dat`；因此仓库必须为**公开仓库**
  （私有仓库的 Release API 对未认证客户端返回 404）。客户端优先匹配名为 `PDM tools.msi` 的资产，
  否则选择任意 `.msi` 资产，因此带版本号的 MSI 文件名可直接被识别。

### 本地一键打包（可选保留旧 SFTP ver.dat 上传渠道）

Rust 版由脚本 `package-release.ps1` 串联本地测试、构建与 MSI 生成；旧的 SFTP `ver.dat` 发布渠道仍保留为
可选能力（`VersionPublisher.exe`），新版本分发与客户端更新已改为 GitHub Actions / GitHub Release：

```powershell
cd rust
.\package-release.ps1                 # 测试 + release 构建 + 同步 dist + 生成 MSI + 上传旧 SFTP ver.dat
.\package-release.ps1 -NoUpload       # 只在本机生成 dist\PDM tools (Rust)\PDM tools.msi，不上传
.\package-release.ps1 -SkipTests      # 跳过测试（仍编译）
.\package-release.ps1 -Version 1.0.1 -NoUpload   # 指定版本（需与源码版本一致）
```

脚本步骤：

1. `cargo test --workspace`、`cargo build --release --workspace`（自动把 `ucrt64\bin` 加入 PATH）。
2. 复制 `pdm-tools.exe`（改名 `PDM tools.exe`）、`pdm_com.dll`、`PDMUpdateManager.exe`、
   `VersionPublisher.exe`、`README.md` 到 `..\dist\PDM tools (Rust)\`。
3. `dotnet build installer\PDM.Installer\PDM.Installer.wixproj -c Release`（WiX v6，SDK 从 NuGet 还原；
   本机已缓存 `WixToolset.Sdk 6.0.0`，无需单独安装 WiX），生成 `PDM tools.msi` 并复制到发布目录。
4. 调用 `VersionPublisher.exe -assembly <PDM tools.exe> -msi <PDM tools.msi>`：
   **先上传** MSI 到 `{dir}/update/PDM tools.msi`，**再写入** `{dir}/update/ver.dat`
   （内容 `{版本}\nPDM tools.msi`），避免客户端先看到新版本而后端安装包尚未就绪。

上传凭据优先级：命令行 `-SftpUser/-SftpPass` 或脚本参数 > 环境变量 `PDM_SFTP_*` >
`dist\PDM tools (Rust)\server_creds.bin`；服务器地址优先级：`-SftpHost` > 环境变量 `PDM_SFTP_HOST` >
`server_creds.bin` 中的 `Host`，未提供地址时报错退出（不再有内置默认地址）。
`server_creds.bin` 已被 `.gitignore` 忽略，不提交到仓库，也不会打包进 MSI/便携 zip。

版本号起点为 `1.0.0`（当前值见 `Cargo.toml`、`crates/pdm-core/src/lib.rs` 的 `APP_VERSION`、
`crates/pdm-tools/resources/app.rc` 的 FileVersion/ProductVersion）。本地修改版本可执行
`.\scripts\set-version.ps1 -Version 1.0.1`，脚本会同步四处文件（包括 WiX 默认四段式
`1.0.1.0`）；`package-release.ps1` 会校验版本一致，不一致时中止。CI 会自动执行上述更新与提交。

安装包说明：UpgradeCode 与原版一致（`04668088-6CCA-4840-8C4E-75411AEFAF80`），有效版本更高或同版本
覆盖安装时会先卸载旧版（`AllowSameVersionUpgrades`）；默认安装到 `D:\Program Files\PDM tools`，
升级时由升级程序通过 `INSTALLFOLDER` 指回原安装目录。MSI 只包含 `PDM tools.exe`、`pdm_com.dll`、
`PDMUpdateManager.exe`、快捷方式与 `HKLM\SOFTWARE\WuAdrian\PDM tools` 安装路径信息；
**不包含** `server_creds.bin`，已有安装目录中的凭据文件在升级时保留，全新安装需另行放置。

### 已准备好的可直接运行目录

`../dist/PDM tools (Rust)/` 已放入 4 个可执行文件、`PDM tools.msi` 与 `README.md`。

## 3. 部署与验证

1. **COM DLL**：把 `pdm_com.dll` 放在 `PDM tools.exe` 同目录即可。主程序启动时会自动调用它的
   `DllRegisterServer`，在 `HKCU\Software\Classes` 下写入 7 个 ProgID/CLSID（无需管理员权限）。
   也可手动注册：`regsvr32 /s pdm_com.dll`（或 `regsvr32 /u /s pdm_com.dll` 反注册）。
2. **服务器地址与凭据**：
   - 服务器地址不再内置默认值：首次启动时登录窗「服务器(S)」栏为空，浅灰占位显示“请输入服务器地址”。
     输入地址后点击“确定”（或关闭窗口）即保存到 `%LOCALAPPDATA%\PDM tools\config.dat`，下次打开自动回填并
     直接用于连接；清空输入内容后关闭窗口即恢复为未保存状态（下次仍显示占位提示）。
   - 主机解析优先级：环境变量 `PDM_SFTP_HOST`（临时覆盖）> 登录窗/已保存地址 > `server_creds.bin` 中的 `Host`。
     三处都没有地址时程序不会自动连接、也不弹错，等待输入后点击“确定”再连接；仍为空时提示“请输入服务器地址”。
   - 凭据沿用原版 `server_creds.bin`（AES-256-CBC 格式，放在 exe 同目录；也兼容 DPAPI 加密的内容），
     内含 `Username`/`Password`，可选 `Host`/`Port`；默认密钥与原版一致，可在编译期用 `PDM_CREDS_SECRET` 覆盖；
     远程目录默认 `/data/PDMtools`。
   - `server_creds.bin` **不提交到仓库**（`.gitignore` 已忽略），也**不包含**在 MSI、便携 zip 与 Release 资产中，
     需自行放到程序同目录（升级时安装目录内已有文件会保留）。
   - 环境变量 `PDM_SFTP_USER` / `PDM_SFTP_PASS` / `PDM_SFTP_HOST` / `PDM_SFTP_PORT` 可临时覆盖凭据与地址。
3. **原有数据直接复用**：`%LOCALAPPDATA%\PDM tools\` 下的 `config.dat`、`catia_export_path.txt`，
   以及远端的 `users.json`、`setting.dat`，格式与原版一致；旧目录的文件会在启动时自动迁移。
4. **9 个按钮的实机验证**：CATIA 启动并打开 Part / Product 文档后，依次验证创建装配体、属性初始化、
   添加属性、更新属性、属性导出、属性导入、合规性检查、申请表生成。合规性检查/申请表生成仅依赖
   `output.xlsx`，已由自动化测试覆盖；其余需要 CATIA 的功能需在本机验证。

## 4. 与原 C# 版的兼容与取舍

- **ProgID / CLSID / 方法名** 与原 7 个 COM 组件完全一致（`CatiaInterop.CatiaPartToProduct` 等）。
- **源文件冲突**（原仓库合并冲突标记）统一采用「更新部分代码，增加新功能#源码」一侧：
  - 总成：子项-虚拟件="否"、生产目的="主制造"、BOM类型="自制"；
  - 属性导出「料品形态」列下拉列表：`自制件,外购件,外协件,标准件`；
  - 物料申请单 `application.xlsx` 表头为 17 列（含「料品形态」，位于「产品料号」之后）。
- **logic 细节按原版还原**：合规性检查的报错顺序、末尾分号、分组去重与 `\r\n` 分隔，缺失表头抛
  `检查出错: 缺少必要表头：...`，`application.xlsx` 的 Y 码原料追加规则（`^[A-Za-z]\d{3}-$`）等。
- **登录与版本校验**：登录窗初始化时通过一次 SFTP 连接读取 `users.json`、`setting.dat`（不再读取
  `update/ver.dat`）；服务器地址首次为空并显示占位提示，输入后保存到 `config.dat` 供下次直接回填引用；
  「记住密码」只回填账号密码，**不再自动登录**，需手动点击“确定”。
  点击“确定”后先用已加载的用户列表做本地凭据校验；校验通过才在后台检查 GitHub 最新版本：请求网页版
  `https://github.com/BeginnerWu/PDM.Tools.Rust/releases/latest`（302 跳转，从其 `Location` 解析标签，不依赖
  `api.github.com`，避免匿名 API 限流及部分网络下 API 被重定向导致 404；HTTPS 显式使用系统 native-tls 连接器；
  连接超时 5s / 总超时 10s，期间标题显示“正在检测版本更新…”并禁用登录按钮）。若最新 Release 版本
  （`tag_name` 去掉前缀 `v`）高于当前程序版本（`APP_VERSION`），弹窗询问是否立即更新：用户确认后启动
  `PDMUpdateManager.exe <主程序路径>` 并退出主程序；选择暂不更新、无更新或检查失败/超时（失败仅写入
  `PDM_TRACE` 日志，不弹错误框）均继续正常登录。
- **升级程序**：支持 `PDMUpdateManager.exe <InstallerPath> <MainExePath>`（两参数）；
  `PDMUpdateManager.exe <MainExePath>`（单参数，主程序调用）；或无参数（手动双击，自动从注册表/同目录推断主程序路径）：
  先在 `update_temp\*.msi` 查找缓存安装包，没有则通过网页版 releases/latest 解析最新标签并按发布约定
  `PDM-tools-<version>-win-x64.msi` 直链流式下载到 `update_temp`（目录不可写时回退 `%LOCALAPPDATA%\PDM tools\update_temp`；
  显示进度，先写 `.part` 并校验长度后重命名），再关闭主程序并用
  `msiexec /i ... /quiet /norestart TARGETDIR=... INSTALLFOLDER=... /L*V ...`（`runas` 提权）安装；
  目标目录优先取注册表 `InstallPath`，便携版未注册时回退到主程序所在目录；失败后用 `/passive` 重试（同样传
  `TARGETDIR` 与 `INSTALLFOLDER`）；错误码 1607/1603/1602 提示；安装成功清理安装包与 `update_temp` 并重启主程序。
  安装日志超过 20000 字符时消息框只显示前 20000 字符（完整日志仍写入 `msi_install.log` 与 `updater_error.log`），
  安装过程在后台线程执行，进度条不冻结。
- **VersionPublisher**：在原有参数之外新增 `-msi <路径>`：指定后先上传安装包到
  `{dir}/update/<文件名>`（10 分钟超时，适配较大安装包），成功后再上传 `ver.dat`，内容为
  `{version}\n<安装包文件名>`；未指定 `-msi` 时行为与原版一致（只写 `ver.dat`，第二行固定 `PDM tools.msi`）。
  未通过 `-user/-pass` 指定凭据时自动读取环境变量 `PDM_SFTP_*` 或同目录 `server_creds.bin`；
  服务器地址取 `-host` / 环境变量 `PDM_SFTP_HOST` / `server_creds.bin` 中的 `Host`，不再内置默认地址，
  缺少地址或凭据时退出码为 1，`-port` 非法时保持 22。
- **版本上传日志**：仅在使用 `--version-file-upload` 模式时写入 exe 目录下的 `version_upload.log`，普通启动不写任何日志文件；日志中的 SFTP 密码会打码为 `******`。

## 5. 指标实测与说明

| 指标 | 结果 |
| --- | --- |
| 单元测试 | 42 项全部通过（core 27、pdm-tools 4、automation 2、pdm-com 4、pdm-win 2、version-publisher 3） |
| COM 冒烟测试 | 7 个类全部可创建；异常描述/未知成员/空参数校验正确；COM 内完成合规性检查与申请表生成，结果与单元测试一致 |
| 发布构建 | `cargo build --release --workspace` 成功，无编译警告 |
| 内存占用 | 主程序登录界面实测工作集 2.58 MB、私有内存 0.52 MB（原 .NET WinForms 版本通常在数十 MB 量级）；升级程序界面同为 2.58 MB / 0.52 MB |
| 启动速度 | 从创建进程到主窗口出现约 0.1–0.3 秒（外部轮询测量，3 次：301/106/120 ms） |
| 代码量 | **未达成「降低至少 30%」**：原 C# 基线 5974 行，Rust 总计 8004 行（含测试 445 行、示例 164 行，其余 7395 行）；若只比较业务层（排除为替代 .NET/WinForms/COM 运行时而手写的 `pdm-win` 599 行、`pdm-automation` 469 行、COM 服务端基础设施 477 行），Rust 约 5686 行 vs C# 5974 行，约减少 5%。差距来自所选「原生 Win32 + windows-rs」方案需要手写界面与 COM 互操作基础设施。 |

## 6. 已知限制 / 后续建议

- CATIA / Excel 自动化相关按钮（创建装配体、属性初始化、添加属性、更新属性、属性导出、属性导入）
  需在本机真实 CATIA/Excel 环境中验证。GitHub Actions 工作流已在仓库实跑通过并生成 Release
  （MSI 已通过 WiX ICE 校验及 `msiexec /a` 解包校验）；客户端从公开仓库自动检查更新/下载/安装建议在本机
  安装旧版后再做一次真实联网验证（解析、版本比较与下载校验已有单元测试覆盖）。
- 客户端从 GitHub 检查更新要求仓库为**公开仓库**（当前发布仓库 `BeginnerWu/PDM.Tools.Rust`）；若为私有仓库，
  `/releases/latest` 会跳转到登录页、无法解析标签，程序会静默跳过更新检查（仅写入 `PDM_TRACE` 日志）。
- 仓库源码、Actions 构建产物、MSI 与便携 zip 均**不包含 `server_creds.bin`**（已由 `.gitignore` 忽略）；
  程序运行所需凭据需自行放在可执行文件同目录。
- 若「代码量降低 30%」是硬指标，需要改用更高层的界面库或允许压缩非业务代码（如移除示例/测试、
  采用更简洁的 UI 框架）；当前实现优先保证功能等价与原生运行时的性能/体积收益。

## 7. 许可

**Copyright (c) 2026 BeginnerWu. All rights reserved.**

本仓库仅供作者个人自用，源码公开仅用于本人跨设备查看与备份，**未授予任何人使用许可**。除 GitHub 平台内浏览及按平台功能创建 Fork 外，任何人不得使用、复制、修改、分发、运行、部署或商用本作品的任何部分。详见仓库根目录 [LICENSE](../LICENSE)。

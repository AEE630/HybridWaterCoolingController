# Hybrid Water Cooling Controller · 澄流

一套基于 RP2040 的水冷控制器和 Windows 上位机。控制器采集温度、流量、电流和转速，管理两路水泵及风扇。澄流通过 USB 串口读取设备状态，提供实时曲线、控制参数、标定和固件维护。

[正式版下载](https://github.com/AEE630/HybridWaterCoolingController/releases/latest) · [全部版本](https://github.com/AEE630/HybridWaterCoolingController/releases) · [隐私政策](#隐私政策) · [第三方声明](THIRD-PARTY-NOTICES.txt) · [反馈问题](https://github.com/AEE630/HybridWaterCoolingController/issues)

> **新板默认构建禁止驱动负载。** 标记为 `provisional` 的镜像用于通信、遥测和面板验证，泵和风扇保持关闭。启用输出的固件可能在首次上电或运行中断后自主试转。先确认接线、负载和水路，再给设备通电。需要持续散热的系统请先安排备用冷却。

## 从哪里开始

| 使用场景 | 需要的文件 |
| --- | --- |
| 已有控制器，使用 Windows 监控与调节 | 从 Releases 下载澄流 x64 安装包 |
| 首次刷写或手动恢复控制器 | 选择与 PCB、面板和输出许可完全匹配的 UF2 |
| 需要读取 PC 的 CPU、GPU 传感器 | 安装可选的 LHM 侧车，或从源码自行构建 |
| 修改、重建或核对某个版本 | 取得实际下载链接对应标签的源码和同批次的 `ThirdPartySources.zip` |

若尚无正式 Release，可先按下方构建说明验证源码。硬件目录仅作预留，后续补充 PCB 与接线资料。

## 选择固件

以实际 PCB、面板装配和输出许可为准。同一版本可能包含多个互不通用的 UF2 镜像。下载时查看发布说明中的设备表，找不到完全匹配的变体时请勿刷写。

| 硬件 | 变体与编号 | PlatformIO 环境 | 用途 |
| --- | --- | --- | --- |
| V2 | `panel` · 1 | `rp2040_v2` | 屏幕和 EC11 旋钮 |
| V2 | `headless` · 2 | `rp2040_v2_headless` | 无面板 |
| V2 | `display-only` · 3 | `rp2040_v2_display_only` | 仅显示 |
| V2 | `panel-dma` · 4 | `rp2040_v2_panel_dma` | DMA 显示实验版 |
| 旧板适配 | `v1backport` · 5 | `rp2040_v1backport` | 无面板，使用 v2 协议，允许实际输出 |
| 旧板适配 | `v1backport-usb-recovery` · 6 | `rp2040_v1backport_usb_recovery` | USB 恢复实验版 |
| 旧板原版 | 无在线通道 | `rp2040_bypass` | 原有串口协议与维护工具 |

**旧板适配版（无面板）** 使用 `confirmed-v1backport` 通道，适用于 MCP3204 和地址为 `0x40` 的 INA219 旧板小改版，默认使用 GP24 检测 USB 供电。首次给空白板上电会自动初始化并试转双泵和风扇。请先核实引脚、水路、独立供电和 USB 检测电路。新板无面板版（变体 2）使用不同的硬件配置，不能混刷。旧板原版和未登记变体 0 需要通过物理 BOOTSEL 迁移。

V2 使用四颗 DS18B20 测温，支持板端自动控制、手动控制、过流保护和停机状态保存。旧板原版使用不同的协议和控制方式。PCB 和硬件资料待补充，当前引脚与板级选项见 [V2 板型](firmware/rp2040-v2/include/boards/pico_v2.h)、[旧板适配](firmware/rp2040-v1backport/include/boards/pico_v1backport.h) 和 [旧板原版](firmware/rp2040-bypass/include/pins.h)。

## 安装与首次连接

1. 在 Releases 下载 `Clearflow_<版本>_x64-setup.exe`，在 Windows x64 安装，并确保 WebView2 可用。程序目录需允许写入配置和日志。
2. 若设备需要首次刷写，先停机并确认负载安全。按住 BOOTSEL 连接 USB，将匹配的 UF2 复制到对应 RP2040 的启动盘，等待设备重启。早于 0.2.1、无法报告变体的固件及变体切换需手动刷写。
3. 打开澄流，连接对应串口，先核对只读遥测、设备身份、固件版本、变体和输出许可。检查传感器和保护状态之后再启动控制。更新、断电或重连后重新核对运行状态。
4. 需要 PC 硬件监测时，安装 .NET 8，将完整的 `sidecar-lhm/` 发布目录放在主程序旁，从数据页启动并按 Windows 提示授权。主程序安装包不包含侧车、.NET 运行时或 PawnIO 驱动。硬件访问可能需要管理员权限和兼容驱动。缺少传感器读数时，先检查设备与驱动支持，勿关闭系统安全保护。

连接使用 v2 协议的控制器后，即使只读，也可以在「数据」页查看 CPU 和 GPU 的功率、温度曲线。未绑定的项目自动显示唯一可确定的有效测点。若有多个候选，可在「设置 → 前馈与包络 → 主机双热源调速」中指定测点。已绑定的测点离线时，曲线会中断。自动显示的读数不会写入配置或参与调速。

澄流 0.1.3 沿用已发布的 0.2.2 固件。以下启停变化仅适用于本次源码中的开发版固件，更新澄流不会改变板端启停行为。

开发版新板和旧板适配固件按泵 A → 风扇 → 泵 B 启动，相邻两路至少间隔 2 秒。人工全停和关机联动会逐步降低占空比，满档降至零约需 2 秒。建议先更新澄流，旧版可能在缓停完成前提示请求超时。请保持独立供电，等板端确认全停、三路输出关闭后再断电。手动关闭单路开关和保护关断仍立即执行。

## 在线更新

在「设置 → 设备维护 → 软件与固件更新」分别检查上位机、固件和可选的 LHM 侧车。检查不会自动安装。首次从便携版或旧更新渠道迁移时，请手动安装 GitHub 发布的 Windows 安装包。

- 正式版只从本仓库的 GitHub Releases 获取签名索引。上位机、侧车与固件独立升版，固件按输出许可和变体隔离。试用版不自动推送。
- 更新应用前结束测试、保存设置并断开串口。更新固件前确认全停，保持供电和 USB 连接。重连后核对版本、身份及停机状态，再手动恢复冷却。
- 若网络不可用，请稍后重试或通过上方版本链接下载。签名、摘要或设备配置不匹配时请停止操作。不要通过更改文件名跨变体刷写。

### LHM 侧车安装与恢复

1. 先安装 .NET 8 x64 运行时。结束控制和测试、断开串口并退出侧车。在「软件与固件更新」中找到「LHM 硬件监测侧车」，检查并确认安装。没有这个入口的旧版澄流可手动安装。未发布该通道时可从下方源码构建。
2. 手动安装时从发布说明下载 `Clearflow-LHM_<版本>_win-x64.zip`，按该附件所属标签核实签名及摘要。先备份并移走原目录，再把 ZIP 内完整的 `sidecar-lhm/` 放到 `bypass-gui.exe` 旁。不要混合新旧 DLL。自建目录和通过 `BYPASS_SIDECAR_EXE` 指定的路径请自行维护。
3. 在线安装会检查签名、版本、平台和文件摘要，保留原目录在主程序旁的 `sidecar-backup-*/sidecar-lhm/` 下。更新不会启动侧车或安装驱动。需要恢复时，关闭程序，保留失败目录，将本次备份的完整目录移回原位再核对。确认运行正常后可自行删除旧备份。
4. 从「数据」页手动启动侧车。仅信任由本人或管理员维护的程序目录，确认文件来源后再同意提权。需要驱动的传感器请参阅 [PawnIO](https://pawnio.eu/)，无需关闭平台安全设置。

侧车的 `sidecar` 通道独立保留原批次链接。该批次的 `ThirdPartySources.zip` 包含四个 MPL 库与 PawnIO.Modules 的对应源码、`sidecar/BUILD.txt` 和重建验证脚本。侧车中内嵌的 PawnIO 模块适用 LGPL 2.1 或更新版本，许可见 [LGPL-2.1](licenses/LGPL-2.1.txt)。

## 卸载与恢复

先安排好冷却，确认控制器状态，关闭开机启动和自动连接，退出澄流及监测侧车。安装版可从 Windows「设置 → 应用 → 已安装的应用」卸载 Clearflow。便携版和单独部署的侧车在退出后删除对应目录。需要保留设置、标定记录或恢复镜像时请提前备份。卸载应用不会擦除板端配置，也不会卸载其他程序共享的 WebView2 和 .NET 运行时。

## 隐私政策

澄流的监控、控制和标定在本机及连接的控制器上运行，无需账户。程序没有向维护者自动提交遥测、日志或崩溃报告的功能。

| 功能 | 数据、用途与保存位置 |
| --- | --- |
| 连接与控制 | 通过 USB 交换设备标识、固件版本、传感器数据、控制目标和保护状态。设备按固件设置保存配置及停机记录。 |
| 可选硬件监测 | 侧车为读取传感器可能请求提权。常规采样读取 CPU、GPU 及可用传感器标识、温度和功耗，经本机命名管道传给澄流。单独运行侧车的硬件诊断命令还可能枚举主板、内存、网络和磁盘等设备。 |
| 偏好和启动 | 程序目录下的 `config.json` 保存预设、标定等设置，界面也使用 WebView2 的本地存储。启动设置位于应用本地数据目录的 `startup.json`。启用开机启动时写入当前用户注册表的 Run 项。 |
| 日志与诊断 | `logs/` 中的事件日志按大小轮换，最多 5 份，每份上限 10 MiB。会话结束或退出时可在 `diagnostics/` 生成含摘要、事件和最多 400 条近期通信帧的诊断包，成功导出后保留最近 10 份。 |
| 自动标定与恢复 | 标定实验数据保存在 `artifacts/bench/rp2040-v2/` 下。下载并验证的固件在应用本地数据目录的 `firmware/` 留作手动恢复。 |

配置、日志、诊断和标定的默认根目录为程序目录，可由 `BYPASS_AUTO_CONFIG_DIR` 或 `BYPASS_FEED_CONFIG_DIR` 改变。正式版应用本地数据目录通常为 `%LOCALAPPDATA%\com.bypass.host.production`。退出程序后可按需删除这些文件及该应用的 WebView2 数据，删除前请确认已备份所需预设。除上述轮换策略外，保留的本地文件可由用户自行清理。清理 PC 文件不会清除设备上的数据。

主动检查或安装更新时，程序向 GitHub 及其附件服务请求版本索引、对应通道的清单和下载文件。网络服务会接收 IP 地址、请求路径和请求头等信息，路径可能反映软件或侧车版本、固件变体及输出配置。更新请求无需发送设备序列号、温度记录或诊断包。无需联网更新时可跳过此功能。安装程序在缺少 WebView2 时可能从微软下载安装引导程序，运行时还受系统与微软的服务设置影响。参见 [GitHub 隐私声明](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement) 和 [Microsoft 隐私声明](https://privacy.microsoft.com/privacystatement)。

公开 Issue 对所有人可见。分享诊断材料前请检查原始通信帧、硬件标识、用户名、路径与时间记录。隐私问题可通过项目主页联系维护者，请勿在公开反馈中粘贴未经处理的日志。

## 源码与构建

| 路径 | 内容 |
| --- | --- |
| [firmware](firmware/) | 三个独立 PlatformIO 工程及原生测试 |
| [software/host-bypass-rev2](software/host-bypass-rev2/) | Rust workspace、Tauri 界面、串口控制、前馈和 LHM 侧车 |
| [tests/fixtures](tests/fixtures/) | 控制曲线和 USB CDC v2.0 编解码共用测试向量 |
| [tools](tools/) | 构建、签名、固件检查和跨组件验证 |
| [hardware](hardware/) | 预留 PCB 和硬件资料目录 |

推荐使用 Windows x64、PowerShell 7、Visual Studio C++ Build Tools 和 Windows SDK、Rust MSVC、Node.js 24、.NET 8 SDK、Python 3.11 或更新版本、PlatformIO 和 GCC。首次构建需联网恢复依赖。请在项目根目录执行。固件使用 [PlatformIO Raspberry Pi 1.20.0 的 Arduino-Pico 适配平台](https://github.com/maxgerhardt/platform-raspberrypi/tree/5d4561a05e3b212660ac6fdd3fbfb328d1988aa1)。新环境先用下方命令安装该平台。

```powershell
pio pkg install --global --platform 'https://github.com/maxgerhardt/platform-raspberrypi.git#5d4561a05e3b212660ac6fdd3fbfb328d1988aa1'

# 按上表选择工程和环境
pio run -d firmware/rp2040-v2 -e rp2040_v2

# 构建上位机及可选侧车
Push-Location software/host-bypass-rev2
cargo build --locked --release -p bypass-gui
dotnet restore sidecar-lhm/sidecar-lhm.csproj --locked-mode
dotnet publish sidecar-lhm/sidecar-lhm.csproj -c Release -r win-x64 --self-contained false -o target/release/sidecar-lhm
Pop-Location

# 运行上位机、固件、模拟器和串口联调测试
pwsh -NoProfile -File tools/verify.ps1 -FirmwareBuilds
```

固件位于对应工程的 `.pio/build/<环境名>/firmware.uf2`，上位机位于 `software/host-bypass-rev2/target/release/bypass-gui.exe`。模拟测试无法代替实板电气、时序和负载验证。额外测试签名发布流程时安装 Minisign 并加上 `-OtaRelease`。自行编译的便携版默认不包含正式更新公钥，正式安装包在构建时注入公钥。

## 许可与反馈

Copyright (c) Clearflow contributors

本项目按许可证提供，不附带适销性或特定用途适用性的保证。第三方组件的许可和版权见 [第三方声明](THIRD-PARTY-NOTICES.txt)、[许可证全文](licenses/) 和 [依赖清单](licenses/dependencies.json)。从发布说明可进入对应的源码标签及第三方源码附件。修改后可从源码重建 Windows 便携版，或使用匹配的 UF2 和物理 BOOTSEL 安装固件，无需官方签名密钥。

### Code signing policy

上位机和侧车更新使用项目自己的签名。Windows 安装包和侧车尚未使用 Authenticode 发布者证书，系统可能显示未知发布者。项目维护者 [AEE630](https://github.com/AEE630) 负责审核公开源码和批准发布。发布批次的 `SHA256SUMS.txt` 可用于核对文件完整性，签名验证还需使用可信来源提供的公钥。

项目自有代码使用 [GNU AGPL v3.0](LICENSE)。依赖项及其资源保留各自的许可证和署名。上位机使用 Tauri 和 Rust 生态组件，硬件监测使用 LibreHardwareMonitorLib，固件使用 Arduino-Pico 和 PlatformIO。

提交问题时请附上板型、固件变体、软件版本及复现步骤。公开日志前请移除设备序列号、用户名和本地路径。

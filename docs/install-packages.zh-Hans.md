# 安装 K3

## 硬件自动适配

在线安装和升级时检测显卡、驱动与显存，再安装兼容的 PyTorch；启动程序时无需等待下载。
750 Ti 等 Maxwell/Pascal/Volta 显卡使用 CUDA 12.6，Blackwell 使用 CUDA 12.8，
Apple Silicon 使用 MPS；AMD/Intel 或不兼容的显卡、驱动使用 CPU。
安装后执行卷积与 CUDA FFT 验证，验证失败则安装 CPU 版本；下载失败会停止安装。

首次打开 GUI 时，旧显卡或显存不足 6 GiB 推荐 Fast，较新显卡 6–8 GiB 推荐 Balanced，
8 GiB 以上推荐 Quality；已有设置与手动选择优先。750 Ti 默认 MDX 分段为 128，
关闭 autocast。所有分离档位默认将和声混回伴奏。离线包仍默认使用 CPU。
依赖下载保存在安装目录旁的 `.k3-download-cache`，升级可复用；安装后可删除缓存。
更换显卡后运行升级以重新适配。详见 [英文硬件选择说明](install-packages.md#hardware-selection)。

### 选择分离设备

GUI 的分离页面和设置提供“自动（优先 GPU）”“仅 CPU”和“仅 GPU”，并保存选择。
CPU 模式关闭 GPU 推理；GPU 模式会验证 CUDA/MPS 算子，不可用时报错，不会悄悄回退 CPU。
更改对后续任务生效，当前任务继续使用原设备；音频解码和文件写入仍由 CPU 完成。
CLI 使用 `k3 separate --project PATH --device cpu`，Bash 使用 `separate.sh --device gpu`，
PowerShell 使用 `separate.ps1 -Device cpu`。还可使用 `K3_DEVICE` 环境变量，或在
`config.json` 的 `separation` 中设置 `"device": "cpu"`。切换不会下载依赖，GPU 依赖需预先安装。
仅 GPU 模式要求 MDX 分段不同于模型原生分段，内置模型使用 128；原生 ONNX CPU 推理会被拒绝。

## 在线安装（默认方式）

Linux/macOS 使用发行版中的 `install.sh`，Windows 使用 `install.ps1`。
安装器分别下载当前平台的 CLI、GUI（平台提供时）及分离启动器，再准备独立 Python、
适配硬件的分离依赖、FFmpeg 和 Fast / Balanced / Quality 模型，无需预先安装 Rust、Python 或 uv。
程序文件与模型分开下载，不需要先下载大型完整 ZIP。

| 平台 | 程序与分离支持 |
| --- | --- |
| Linux x86_64 / ARM64 | GUI、CLI/TUI、CPU/CUDA 分离环境（CUDA 限 x86_64）；glibc ≥ 2.39 |
| Windows x64 | GUI、CLI/TUI、CPU/CUDA 分离环境；Windows 10/11 |
| Windows ARM64 | 原生 CLI/TUI；Windows 11；目前无 GUI 和完整分离依赖 |
| macOS Apple Silicon | CLI/TUI、CPU/MPS 分离环境；macOS ≥ 14；目前无 GUI |
| macOS Intel | 原生 CLI/TUI；macOS ≥ 14；目前无 GUI 和完整分离依赖 |

`coanor/k3` 已公开，安装器默认从该仓库读取发行版，无需额外配置公开二进制仓库。
当前正式版为 [v0.1.9](https://github.com/coanor/k3/releases/tag/v0.1.9)，使用下面对应系统的
一行命令即可开始选盘和安装，无需登录 GitHub 或手动下载平台组件。下面的入口明确选择正式版
`v0.1.9`。脚本从终端读取选盘和确认输入，Windows 启动脚本自动校验安装入口的 SHA-256
并处理 UTF-8 编码。Bash 脚本内部已有 `pipefail`，但不能改变外层 `curl | bash` 的退出状态；
若需自动化捕获 curl 下载失败，请在运行前执行 `set -o pipefail`。安装器仍校验程序、工具、支持文件和模型；
手动校验入口脚本的可选步骤见 [发行版安装说明](https://github.com/coanor/k3/releases/tag/v0.1.9)。

Linux/macOS：

```bash
curl -fsSL https://github.com/coanor/k3/releases/download/v0.1.9/install.sh | bash -s -- --version v0.1.9
```

Windows PowerShell：

```powershell
irm -ErrorAction Stop https://github.com/coanor/k3/releases/download/v0.1.9/get.ps1 | iex
```

公开发行版使用 Release 文件下载地址，不查询 GitHub API，因此不消耗匿名 API 请求额度。
下载仍检查 SHA-256、程序大小及版本。私有发行仓库可在进程环境中设置具有仓库读取权限的
`GITHUB_TOKEN`；只有公开下载地址返回 `404` 时才回退到认证 API，令牌不会发送给公开下载地址或 CDN。
认证 API 仍受 [GitHub API 限制](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api)
约束；勿在命令参数或公开文件中写入令牌。
三个默认模型从 `TRvlvr/model_repo` 的 GitHub Release 下载；默认安装无需连接 Hugging Face。
Quality 模型仍校验原来的固定 SHA-256，权重未变。额外的 Kim Vocal 2 模型仍来自 Hugging Face。
脚本默认安装最新正式发行版；安装已有预发行版 `v0.1.0` 时需用 `--version v0.1.0` / `-Version v0.1.0` 明确指定版本。
在线安装适用于包含在线组件的发行版；仅含完整离线包的旧发行版不能用于在线安装。

需要指定安装目录或版本时，先下载并校验入口脚本，再传入参数：

Linux/macOS：

```bash
# Linux 使用 sha256sum；macOS 使用 shasum -a 256
sha256sum --check install.sh.sha256
bash install.sh --repo coanor/k3 --version v0.1.9
# 可直接指定挂载盘上的目录，仍然会要求确认
bash install.sh --repo coanor/k3 --version v0.1.9 --prefix /mnt/data/K3
```

Windows PowerShell：

```powershell
# 将输出与 install.ps1.sha256 中的摘要比较
Get-FileHash .\install.ps1 -Algorithm SHA256
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Repo coanor/k3 -Version v0.1.9
# 可直接指定磁盘，仍然会要求确认
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Repo coanor/k3 -Version v0.1.9 -InstallDir 'D:\Apps\K3'
```

Windows 会列出磁盘及剩余空间，先选择磁盘，再填写安装目录。Linux/macOS 会列出挂载点，
让你输入相应磁盘上的路径。完整安装目前估计下载约 1–5 GiB、安装后约 2–10 GiB，
完整 CPU/MPS 安装预留 12 GiB；CUDA 依赖下载前会检查至少 24 GiB，用于运行库、缓存和临时文件。
CLI 精简安装预留 512 MiB。保留的依赖缓存还需额外空间。
确认默认是“否”；拒绝时不会下载组件。`--yes` / `-Yes` 只用于自动化，并且必须同时明确指定安装目录。

模型、独立 Python、下载缓存及临时文件均写在所选磁盘；完成或失败后清理安装器临时目录。
每个程序均校验平台清单中的大小与 SHA-256；uv 固定为 0.12.13 并使用脚本内置摘要。
完整安装检查 CLI 启动、worker 健康、FFmpeg/模型文件摘要，并禁止联网加载全部默认模型。
只有检查成功才启用最终目录；首次安装拒绝已有非空目录，避免覆盖用户文件。
在线安装目录中的 `update.sh` / `update.ps1` 可校验并更新全部平台组件；
`uninstall.sh` / `uninstall.ps1` 仅删除清单中未修改的文件，保留个人数据。
包括 v0.1.1 在内的旧版在线安装，可以先关闭 K3，再用一行命令升级到最新正式版：

```bash
curl --proto '=https' --proto-redir '=https' -fsSL https://github.com/coanor/k3/releases/latest/download/upgrade.sh | bash
```

```powershell
irm -ErrorAction Stop https://github.com/coanor/k3/releases/latest/download/upgrade.ps1 | iex
```

安装和升级入口会先查找已有在线安装：一个匹配目录会自动选中，多个目录会列出供选择，
没有找到时才需要选盘并手动输入原目录。确认升级即可。独立升级入口会校验安装器的 SHA-256，并明确选择升级模式；
安装器和支持文件固定为启动脚本所属的发行版。三种语言的用户手册也包含这些命令。
升级自动校验并复用原安装目录中的模型权重，摘要符合新版要求的模型不会重复下载；
只下载缺失或摘要变化的模型。小型模型配置与元数据按新版依赖重新准备。
`--model-cache` / `-ModelCache` 可显式选择其他缓存目录，仍会校验新版要求的摘要。

在线安装成功后会保存每份安装独立的用户位置记录：Windows 使用
`HKCU\Software\K3\OnlineInstallations\<installation-id>` 下的 `InstallDir`；Linux 使用
`${XDG_STATE_HOME:-~/.local/state}/k3/online-installations`；macOS 使用
`~/Library/Application Support/K3/online-installations`。卸载只移除对应记录。
查找会忽略失效目录和目录链接、合并重复结果，还检查默认目录、当前目录、PATH 和 K3 应用快捷方式，
不会执行旧程序或扫描整块磁盘。没有这些线索的旧版自定义目录仍需手动选择一次。
显式传入 `--prefix` / `-InstallDir` 时跳过自动查找；选中已有在线安装后会进入升级确认。

运行前先保存录音并关闭 K3，默认要求确认。旧版安装使用新版安装入口的
`--update --prefix` / `-Update -InstallDir`，升级后保留完整旧目录备份。
GUI 的 About 与 TUI 顶部会提示最新正式发行版，GUI 可手动检查。
Linux 和 Windows 在线安装版可在“关于”中选择“准备升级”。运行环境和维护脚本兼容且模型与 FFmpeg 校验通过时，只下载新程序和校验文件。确认“升级并重启”后，K3 会保留现有运行环境和模型。缺少兼容性信息或运行环境有变化时，K3 会提示需要完整更新。更换显卡后请使用完整更新脚本。
完整用法见[英文维护说明](install-packages.md#update-or-uninstall-an-online-installation)。

安装后在所选目录运行 `k3` / `k3.exe`，GUI 平台运行 `k3-gui` / `k3-gui.exe`。
安装器不修改全局 PATH。Windows x64 会添加开始菜单入口，Linux 会添加用户应用菜单入口；
交互安装会询问是否创建桌面快捷方式，默认不创建。自动化安装使用 `--desktop-shortcut` /
`-DesktopShortcut` 显式创建，使用 `--no-desktop-shortcut` / `-NoDesktopShortcut` 可跳过询问。将歌曲工程、媒体库与录音保存到安装目录之外；
卸载时仅删除确认属于 K3 的安装目录，保留个人数据目录。

Linux 还需要系统图形/音频库。Ubuntu 24.04 示例：

```bash
sudo apt install libasound2t64 libfontconfig1 libxkbcommon-x11-0 libegl1 libgl1-mesa-dri
```

在使用 PipeWire 的桌面上试用 Linux 双向录音时，需另行准备音频适配包。
`pipewire-jack` 提供 JACK 录音接口，`pipewire-alsa` 将 ALSA 播放接入 PipeWire。
仅用 ALSA 时可跳过这两个包。Arch Linux 和 Ubuntu 24.04 的安装命令与输入设备检查方法见
[Linux 音频设置](user-manual.zh-Hans.md#linux-audio)。

无 X11 键盘库时安装器会提示；Wayland 和 CLI 可继续使用。播放/录音需要可用的音频设备，
GUI 需要图形会话。M1/M2/M3/M4 及后续 ARM64 Apple Silicon 共用 macOS ARM64 程序。

### 本地准备与验证在线发行

```bash
make dist
# dist/online/support：安装入口、Windows 短启动脚本、支持 ZIP 与校验文件
# dist/online/platform：本机独立原生程序、清单与校验文件
bash install.sh --source-dir "$PWD/dist/online" --prefix /mnt/data/K3-check --yes
```

Windows 原生构建后的本地验证使用 `-SourceDir` 指向同样的发行目录。
`--model-cache` / `-ModelCache` 可复用现有模型，仍会校验固定模型摘要及完整性。
`--source-dir` / `-SourceDir` 仅替换 K3 发行文件来源；uv、Python 和第三方依赖仍从官方源准备。
共享支持文件仅包含安装逻辑、worker 源码、许可证和三种语言的用户指南及安装、离线包说明，不包含 Python 环境或模型。

GitHub `Build distributions` 默认生成这六种平台的在线组件，并在原生 runner 上运行安装验证；
Release 附加安装入口、Windows 短启动脚本、共享支持文件、独立原生程序、平台清单及 SHA-256。
需要额外完整离线归档和系统安装器时，在手动构建中勾选 `offline_bundle`。

## 可选的完整离线系统安装包

安装包复用同平台便携包中的程序、Python、FFmpeg 和模型，不需要额外安装 Rust 或 Python。
下载与你的系统和架构相符的安装包及 `.sha256` 文件，校验后安装。
GitHub Actions 的 Artifacts 按原文件名列出安装包和校验文件，分别点击下载即可；
Windows 安装包下载后直接运行 `.exe`，无需解压。便携 ZIP 解压一次即可使用。

| 平台 | 安装包 | 内容与要求 |
| --- | --- | --- |
| Windows x86_64 | `k3-版本-windows-x86_64-setup.exe` | Windows 10/11；GUI、CLI 和完整离线分离环境 |
| Windows ARM64 | `k3-版本-windows-aarch64-cli-setup.exe` | Windows 11 ARM64；原生 CLI/TUI 精简包，不含 GUI 和离线分离环境 |
| Linux x86_64 | `k3_版本_amd64.deb` | Ubuntu 24.04 或兼容系统；GUI、CLI 和完整离线分离环境；glibc ≥ 2.39 |
| Linux ARM64 | `k3_版本_arm64.deb` | Ubuntu 24.04 ARM64 或兼容系统；GUI、CLI 和完整离线分离环境；glibc ≥ 2.39 |
| macOS Apple Silicon | `k3-版本-macos-aarch64.pkg` | macOS 14 或更高；CLI/TUI 和完整离线分离环境 |
| macOS Intel | `k3-版本-macos-x86_64-cli.pkg` | macOS 14 或更高；仅 CLI/TUI，需要另行配置分离 worker |

Windows 与 macOS 安装包目前没有代码签名，macOS 包也没有公证，系统可能要求手动确认来源。
正式分发前应使用发行者证书签名并完成 macOS 公证。

## Windows

运行 `.exe` 安装向导，完整包默认安装到当前用户的 `%LOCALAPPDATA%\Programs\K3`，
ARM64 精简包安装到 `%LOCALAPPDATA%\Programs\K3-ARM64-CLI`，无需管理员权限。
两种包使用独立安装目录和卸载记录，可共存。
x86_64 完整包在开始菜单中提供 K3 和卸载入口，可选创建桌面快捷方式；安装完成后启动 K3 GUI。
ARM64 精简包提供卸载入口，CLI/TUI 从 PowerShell 中启动。
CLI 未自动加入 PATH，可在 PowerShell 中使用完整路径：

```powershell
& "$env:LOCALAPPDATA\Programs\K3\k3.exe" --help
```

ARM64 精简包的命令路径为：

```powershell
& "$env:LOCALAPPDATA\Programs\K3-ARM64-CLI\k3.exe" --help
```

可通过 Windows 设置中的应用列表或开始菜单卸载。工程、媒体库和录音应保存在个人数据目录，
不要放在安装目录内；卸载器只删除登记的程序文件，保留用户额外创建的文件。

Windows ARM64 暂不提供完整离线包：固定的 PyTorch 2.11.0、torchvision 0.26.0、
torchaudio 2.11.0 在官方发布源中缺少与 Python 3.13 匹配的原生 Windows ARM64 wheel。
这是离线分离环境的依赖限制，原生 CLI/TUI 包不包含这些 Python 依赖。
参见 [PyTorch 发布文件](https://pypi.org/project/torch/2.11.0/#files)与
[官方 CPU wheel 索引](https://download.pytorch.org/whl/cpu/torch/)。

## Linux

按 `uname -m` 选择架构：`x86_64` 使用 `amd64.deb`，`aarch64` 使用 `arm64.deb`。
以下示例用于 x86_64。请将文件名中的 `VERSION` 换成离线包的版本号，ARM64 请使用 `arm64`。

```bash
sha256sum --check k3_VERSION_amd64.deb.sha256
sudo apt install ./k3_VERSION_amd64.deb
k3 --help
k3-gui
```

程序安装到 `/opt/k3`，命令入口位于 `/usr/bin`，桌面菜单中提供 K3 图标。
APT 自动补齐 ALSA、Fontconfig、键盘与 EGL 系统库；离线安装前需要已装好这些系统依赖。
默认模型可在只读安装目录中使用。工程输出写入你指定的个人目录。
下载额外模型时用 `--model-dir` 指定可写目录，并将默认模型复制到该目录后再使用各档位。

```bash
sudo apt remove k3
```

卸载只删除包管理器登记的文件，个人目录中的工程、配置与录音保留。

## macOS

M1、M2、M3、M4 及后续采用 ARM64 的 Apple Silicon 芯片共用 `macos-aarch64` 包，
包括 Pro、Max 和 Ultra 型号。它们不需要分别打包；要求 macOS 14 或更高。
CI 在 Apple Silicon runner 验证，不代表逐代芯片都经过实机测试。

双击对应架构的 `.pkg`，或在终端安装，将 `VERSION` 换成离线包的版本号：

```bash
sudo installer -pkg k3-VERSION-macos-aarch64.pkg -target /
/usr/local/bin/k3 --help
```

程序安装到 `/usr/local/lib/k3`，命令入口位于 `/usr/local/bin`，通过脚本执行包内真实路径，
确保分离启动器能找到同包 Python；默认模型在安装目录内。
如果 `/usr/local/bin` 不在你的 PATH 中，请使用完整路径或将其加入 PATH。
macOS 包提供 CLI/TUI；Intel 包不包含 Python、模型和分离启动器。
额外模型同样需要指定个人可写的 `--model-dir`。

macOS 的 `.pkg` 没有自动卸载入口。可用 `pkgutil --files io.github.coanor.k3` 查看登记文件，
逐项删除确认属于 K3 的文件及命令入口后，再执行 `sudo pkgutil --forget io.github.coanor.k3`。
`--forget` 只移除安装记录，不会删除文件。不要删除个人工程目录。

## 构建与检查

先在目标平台构建并验证便携包，然后执行：

```bash
python3 scripts/build-installer.py dist/k3-linux-x86_64.tar.gz
```

脚本校验输入摘要、平台、布局和程序版本。Linux 使用 `dpkg-deb`，macOS 使用系统自带
`pkgbuild`/`productbuild`；Windows 需安装 Inno Setup 6.5 或更高并将 `ISCC.exe` 加入 PATH，
或使用 `--iscc` 指定路径。产物及校验文件默认写到 `dist/installers/`。
也可用 `make installer` 从头构建当前平台的便携包与安装包。

各平台 CI 实际安装包后，以普通用户执行程序启动、worker 健康检查、禁止网络的默认模型
加载及真实短音频分离。Intel macOS 与 Windows ARM64 精简包只检查 CLI 启动。Windows 与 Linux 还验证卸载保留
安装目录中额外创建的文件。CI 只在临时 runner 安装，不修改开发者机器。

复用已有 CI 中构建成功的便携包，可避免重新编译或下载模型：

```bash
gh workflow run dist.yml --ref build-package -f installer_source_run=37103318484
```

输入必须指向本仓库的 `Build distributions` 运行，其中六个便携包构建 job 必须全部成功，
并包含全部六种平台归档。仅安装器失败的运行也可复用，因此修复安装脚本后无需重编译程序或下载模型。
CI 同时兼容旧运行的 `dist-` 外层 ZIP 和新运行的直接文件；复用后会在当前运行重新上传
可直接下载的便携包及校验文件，旧运行已经上传的文件不会改变。
复用时，便携包和安装包都会换成当前源码的三种语言的用户指南及安装、离线包说明，并移除旧开发文档。
CI 会重新压缩便携包并生成新校验文件；程序、第三方依赖和模型仍使用来源运行的版本。
新增 ARM64 支持之前仅含四种归档的运行无法用于完整安装矩阵复用。通常的手动构建和 tag 构建会同时
生成便携包与安装包，安装检查通过后才上传安装包。本文中的版本和运行 ID 仅为示例。

复用运行时，CI 使用 uv 从当前源码重新安装 Python worker，不重新构建原生程序、
其他 Python 依赖或模型。本机复用旧便携包时同样应加 `--refresh-worker`。
这样可包含安装目录只读时的修复：模型仍在系统目录，转换临时文件写入本次工程的临时目录。

Windows 中文安装器翻译取自 [Inno Setup 官方资源](https://github.com/jrsoftware/issrc/blob/6ef32198ef1f7b7b375cd4b6b90896c2a58eb4c2/Files/Languages/ChineseSimplified.isl)，
按译者项目的 MIT 许可证保留原始头部、完整文本及 `ChineseSimplified-LICENSE.txt`，随构建脚本提供，不依赖编译器预装中文语言包。

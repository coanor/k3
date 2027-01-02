# K3

[English](README.md) | **简体中文** | [繁體中文](README.zh-Hant.md)

K3 是一个本地优先的 K 歌工作区，提供 Linux/Windows 桌面 GUI 和跨平台 CLI/TUI。它可以
保存歌曲工程、导入 LRC 歌词、调用本地分轨 worker，播放 Original、Accompaniment
与可选的 Vocals 音轨，并在桌面 GUI 中录制默认麦克风、进行实时监听和搜索同步歌词。

桌面 GUI 支持手动上传和下载工程，可连接自己的 S3 兼容存储或阿里云 OSS。默认关闭，详见[用户手册](docs/user-manual.zh-Hans.md#云存储)。

<a href="https://slint.dev/"><img src="docs/MadeWithSlint-logo-whitebg.png" alt="使用 Slint 构建" width="120"></a>

## 快速安装

使用 `install.sh`（Linux/macOS）或 `install.ps1`（Windows）安装，无需预先安装 Rust、
Python 或 uv。安装器会让你选择磁盘和目录，确认后下载当前平台的程序，并在平台支持时
准备独立 Python、分离依赖及模型，最后执行启动和模型检查。完整 CPU/MPS 安装需预留 **12 GiB**
空间；CUDA 安装需 **24 GiB**，用于运行库、下载缓存及临时文件。安装目录约占
**2–10 GiB**，保留的依赖缓存还需额外空间；
Windows ARM64 和 Intel macOS 的精简 CLI 安装需预留 **512 MiB**。

**当前正式版本：[v0.1.9](https://github.com/coanor/k3/releases/tag/v0.1.9)。
请选择下面对应系统的一行在线安装命令。**

系统要求：Linux 需 glibc ≥ 2.39（如 Ubuntu 24.04），macOS 需 14 或更高，Windows x64
需 Windows 10/11，Windows ARM64 需 Windows 11。Ubuntu 24.04 安装前准备运行库：

```bash
sudo apt update && sudo apt install libasound2t64 libfontconfig1 libxkbcommon-x11-0 libegl1 libgl1-mesa-dri
```

**使用 PipeWire 的 Arch Linux** 用户如需使用[双向录音](docs/user-manual.zh-Hans.md#linux-audio)，
可在已运行 PipeWire 的桌面上安装以下两个适配包。

```bash
sudo pacman -S --needed pipewire-jack pipewire-alsa
```

### 一行安装：v0.1.9

复制对应系统的一行命令即可开始安装，无需登录 GitHub 或手动下载平台组件。
下面的命令明确选择正式版 `v0.1.9`。

Linux/macOS：

```bash
curl -fsSL https://github.com/coanor/k3/releases/download/v0.1.9/install.sh | bash -s -- --version v0.1.9
```

Windows PowerShell：

```powershell
irm -ErrorAction Stop https://github.com/coanor/k3/releases/download/v0.1.9/get.ps1 | iex
```

脚本从终端读取选盘和确认输入。Windows 启动脚本自动校验安装入口的 SHA-256 并处理 UTF-8 编码；
安装器继续校验程序、uv、支持文件与模型。Bash 脚本内部已有 `pipefail`，但它无法改变外层
`curl | bash` 的退出状态：下载失败时 curl 会报错；若需自动化捕获该失败，请在运行前执行
`set -o pipefail`。手动查看与校验入口脚本的步骤可在下面展开。

<details>
<summary>可选：下载入口脚本，核对 SHA-256 后运行</summary>

Linux/macOS：

```bash
release_url='https://github.com/coanor/k3/releases/download/v0.1.9'
curl --proto '=https' --proto-redir '=https' -fL "$release_url/install.sh" -o install.sh &&
curl --proto '=https' --proto-redir '=https' -fL "$release_url/install.sh.sha256" -o install.sh.sha256 &&
if command -v sha256sum >/dev/null; then
    sha256sum --check install.sh.sha256
else
    shasum -a 256 --check install.sh.sha256
fi &&
bash ./install.sh --version v0.1.9
```

Windows PowerShell：

```powershell
& {
    $ErrorActionPreference = 'Stop'
    $releaseUrl = 'https://github.com/coanor/k3/releases/download/v0.1.9'
    Invoke-WebRequest -UseBasicParsing "$releaseUrl/install.ps1" -OutFile .\install.ps1
    Invoke-WebRequest -UseBasicParsing "$releaseUrl/install.ps1.sha256" -OutFile .\install.ps1.sha256
    $expected = ((Get-Content .\install.ps1.sha256 -Raw).Trim() -split '\s+')[0]
    if ((Get-FileHash .\install.ps1 -Algorithm SHA256).Hash.ToLowerInvariant() -ne $expected) {
        throw 'Installer script SHA-256 verification failed'
    }
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Version v0.1.9
}
```

</details>

安装器完成后会输出启动路径；Linux 和 Windows x64 可启动 `k3-gui` / `k3-gui.exe`，
所有平台均可用 `k3 --help` / `k3.exe --help` 查看命令。安装器不自动修改系统 PATH。

### 平台支持

| 系统 | 构建组件（自动选择） | GUI | 音轨分离 |
| --- | --- | --- | --- |
| Linux x64 | `online-k3-linux-x86_64` | 支持 | 支持 |
| Linux ARM64 | `online-k3-linux-aarch64` | 支持 | 支持 |
| Windows x64 | `online-k3-windows-x86_64` | 支持 | 支持 |
| Windows ARM64 | `online-k3-windows-aarch64-cli` | 暂不支持 | 暂不提供完整分离环境 |
| macOS Apple Silicon（M1/M2/M3/M4 等） | `online-k3-macos-aarch64` | 暂不支持 | 支持 |
| macOS Intel | `online-k3-macos-x86_64-cli` | 暂不支持 | 暂不提供完整分离环境 |

<details>
<summary>可选：从 Actions 组件安装</summary>

1. 登录 GitHub，打开[v0.1.9 发行版构建](https://github.com/coanor/k3/actions/workflows/dist.yml?query=branch%3Av0.1.9)，
   在页面底部 Artifacts 下载 **`online-support`** 和上表中与你的系统对应的一组组件。
   构建产物保留 14 天；若已过期，请从 [Actions](https://github.com/coanor/k3/actions/workflows/dist.yml)
   选择较新的成功六平台构建，并从同一次构建下载两组文件。
2. 将 `online-support` 的外层 ZIP 解压到 `k3-install/support/`，平台组件的外层 ZIP 解压到
   `k3-install/platform/`。**保留全部 `.sha256` 文件；内部的 `k3-install-support.zip` 无需手动解压。**
3. 打开终端，进入包含 `k3-install` 文件夹的目录，运行对应安装命令。

Linux/macOS：

```bash
bash ./k3-install/support/install.sh --source-dir "$PWD/k3-install"
```

Windows PowerShell：

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\k3-install\support\install.ps1 -SourceDir "$PWD\k3-install"
```

这两条命令会提示选择磁盘/安装目录和确认下载。这种方式从本地组件安装 K3 程序，
Python、第三方依赖和模型仍需联网下载。选择新的空目录，安装器会拒绝覆盖非空目录。

</details>

如果匿名下载遇到 GitHub API `403` / `429` 限流，请等待额度恢复；目前安装器
支持在进程环境中设置个人 `GITHUB_TOKEN` 进行认证，勿将令牌写入命令参数或公开文件。
磁盘选择、指定目录/版本、卸载及可选离线包见[安装说明](docs/install-packages.md)，
GUI 加歌、播放和录音的操作见[简体中文用户指南](docs/user-manual.zh-Hans.md)。

## 快捷键速查

以下快捷键适用于桌面 GUI 的练唱窗口。macOS 一栏适用于从源码构建的 GUI，
官方 macOS 发行包仅提供 CLI/TUI。

| 操作 | Windows / Linux | macOS |
| --- | --- | --- |
| 聚焦工程搜索框 | `Ctrl + F` | `⌘ + F` |
| 刷新工程列表 | `Ctrl + R` | `⌘ + R` |
| 播放或暂停 | `Space` | `Space` |
| 后退或前进 5 秒 | `←` / `→` | `←` / `→` |
| 音量提高或降低 5 个百分点 | `↑` / `↓` | `↑` / `↓` |
| `1` 原唱，`2` 伴奏，`4` 录音。`3` 在显示人声轨时选择人声，隐藏时选择录音 | `1` / `2` / `3` / `4` | `1` / `2` / `3` / `4` |
| 降半音或升半音 | `,` / `.` | `,` / `.` |
| 恢复原调 | `/` | `/` |
| 查找歌词 | `L` | `L` |
| 开始或停止录音 | `R` | `R` |
| 开关麦克风耳返 | `M` | `M` |
| 放弃正在录制的内容（需确认） | `Shift + Delete` | `Shift + Fn + Delete` |
| 删除选中的录音（需确认） | `Delete` | `Fn + Delete` |
| 在网易云音乐歌曲列表中翻页 | `Page Up` / `Page Down` | `Fn + ↑` / `Fn + ↓` |
| 按下当前聚焦的按钮 | `Enter` | `Return` |
| 关闭当前面板或对话框 | `Esc` | `Esc` |

Mac 上的 `⌘` 表示 Command 键，`Fn` 组合键以 MacBook 键盘为例。
在输入框或对话框中，空格键和左右方向键由当前控件处理。

## 从源码构建

桌面界面的技术决策见 [GUI 规格](docs/gui-spec.md)，平台与性能证据见
[GUI 验收记录](docs/gui-acceptance.md)。

### 构建与测试

每个用户只需安装一次 rustup。如果当前 shell 仍使用系统的 Cargo，请先执行
`. "$HOME/.cargo/env"`。在仓库根目录执行 `rustup toolchain install`，
即可安装 `rust-toolchain.toml` 固定的 Rust 1.99.0 及对应的 Clippy 和 rustfmt。
所有 worktree 可以共用这套工具链。每个 worktree 保留独立的 `target` 目录，
避免 Cargo 误用其他分支的二进制文件。升级编译器时请更新版本并运行全部检查。

在 Linux 上构建需要 ALSA 和 Fontconfig 开发文件以及 `pkg-config`。
x86-64 和 ARM64 的 GNU/Linux 版本在录音时动态加载 `libjack.so.0`，无需安装 JACK 开发包。

压缩录音和编解码测试需要支持 FLAC 和 libopus 的 FFmpeg。K3 先查找可执行文件旁的 `runtime/bin`，再查找 `PATH`。

本地运行时，用 `make build` 构建 release 版本，避免额外生成一套 debug 产物。
如果只用 Cargo，可执行 `cargo build --release --locked --bins`。

```bash
make build
target/release/k3 --help
target/release/k3-gui
```

验证改动时，运行与 GitHub Actions 相同的检查。测试和 Clippy 默认使用 `target/debug`。

```bash
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Linux 桌面发行包同时包含 `k3` 和 `k3-gui`。`k3-gui` 使用 Slint 的
femtovg/OpenGL ES 硬件 renderer，不启用软件 renderer；无法启动桌面后端时仍可运行
`k3 tui`。

### 创建并打开工程

```bash
target/release/k3 new \
  --root ./songs/example \
  --song /path/to/song.flac \
  --lyrics /path/to/song.lrc \
  --title "Example"

target/release/k3 show --project ./songs/example
target/release/k3 tui --project ./songs/example
target/release/k3-gui
```

如果还没选过工程目录，GUI 会在系统音乐目录下自动创建 `K3` 文件夹。
如果已有工程保存在其他位置，请在**设置**中选择这些工程的父目录。GUI 与 TUI 共享各工程中的
`project.json`，但 GUI 的窗口、音量和工程根目录设置单独保存。

### 本地分轨 worker

Rust 通过小型 `StemSeparator` interface 调用 `python/separator` 下的 JSON-lines
worker。它支持质量 profile、明确的 checkpoint、SHA-256 provenance，以及由
`project.json` manifest 引用的版本化 stem 输出。安装与协议说明见
[worker README](python/separator/README.md)。

示例：

```bash
target/release/k3 separate \
  --project ./songs/example \
  --profile quality \
  --model mel-band-roformer-kim-vocal-2 \
  --worker ./.venv-separator/bin/k3-separator \
  --model-dir ~/.cache/k3/models
```

在线安装和升级会检测显卡并准备兼容的 PyTorch；首次使用按硬件推荐分离质量，已有设置优先。750 Ti 使用 CUDA 12.6 和 Fast；Blackwell 使用 CUDA 12.8。Apple Silicon 使用 MPS，AMD/Intel 显卡目前使用 CPU。依赖在安装阶段下载，详见 [硬件自动适配](docs/install-packages.zh-Hans.md#硬件自动适配)。


分离页面和设置中可选择自动、仅 CPU、仅 GPU。CPU 模式关闭 GPU 推理；GPU 模式不可用时会报错，不会回退 CPU。命令行支持 `--device auto|cpu|gpu`，PowerShell 批处理支持 `-Device cpu`，也可配置 `K3_DEVICE` 或 `separation.device`。切换设备不会下载依赖。

## 可选的离线发行包

Windows x86_64、Linux x86_64/ARM64 与 macOS Apple Silicon 的完整包包含程序、独立
Python、CPU 分离依赖、FFmpeg 和默认模型；解压后无需安装 Python 或在线下载模型。
Intel macOS 与 Windows ARM64 提供原生 CLI/TUI 精简包，不包含 GUI 和离线分离环境。
M1/M2/M3/M4 等 Apple Silicon 芯片共用 macOS ARM64 包，要求 macOS 14 或更高。离线构建入口为 `make dist-offline` 和 GitHub Actions 的 `offline_bundle`，具体用法见
[离线发行包说明](docs/offline-package.md)。

## 许可证

K3 自有代码使用 [MIT 许可证](LICENSE)，允许使用、修改和分发，但需保留版权与许可声明；
软件按现状提供，不附带担保。依赖库、字体和模型分别遵循各自的许可证；仓库内的第三方
许可声明仍然适用，其中 Slint 的许可原文见 [Slint 许可声明](crates/k3-gui/assets/licenses/LicenseRef-Slint-Royalty-free-2.0.md)。

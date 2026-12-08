# Ubuntu 适配开发

分支：`ubuntu22.04`，基于 fork 的 `main`（`3cb5c03`）新建。初始 CLI / X11 单帧采集基础已提交为 `0df9406`。随后已增加远控会话、X11 键鼠、GTK 主控和 Wayland Portal 后端，详见[远程桌面预览](ubuntu-desktop.md)；真实 Wayland 会话仍需单独验收。

## 当前功能

- 按目标平台隔离 Windows GUI、服务、注册表和输入依赖，保留 Windows 原入口和 D3D11 benchmark。
- Linux 独立入口；构建脚本仅在 Windows target 编译 PE 图标资源，两个平台均注入版本号。
- `id`：生成或读取持久设备身份，沿用共享协议的密钥格式。
- `devices --scan 2 [--json]`：复用现有局域网发现协议，扫描有效 IPv4 网络；发现设备不等于建立信任。
- `doctor [--json]`：检查系统、当前进程会话、显示环境、GPU render 节点及多媒体工具；不创建密钥，可在 SSH 下运行。
- `snapshot --output /path/new.png`：采集当前 X11 根窗口，生成私有 RGB PNG；不创建身份，不覆盖已有文件。
- XDG 配置路径、密钥权限检查、原子发布、并发初始化和异常密钥保护。

Linux 已提供 `host`、`view`、`lobby`、`shell`、`exec` 和音频 / 文本图片剪贴板预览，见[服务与 DEB 安装](ubuntu-services.md)；虚拟屏或隐私屏仍未实现。基础截图的验证结果与新增远控会话的结果分别记录。

## 三个版本的适配路线

| 系统 | 首期后端 | 后续正式桌面验收 | 构建重点 |
| --- | --- | --- | --- |
| Ubuntu 20.04 | X11 | X11 实机、多屏、键盘布局和软件编码 | 最旧用户态库基线；独立旧系统构建 |
| Ubuntu 22.04 | X11 | X11 和 Wayland；按 Portal 实际版本检测功能 | 3070 的开发基线；不能用 X11 代替 Wayland 验收 |
| Ubuntu 24.04 | X11 | X11 和 Wayland；Portal / PipeWire 及驱动回归 | 新系统库与桌面授权流程 |

真正的 X11 会话使用 X11 采集和 XTest 输入。Wayland 路线使用 ScreenCast / RemoteDesktop Portal、PipeWire，并处理用户授权、取消和撤权。XWayland 不能替代整个 Wayland 桌面采集；当前截图命令明确拒绝已知的 Wayland 环境。

覆盖 20.04 的原生发布包需要使用合适的旧系统库构建基线，并核实 ELF 动态依赖；22.04 或 24.04 上构建成功不代表兼容 20.04。容器测试覆盖对应用户态的构建和 CLI；Xvfb 覆盖基础 X11 采集，不能代替实际 GPU、Wayland 或发行版内核验收。amd64 与 arm64 分开验证。

## 开发构建与测试

需要现代 Rust 工具链、C/C++ 编译器、CMake、make 和 pkg-config。本分支以 Rust 1.94.0 验证，Ubuntu 初始仓库中的旧 Rust 不满足 edition 2024 和现有依赖要求。CLI 和 X11 采集不要求安装 FFmpeg、Xlib 开发包或启动 root 服务。

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo check --locked -p remote-control
cargo test --locked -p remote-control -p rc-ident -p rc-proto -p rc-stream
cargo build --locked -p remote-control
./target/debug/remote-control doctor --json
./target/debug/remote-control id
./target/debug/remote-control devices --scan 2 --json
./target/debug/remote-control snapshot --output /tmp/rc-screen-new.png
python3 .github/scripts/smoke-linux.py
# 在 X11 桌面中，或通过 xvfb-run 执行：
python3 .github/scripts/smoke-linux.py --x11
```

日常使用 debug 构建。有图形环境时不带命令会打开连接窗口；无显示环境时显示帮助。用 `view` 可直接打开 GTK 主控窗口。`.github/workflows/linux.yml` 为 20.04、22.04、24.04 用户态分别构建、测试和运行 Xvfb 截图、加密远控、GTK 主控与 Portal 接口检查，并保留 Windows 编译检查；配置存在不代表 CI 已运行。

默认密钥路径为 `$XDG_CONFIG_HOME/remote-control/device.key`；该变量未设置、为空或非绝对路径时，回退到 `$HOME/.config/remote-control/device.key`。可通过 `--key /path/device.key` 指定独立身份。新建目录为 0700、文件为 0600；现有文件必须归当前用户所有且不向组或其他用户开放权限。拒绝符号链接、非普通文件和错误长度，不覆盖异常密钥。不要把同一活动身份复制给多台电脑。

截图仅支持 TrueColor，转换常见 16/24/32 位像素、字节序和行填充；输出为 0600。`snapshot` 采集根窗口，不叠加鼠标光标。`host` 的 X11 视频叠加 XFixes 光标，支持实时编码传输；当前尚无独立显示器选择。

SSH 进程可能报告 tty 会话；这不代表机器上没有已登录的 X11 桌面。需要桌面用户有效的 `DISPLAY` 和 `XAUTHORITY`。3070 当前实测使用：

```sh
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority \
  ./target/debug/remote-control snapshot --output /tmp/rc-screen-new.png
```

显示编号和授权路径只适用于本次登录状态，不应写死进程序。

## 当前实测与待办

2026-12-07，在 3070 的 Ubuntu 22.04.5 和 20.04 / 24.04 用户态容器完成 debug 构建、168 项共享协议和 Linux 单元测试、2 项加密 X11 视频 / 输入集成测试，以及 GTK 主控和 Portal D-Bus 测试。Windows 原版主控到 Ubuntu 被控的直接连接已实际显示画面。详见[验证记录](ubuntu-validation.md)。

容器与 Xvfb 不替代 20.04 / 24.04 实机和真实 Wayland 授权验收。后续工作包括：

1. 在真实 GNOME Wayland 会话验证用户选择、PipeWire 视频、缩放、键鼠和撤权。
2. 将显式允许列表接入大厅信任管理、持久配置和用户会话自启动。
3. 完善音频、剪贴板和终端的跨平台实机回归，增加文件传输以及 Android / iOS 互通。
4. 增加 NVENC / VA-API、多屏与热插拔回归。
5. 三版安装包和更新。登录界面与无人值守 Wayland 另行设计和验收。

建议先把该开发分支推送到自己的 fork，经 PR 审查和 CI 后合入自己的 `main`；向上游贡献时，再从 fork 对上游发起独立 PR。提交和推送按独立开发步骤进行，不直接合并到主分支。

## 接口资料

- [ScreenCast Portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html)
- [RemoteDesktop Portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html)
- [Rust 平台支持](https://doc.rust-lang.org/rustc/platform-support.html)

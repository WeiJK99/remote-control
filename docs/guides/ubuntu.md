# Ubuntu 适配开发

分支：`ubuntu22.04`，基于 fork 的 `main`（`3cb5c03`）新建。当前交付 Linux CLI 和 X11 单帧采集基础；桌面主控、被控和远程终端仍待实现。

## 当前功能

- 按目标平台隔离 Windows GUI、服务、注册表和输入依赖，保留 Windows 原入口和 D3D11 benchmark。
- Linux 独立入口；构建脚本仅在 Windows target 编译 PE 图标资源，两个平台均注入版本号。
- `id`：生成或读取持久设备身份，沿用共享协议的密钥格式。
- `devices --scan 2 [--json]`：复用现有局域网发现协议，扫描有效 IPv4 网络；发现设备不等于建立信任。
- `doctor [--json]`：检查系统、当前进程会话、显示环境、GPU render 节点及多媒体工具；不创建密钥，可在 SSH 下运行。
- `snapshot --output /path/new.png`：采集当前 X11 根窗口，生成私有 RGB PNG；不创建身份，不覆盖已有文件。
- XDG 配置路径、密钥权限检查、原子发布、并发初始化和异常密钥保护。

目前不提供 Linux `host`、`view`、`shell`、`exec`、音频、虚拟屏或隐私屏。截图成功不代表远控会话已经可用。

## 三个版本的适配路线

| 系统 | 首期后端 | 后续正式桌面验收 | 构建重点 |
| --- | --- | --- | --- |
| Ubuntu 20.04 | X11 | X11 实机、多屏、键盘布局和软件编码 | 最旧用户态库基线；独立旧系统构建 |
| Ubuntu 22.04 | X11 | X11 和 Wayland；按 Portal 实际版本检测功能 | 3070 的开发基线；不能用 X11 代替 Wayland 验收 |
| Ubuntu 24.04 | X11 | X11 和 Wayland；Portal / PipeWire 及驱动回归 | 新系统库与桌面授权流程 |

真正的 X11 会话使用 X11 采集和后续 XTest 输入。Wayland 路线使用 ScreenCast / RemoteDesktop Portal、PipeWire，并处理用户授权、取消和撤权。XWayland 不能替代整个 Wayland 桌面采集；当前截图命令明确拒绝已知的 Wayland 环境。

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

日常使用 debug 构建。不带命令时显示帮助，不会尝试打开尚未实现的 GUI。`.github/workflows/linux.yml` 为 20.04、22.04、24.04 用户态分别构建、测试和运行 Xvfb 截图检查，并保留 Windows 编译检查；配置存在不代表 CI 已运行。

默认密钥路径为 `$XDG_CONFIG_HOME/remote-control/device.key`；该变量未设置、为空或非绝对路径时，回退到 `$HOME/.config/remote-control/device.key`。可通过 `--key /path/device.key` 指定独立身份。新建目录为 0700、文件为 0600；现有文件必须归当前用户所有且不向组或其他用户开放权限。拒绝符号链接、非普通文件和错误长度，不覆盖异常密钥。不要把同一活动身份复制给多台电脑。

截图仅支持 TrueColor，转换常见 16/24/32 位像素、字节序和行填充；输出为 0600。当前采集根窗口，不单独叠加鼠标光标，也不提供显示器选择、实时编码或流传输。

SSH 进程可能报告 tty 会话；这不代表机器上没有已登录的 X11 桌面。需要桌面用户有效的 `DISPLAY` 和 `XAUTHORITY`。3070 当前实测使用：

```sh
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority \
  ./target/debug/remote-control snapshot --output /tmp/rc-screen-new.png
```

显示编号和授权路径只适用于本次登录状态，不应写死进程序。

## 当前实测与待办

2026-12-07，在 3070 的 Ubuntu 22.04.5、amd64、Rust 1.94.0 上完成 debug 构建、共享协议和 Linux 单元测试；无桌面 CLI、私有身份和真实 X11 的 1920×1080 PNG 采集通过。局域网发现命令正常返回，本次未发现运行该协议的设备，因此尚未完成跨设备互通。临时截图及测试身份已删除。

20.04 和 24.04 已在各自用户态容器完成 debug 构建、134 项测试、无桌面 CLI 与 Xvfb 截图验证；20.04 构建产物也已在三版用户态运行检查通过。Windows 实际编译、20.04 / 24.04 真机桌面和所有 Wayland 会话仍待验证。详见[验证记录](ubuntu-validation.md)。完整的远控功能还需按以下顺序推进：

1. 抽取节点与准入逻辑，增加用户级 Unix socket IPC，沿用既有信任和设备证明。
2. 在已实现单帧 X11 采集之上增加 H.264 软件回退、实时传输、XTest 键鼠输入，并与现有 Windows / 手机主控互通。
3. Linux 主控、剪贴板、音频和用户会话自启动。
4. 22.04 / 24.04 Wayland Portal 采集和输入，处理拒绝、撤权、令牌更新及接口版本差异。
5. 三版安装包、更新和实机回归。登录界面与无人值守 Wayland 另行设计和验收。

建议先把该开发分支推送到自己的 fork，经 PR 审查和 CI 后合入自己的 `main`；向上游贡献时，再从 fork 对上游发起独立 PR。提交和推送按独立开发步骤进行，不直接合并到主分支。

## 接口资料

- [ScreenCast Portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html)
- [RemoteDesktop Portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html)
- [Rust 平台支持](https://doc.rust-lang.org/rustc/platform-support.html)

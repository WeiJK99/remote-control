# Ubuntu 适配验证记录

日期：2026-12-07。fork：[WeiJK99/remote-control](https://github.com/WeiJK99/remote-control)，开发分支 `ubuntu22.04`，基于 `main` 的 `3cb5c03c4d31f4426c05eac132f5622143ebd9fe`。

开发位置为远程 3070 的 `/home/ysc/workspace/remote-control-main`，Rust 1.94.0，沿用 Cargo.lock，全部为 debug 构建。没有切换、注销或重启用户正在使用的 X11 桌面。

## 第一阶段：CLI 与截图基础

提交 `0df940612c2e6471cbc0b5eaba565406923d51dc` 已推送到 fork。三个 Ubuntu 用户态均通过 134 项单元测试、无桌面 CLI 和 Xvfb 截图检查；3070 的真实 X11 桌面完成 1920×1080 PNG 采集。该阶段尚未实现远控会话。

首次推送的 [GitHub Actions](https://github.com/WeiJK99/remote-control/actions/runs/47794441960) 中，20.04 / 22.04 / 24.04 三个 Linux 作业通过；Windows 编译作业因 `include!` 内的导出日志宏被绝对路径引用而失败。本阶段将 Windows 日志宏移到真正的 crate 根部，保持原输出行为；桌面提交 `75e4b2d` 的 Windows 编译作业已通过。

## 第二阶段：桌面远控与输入

| 环境 | debug 构建与单元测试 | 加密 X11 集成 | GTK 主控 | Portal D-Bus |
| --- | --- | --- | --- | --- |
| Ubuntu 20.04，amd64 容器，glibc 2.31 | 168 项通过 | 2 项通过 | 通过 | 通过 |
| Ubuntu 22.04.5，3070 实机，glibc 2.35 | 168 项通过 | 2 项通过，隔离 Xvfb | 通过，两个隔离 Xvfb | 通过，私有会话总线 |
| Ubuntu 24.04，amd64 容器，glibc 2.39 | 168 项通过 | 2 项通过 | 通过 | 通过 |

168 项为 rc-ident 12 项、rc-proto 60 项、rc-stream 49 项和 remote-control 47 项。两个需要 X11 的集成测试在普通测试中忽略，在专用 Xvfb 下显式运行。

覆盖范围：

- 不在允许列表和无效设备证明均拒绝，拒绝路径不启动桌面采集。
- 通过现有加密 QUIC / `rc/desktop/3` 接收分片、恢复 H.264 关键帧并交给 FFmpeg 实际解码。
- X11 绝对和相对鼠标移动、鼠标按住、普通键与右 Ctrl 扩展键、主动 `ReleaseAll` 和断连后释放。被控强制只读时输入不生效。
- XFixes 光标叠加的预乘透明度及屏幕边缘裁剪。
- GTK 主控实际显示正确桌面颜色，键盘事件返回被控，SIGINT 后正常结束。
- 私有 D-Bus mock Portal 验证请求签名、响应、Unix FD 传递、逻辑尺寸缩放、键鼠释放、只读只请求 ScreenCast、用户拒绝。
- CLI 无显示环境、持久私有身份、缺少 `--allow` 拒绝、截图 0600 权限及不覆盖文件。

[Portal 测试](../../.github/scripts/test-portal.py) 使用真实 D-Bus 调用和 mock 服务；返回的测试 FD 指向 `/dev/null`，不是实际 PipeWire 视频。它不证明真实 Wayland 桌面授权、采集和输入已经验收。

桌面提交 `75e4b2d` 的 [CI](https://github.com/WeiJK99/remote-control/actions/runs/47808903542) 中，Windows 和 Ubuntu 24.04 通过；20.04 / 22.04 的集成测试暴露统计消息可能先于 `Info` 到达的时序假设。后续修复让测试等待 `Info`，保留对意外消息和整体超时的检查；修复后在 22.04 上连续 10 轮、共 20 次 X11 集成测试通过（`/tmp/rc-desktop-x11-repeat.log`）。

## Windows 到 Ubuntu 互通

使用本机现有 Windows 主控 `remote-control.exe`，在局域网连接 Ubuntu 22.04 被控的临时 Xvfb 桌面。沿用设备证明和现有协议，日志出现 `first picture shown`，8 秒运行返回 0，CSV 有已解码帧计数。

该测试验证 Windows 主控到 Ubuntu 的画面互通，使用只读参数，没有在 Windows 窗口测试键鼠注入，也未控制用户真实桌面。debug 软件路径的帧率不作为发布性能结论。未验证 Android / iOS 互通。

## 环境与复现

20.04 / 24.04 容器由官方 Ubuntu Base 根文件系统导入，镜像下载的 SHA256 与官方 SHA256SUMS 核对一致。容器共享 22.04 宿主内核；源码、Rust 工具链和 Cargo registry 只读挂载，输出位于 `/tmp/rc-target-20.04`、`/tmp/rc-target-24.04`。APT 镜像仅在临时容器内调整，未修改宿主全局网络或代理。

除原有 C/C++ 构建工具外，测试安装 FFmpeg、Xvfb / xauth、dbus-x11、Python GI、GTK3、GStreamer base / bad / libav 和 libxtst6。Wayland 实际使用另需 PipeWire 插件及当前桌面匹配的 Portal 后端，见[使用指南](ubuntu-desktop.md)。

```sh
cargo check --locked -p remote-control
cargo test --locked -p remote-control -p rc-ident -p rc-proto -p rc-stream
cargo build --locked -p remote-control
python3 .github/scripts/smoke-linux.py
xvfb-run -a -s '-screen 0 1280x720x24 -nolisten tcp' \
  python3 .github/scripts/smoke-linux.py --x11
RC_TEST_X11=1 xvfb-run -a -s '-screen 0 640x360x24 -nolisten tcp' \
  cargo test --locked -p remote-control x11_ -- --ignored --test-threads=1
python3 .github/scripts/smoke-desktop.py
dbus-run-session -- python3 .github/scripts/test-portal.py
```

开发机用已有 Cargo registry 缓存离线运行以上命令。3070 真实桌面当前为 `DISPLAY=:1`、`XAUTHORITY=/run/user/1000/gdm/Xauthority`，仅适用于本次登录，未写死到程序。

最终回归日志：

- `/tmp/rc-desktop-22-review.log`
- `/tmp/rc-desktop-20.04-review.log`
- `/tmp/rc-desktop-24.04-review.log`
- `/tmp/rc-win-interop-host.log`

## 验证边界与未移植功能

20.04 / 24.04 仅验证对应用户态与隔离 X11，不等于该发行版实机 GPU、内核或 Wayland 验收。当前 3070 登录的是 X11。曾在独立 Xvfb、临时 runtime 和私有 D-Bus 中启动嵌套 GNOME Wayland，但该测试会话未导出 `org.gnome.Mutter.RemoteDesktop`，Portal 后端初始化超时，未产生有效采集会话。真实 GNOME Wayland 的授权、PipeWire 采集、缩放、输入和撤权仍待验证。

当前提供显式允许列表、直接 IP 连接和单屏桌面核心功能，尚未实现 cp 文件传输、虚拟屏、隐私屏、设备大厅信任配置、公网 relay 配置、NVENC / VA-API，以及登录界面 / 锁屏后的无人值守控制。X11 直接 UTF-8 文本消息暂不支持，普通物理键盘事件可用。

22.04 / 24.04 产物不能直接宣称兼容 20.04；跨版本分发须使用旧用户态构建基线，并核查 ELF 符号及 Python / GTK / GStreamer 运行依赖。本次 20.04 构建引用的最高 GLIBC 符号为 2.30，22.04 为 2.34。本轮提供基于 debug 构建的 DEB 开发预览包，见下面第三阶段。


## 第三阶段：服务、图形连接与 DEB（2026-12-08）

| 环境 | 单元测试 | X11 集成 / GTK / Portal | 音频 / 剪贴板 / 终端 | 连接窗口 |
| --- | --- | --- | --- | --- |
| Ubuntu 20.04 amd64 容器 | 176 项通过 | 通过 | 通过 | 通过 |
| Ubuntu 22.04.5 3070，私有 Xvfb / PulseAudio | 176 项通过 | 通过 | 通过 | 通过 |
| Ubuntu 24.04 amd64 容器 | 176 项通过 | 通过 | 通过 | 通过 |

176 项为 rc-ident 12、rc-proto 66、rc-stream 49 和 remote-control 49；另两个 X11 集成测试单独执行。新增控制流回归测试在长度头和消息体分片时反复取消接收等待，确认定时事件不会造成帧错位。

服务测试实际验证加密 exec 的 UTF-8、stdin EOF、分离 stdout / stderr、退出码 7，PTY、断连后子进程组结束，未授权终端拒绝，以及只读 host 对已授权设备的终端拒绝。两套隔离桌面双向同步 UTF-8 文本和 PNG。音频由私有 PulseAudio null sink 产生测试音，经过采集、Opus / PCM24 编码、加密传输、解码和主控播放后录制输出 monitor；两种格式均检测到 RMS 约 0.177。没有触碰用户真实剪贴板或扬声器。

GTK 连接窗口验证本机身份、保存目标、执行远程命令、启动桌面窗口及被控允许列表、启动 / 停止。测试在私有 Xvfb 中进行，未自动操作用户实际桌面。

DEB 使用 Ubuntu 20.04 debug 二进制，最高 GLIBC 符号 2.30；包管理器声明 libc6 >= 2.31 和 Python / GTK / GStreamer / FFmpeg / PulseAudio 客户端依赖。20.04 / 24.04 容器验证 APT 安装、已安装二进制的服务及窗口、包内校验和与卸载；22.04 采用解包后启动实际嵌入式图形入口，不在开发机安装系统包。容器默认的文档排除规则只在临时测试容器关闭，以核对完整包内容。

复现新增测试和打包：

```sh
python3 .github/scripts/smoke-services.py
xvfb-run -a -s '-screen 0 1280x900x24 -nolisten tcp' python3 .github/scripts/smoke-lobby.py
python3 packaging/linux/build-deb.py --binary /path/to/ubuntu20.04/debug/remote-control --output dist
```

本轮日志：`/tmp/rc-services-final-tests.log`、`/tmp/rc-services-final22.log`、20.04 / 24.04 测试容器日志，以及 `/tmp/rc-deb-install20.log`、`/tmp/rc-deb-install24.log`。产物为 amd64 开发预览，尚无发布性能结论。原生 Wayland 实机、纯 Wayland 剪贴板、文件 / 文件夹剪贴板和 cp 仍不在已验证范围内，详见[服务指南](ubuntu-services.md)。


首轮新增服务 CI 中，Windows 编译、三版 Ubuntu 的单元 / X11 / GTK / Portal 均通过；声音测试启动失败，日志为 PulseAudio 的 `Home directory not accessible: Permission denied`。原因是私有音频进程启动早于隔离 HOME 的设置，继承了 GitHub 容器挂载的 HOME。测试脚本现为两套私有音频服务显式设置临时 HOME 与 XDG_CONFIG_HOME，并以不可访问的继承 HOME 复测。此修复只涉及测试环境，不改变产品音频服务。

第二轮 CI 的 Windows、三版 Ubuntu 全部功能测试均通过。20.04 打包读取提交号时被 Git 的目录所有者检查阻止；20.04 的 Git 安全检查回移版本不接受命令行 safe.directory；打包器现为元数据读取使用临时 HOME 和只信任当前源码目录的临时配置，不修改用户 Git 配置，并在 root 容器挂载普通用户源码的场景复测。

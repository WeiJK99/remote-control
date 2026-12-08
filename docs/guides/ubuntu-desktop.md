# Linux 远程桌面预览

开发分支为 `ubuntu22.04`。已实现显式授权的被控会话、GTK 主控窗口、H.264 软件编码、共享视频分片 / FEC / 反馈、X11 键鼠和 Wayland Portal 后端。当前默认使用局域网直连；这仍是开发预览，不等于 Windows 功能全部移植完成。

## 依赖与启动

日常使用 Rust 1.94 的 debug 构建。被控端的编码需要 FFmpeg 的 libx264；主控端需要 GTK3 和 GStreamer H.264 解码插件。Wayland 被控还需要当前桌面的 Portal / PipeWire 后端。

```sh
sudo apt-get install ffmpeg python3-gi python3-gst-1.0 gir1.2-gtk-3.0 \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-bad gstreamer1.0-libav \
  gstreamer1.0-pipewire xdg-desktop-portal
cargo build --locked -p remote-control
```

Portal 的桌面后端应与现有 GNOME 等桌面配套，不要为了本程序更换整机音频或显示服务。CLI、诊断、身份和 X11 PNG 截图不要求安装上述全部图形依赖。

先在主控设备上取得持久设备 ID。Windows 原版使用 `remote-control.exe id`，Linux 使用：

```sh
./target/debug/remote-control id
```

在 Ubuntu 桌面用户的会话中启动被控端，将 `CONTROLLER_DEVICE_ID` 替换为该 ID：

```sh
./target/debug/remote-control host --allow CONTROLLER_DEVICE_ID
```

`--allow` 可重复指定。不授权的设备及无效设备证明会被拒绝；没有开放匿名输入或采集入口。持久身份使用进程锁避免同一身份同时启动多个 host。命令输出本机 ID 和 UDP 端口，默认 47822。Ctrl+C 关闭端点和全部会话。

Linux 主控连接示例：

```sh
./target/debug/remote-control view HOST_DEVICE_ID --addr 192.168.1.112:47822
```

现有 Windows 主控也可直接连接：

```powershell
remote-control.exe view HOST_DEVICE_ID --addr 192.168.1.112:47822 --no-public
```

主控使用临时会话密钥，并以持久设备身份签名证明；被控按证明中的设备核对 `--allow`，沿用原有 `rc/desktop/3`。

## 会话与权限

- `host --backend auto|x11|wayland`：默认按当前会话环境选择。真实 Wayland 不能用 XWayland 根窗口采集代替。
- `host --read-only`：强制所有连接只读；Linux 主控可用 `view --read-only` 主动请求只读。只读会话不注入键鼠，Wayland 只请求 ScreenCast 权限。
- `host --fps 30 --kbps 8000 --max-width 1920`：限制软件编码帧率、码率和宽度；主控质量参数仍受这些上限约束。
- `host --no-lan`：关闭发现应答。发现只提供地址，不会把陌生设备自动加入允许列表。
- `view` 关闭、断连、失去焦点和 `ReleaseAll` 都走输入释放路径；过期输入会丢弃。断连时关闭采集和编码子进程；在 Wayland 授权窗口等待期间断连也会取消会话。编码器切换等待旧输出线程退出。

从 SSH 手工调试 3070 的当前 X11 桌面，需要该登录会话的显示环境：

```sh
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority \
  ./target/debug/remote-control host --backend x11 --allow CONTROLLER_DEVICE_ID
```

显示编号和授权路径随登录状态变化，不能写死到程序。推荐在桌面终端启动。

## Wayland 路线与边界

只有已授权设备连接时，才启动 Portal 会话。可控制会话依次请求 RemoteDesktop 的 CreateSession / SelectDevices、ScreenCast 的 SelectSources、RemoteDesktop 的 Start 和 ScreenCast 的 OpenPipeWireRemote。随后通过授权的 PipeWire FD 读取 RGB 帧，并通过同一授权会话发送输入。用户拒绝、会话关闭和捕获结束都使远控结束；不保存恢复令牌，不承诺无人值守或登录界面控制。

输入将协议 Set-1 扫描码转换为 Linux evdev。Portal 使用流的逻辑尺寸处理缩放坐标；X11 使用 XTest，远控视频通过 XFixes 叠加鼠标光标（基础截图保持不叠加）。Wayland 后端实现 UTF-8 keysym 输入；X11 当前直接文本消息会明确记录不支持，普通物理键盘事件仍可使用。当前为单屏会话：X11 采集根窗口，Wayland 由用户选择一个显示器。

已加入音频、文本 / PNG 剪贴板和 shell / exec，图形连接与 DEB 说明见[服务与安装指南](ubuntu-services.md)。尚未实现 cp / 文件剪贴板、虚拟屏、隐私屏、登录与锁屏后控制、设备大厅管理和公网 relay 配置。暂不宣告这些能力。主控平台保留的全局快捷键可能不会交给应用。NVIDIA NVENC、VA-API、零拷贝和发布包仍待加入，当前只验证 H.264 / SDR / 4:2:0 软件路径。

## 可重复测试

```sh
cargo test --locked -p remote-control -p rc-ident -p rc-proto -p rc-stream
python3 .github/scripts/smoke-linux.py
RC_TEST_X11=1 xvfb-run -a -s '-screen 0 640x360x24 -nolisten tcp' \
  cargo test --locked -p remote-control x11_ -- --ignored --test-threads=1
python3 .github/scripts/smoke-desktop.py
dbus-run-session -- python3 .github/scripts/test-portal.py
```

测试依赖额外的 `xvfb xauth dbus-x11 libxtst6`。输入集成测试只运行在隔离显示环境，避免影响用户的实际桌面。GTK 测试启动两个私有 Xvfb，检查收到的画面颜色和键盘往返。加密会话测试另覆盖扩展键、鼠标按住、相对移动及主动 / 断连释放。Portal 测试使用私有 D-Bus 服务，验证接口调用、真实 FD 传递、逻辑坐标、释放、只读和拒绝；它不能替代真实 Wayland / PipeWire / 桌面授权验收。

参见 [Ubuntu 基础适配](ubuntu.md) 和 [验证记录](ubuntu-validation.md)。

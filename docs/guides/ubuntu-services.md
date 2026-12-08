# Ubuntu 图形入口、音频、剪贴板与远程终端

开发分支 `ubuntu22.04`，日常 debug 构建。以下功能运行在启动程序的普通桌面用户权限下，不安装 root 后台服务。

## 图形化连接和 DEB 安装

本轮提供 amd64 开发预览包，以 Ubuntu 20.04 用户态构建，兼容基线为 glibc 2.31。GTK / FFmpeg / GStreamer / PulseAudio 客户端依赖由包管理器安装。

```sh
sudo apt install ./remote-control_1.0.4~ubuntu-preview.20261208_amd64.deb
```

从应用菜单打开 **Remote Control 远程控制**，或执行 `remote-control lobby`。在有图形环境时直接运行 `remote-control` 也会打开连接窗口；无显示环境时显示 CLI 帮助。

连接流程：

1. 被控端打开“允许远程连接”，将主控窗口顶部的本机设备 ID 填入允许列表，点击“开始接受连接”。允许列表可以填多个 ID，以空格或逗号分隔。
2. 主控端填写被控设备 ID 和 `IP:端口`，默认 UDP 47822。也可扫描局域网并选择发现的设备；发现不会自动授权。
3. 点击“连接桌面”。声音、剪贴板和仅查看选项在连接前设置。Wayland 被控会通过系统 Portal 请求共享授权。
4. “打开远程终端”使用本机终端模拟器；“执行命令”在窗口中显示远端输出和退出码。

连接窗口会在 `$XDG_CONFIG_HOME/remote-control/connections.json` 保存最近的地址与允许列表，文件权限 0600。关闭窗口会结束由它启动的被控和桌面连接；本轮没有添加自动启动或无人值守服务。

从源码打包已有的 20.04 构建产物：

```sh
python3 packaging/linux/build-deb.py --binary /path/to/ubuntu20.04/debug/remote-control --output dist
```

脚本检查 ELF 架构和最高 GLIBC 符号，拒绝将依赖新 glibc 的产物标记为三版兼容包；复制二进制后仅去除调试符号，不改变 Cargo profile。包内含菜单项、图标、AGPL 许可证、指南与构建信息，无 maintainer 脚本，不改动显示、网络、系统音频服务或全局配置。卸载使用 `sudo apt remove remote-control`，用户设备身份及连接配置保留在用户目录。

## 音频

被控端通过 `parec` 采集默认输出设备的 monitor，主控端通过 `pacat` 播放。Ubuntu 20.04 的 PulseAudio 和提供 PulseAudio 协议兼容服务的 PipeWire 均走同一路径，需要 `pulseaudio-utils`，并在登录用户会话中运行。

沿用 Windows 协议：Opus 48 kHz、20 ms 帧和自适应冗余，或可靠 QUIC 单向流中的 PCM24。默认打开声音；Linux 主控可使用 `--no-audio` 关闭、`--lossless-audio` 请求 PCM24，被控可用 `host --no-audio` 禁止采集。

```sh
remote-control view HOST_ID --addr 192.168.1.112:47822 --lossless-audio
```

当前读取系统输出，不采集麦克风；不调整或静音被控扬声器音量。PCM24 当前最高 48 kHz，会遵守更低的已支持采样率上限。播放缓冲和接收队列有上限，断连停止音频进程；缺少音频服务会输出诊断，桌面仍可使用。

## 剪贴板

双向同步 UTF-8 文本和 PNG 图片，复用原来的 `ClipOffer` / `STREAM_CLIPBOARD`，冲突顺序与 Windows 一致，避免粘贴内容反复回传。只在当前桌面连接中工作，不推送连接前已有的剪贴板。文本上限 16 MiB、传输上限 64 MiB、图片上限 4000 万像素，并在解码前限制尺寸和内存。

主控 `view --no-clipboard` 或被控 `host --no-clipboard` 禁用。只读会话完全关闭剪贴板同步。GTK 使用 CLIPBOARD 选择区，不同步 PRIMARY 选中区；当前不包括复制文件 / 文件夹。

X11 已做真实隔离会话测试。GNOME Wayland 当前使用桌面的 XWayland selection bridge；纯 Wayland 无 XWayland 时会明确停用剪贴板，原生 Portal 剪贴板仍待实现和实机验收，不影响已有的 Portal 桌面采集 / 键鼠后端。

## 远程终端

沿用 `rc/term/1`、设备签名证明和被控 `--allow`，没有额外匿名命令入口。`host --read-only` 禁止终端。以启动 host 的用户执行，默认工作目录为该用户 HOME；不提权，不执行 sudo，不增加系统服务。

```sh
remote-control shell HOST_ID --addr 192.168.1.112:47822
remote-control exec HOST_ID --addr 192.168.1.112:47822 --cwd /tmp -- 'uname -a'
printf 'hello\n' | remote-control exec HOST_ID --addr 192.168.1.112:47822 -- 'cat'
```

交互 shell 使用 Linux PTY，转发输入、终端尺寸和窗口调整；一次性命令由远端 `$SHELL -c` 执行，分别流式返回 stdout / stderr 和退出码。客户端 stdin EOF 会关闭命令输入；正常断连、关闭窗口或终止客户端会关闭远端进程组。网络突然中断须等待传输层确认连接丢失。当前没有移植 `cp` 文件传输。

## 验证

```sh
python3 .github/scripts/smoke-services.py
xvfb-run -a -s '-screen 0 1280x900x24 -nolisten tcp' python3 .github/scripts/smoke-lobby.py
```

服务测试启动两套私有 Xvfb 和 PulseAudio null sink：检查加密终端、UTF-8、stdin EOF、stdout/stderr、退出码、PTY、断连清理，双向文本 / PNG 剪贴板，以及 Opus / PCM24 实际采集传输后的播放能量。没有把测试声音播放到用户扬声器，也不修改真实剪贴板。

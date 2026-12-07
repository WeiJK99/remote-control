# Ubuntu 适配基础验证记录

日期：2026-12-07。fork：`https://github.com/WeiJK99/remote-control`；开发分支：`ubuntu22.04`，从 `main` 的 `3cb5c03c4d31f4426c05eac132f5622143ebd9fe` 新建。

开发位置为远程 3070 的 `/home/ysc/workspace/remote-control-main`。Rust 1.94.0，使用同一 Cargo.lock；全部为 debug 构建。这里记录 Linux CLI 和单帧采集验证，不代表完整远程桌面已适配。

## 结果

| 环境 | 构建和单元测试 | CLI 检查 | X11 截图 |
| --- | --- | --- | --- |
| Ubuntu 20.04 用户态，amd64 容器，glibc 2.31 | debug build；134 项通过 | 无显示环境、持久私有身份、无身份副作用、命令及参数拒绝通过 | Xvfb 1280×720 RGB PNG 通过 |
| Ubuntu 22.04.5，3070 实机，glibc 2.35 | check / debug build；134 项通过 | 同上；IPv4 局域网扫描正常返回空列表 | 当前登录的真实 X11 桌面，1920×1080 RGB PNG 通过 |
| Ubuntu 24.04 用户态，amd64 容器，glibc 2.39 | debug build；134 项通过 | 同上 | Xvfb 1280×720 RGB PNG 通过 |

每个环境的 134 项测试由 rc-ident 12 项、rc-proto 60 项、rc-stream 49 项、remote-control 13 项组成。包括身份并发初始化、异常密钥不覆盖、像素字节序、行填充、RGB565、非法掩码、截断与尺寸检查。

CLI 脚本为 [smoke-linux.py](../../.github/scripts/smoke-linux.py)。截图检查包括 0600 权限、不覆盖已有输出、Wayland 环境明确拒绝；临时截图和测试身份随检查结束删除。没有上传或公开桌面画面。

## 二进制兼容性检查

- 22.04 构建产物引用的最高 GLIBC 符号版本为 2.34，不能直接宣称兼容 20.04。
- 20.04 原生用户态构建产物引用的最高 GLIBC 符号版本为 2.30。
- 该 20.04 构建产物在 20.04 和 24.04 的最小 Ubuntu Base 容器中运行帮助、JSON 诊断和持久身份检查通过；在 22.04 实机运行完整 CLI 脚本与真实 X11 截图检查通过。
- 上述结果仅覆盖当前 CLI 和 CPU 截图依赖。后续加入编码、音频和 GUI 后必须重新检查动态依赖、SONAME 和运行结果。

## 测试环境与复现

20.04、24.04 容器由 Ubuntu Base 的官方根文件系统导入 Docker。下载通过 USTC 镜像，SHA256 与 `cdimage.ubuntu.com` 的官方 SHA256SUMS 一致。容器共享 22.04 宿主内核；源码、Rust 工具链、Cargo registry 以只读方式挂载，构建输出分别放在 `/tmp/rc-target-20.04`、`/tmp/rc-target-24.04`。APT 镜像仅在临时容器内调整，未修改宿主机网络或全局代理。

容器内安装 build-essential、cmake、pkg-config、python3、ca-certificates、xvfb、xauth。Cargo 使用已有 USTC registry 缓存离线构建，逻辑测试命令与 CI 相同：

```sh
cargo check --locked -p remote-control
cargo test --locked -p remote-control -p rc-ident -p rc-proto -p rc-stream
cargo build --locked -p remote-control
python3 .github/scripts/smoke-linux.py
xvfb-run -a -s '-screen 0 1280x720x24 -nolisten tcp' \
  python3 .github/scripts/smoke-linux.py --x11
```

3070 当前真实显示环境为 `DISPLAY=:1`、`XAUTHORITY=/run/user/1000/gdm/Xauthority`；不能把它写死成所有机器的配置。

本次远程日志：

- `/tmp/rc-linux-final-check.log`、`/tmp/rc-linux-tests.log`、`/tmp/rc-linux-build.log`
- `/tmp/rc-ubuntu-20.04-test.log`、`/tmp/rc-ubuntu-24.04-test.log`
- `/tmp/rc-ubuntu-base-import.log`

## 验证边界

- Windows 主程序与 benchmark 迁移前后已做文本比对，除注释与 crate 属性位置外保持原样；本次没有 Windows 实际编译结果。
- 三版 CI 和 Windows 编译检查已配置，但未推送触发 GitHub Actions。
- 20.04 / 24.04 尚未在各自实机桌面测试；Xvfb 不证明 GPU 或 Wayland 正常。
- 尚未实现 Linux 的远控节点、信任准入、实时编码传输、键鼠控制、主控窗口、远程终端与音频。
- 未建立 Windows / Android / iOS 到 Linux 的远控会话，未验证 NVENC、VA-API、多屏、热插拔、锁屏和登录界面。
- 此记录对应初始 CLI / X11 采集基础的验证，后续远控和 Wayland 开发需要追加验证记录。

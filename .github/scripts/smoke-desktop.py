#!/usr/bin/env python3
"""Exercise real Linux host/viewer on two private Xvfb displays."""
import argparse
import ctypes as C
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import time

X = C.CDLL('libX11.so.6')
T = C.CDLL('libXtst.so.6')
P, U, I = C.c_void_p, C.c_ulong, C.c_int
X.XOpenDisplay.argtypes = [C.c_char_p]
X.XOpenDisplay.restype = P
X.XDefaultRootWindow.argtypes = [P]
X.XDefaultRootWindow.restype = U
for name, args, result in [
    ('XSetWindowBackground', [P, U, U], I), ('XClearWindow', [P, U], I),
    ('XSync', [P, I], I), ('XDestroyWindow', [P, U], I), ('XCloseDisplay', [P], I),
    ('XGetImage', [P, U, I, I, C.c_uint, C.c_uint, U, I], P),
    ('XGetPixel', [P, I, I], U), ('XDestroyImage', [P], I),
    ('XQueryKeymap', [P, C.c_char_p], I),
    ('XQueryTree', [P, U, C.POINTER(U), C.POINTER(U), C.POINTER(C.POINTER(U)), C.POINTER(C.c_uint)], I),
    ('XGetGeometry', [P, U, C.POINTER(U), C.POINTER(I), C.POINTER(I), C.POINTER(C.c_uint), C.POINTER(C.c_uint), C.POINTER(C.c_uint), C.POINTER(C.c_uint)], I),
    ('XWarpPointer', [P, U, U, I, I, C.c_uint, C.c_uint, I, I], I),
    ('XFree', [P], I), ('XSetInputFocus', [P, U, I, U], I)]:
    function = getattr(X, name)
    function.argtypes, function.restype = args, result
T.XTestFakeKeyEvent.argtypes = [P, C.c_uint, I, U]
T.XTestFakeKeyEvent.restype = I


def wait(check, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.05)
    raise RuntimeError('Desktop test condition timed out')


def display(processes):
    read, write = os.pipe()
    child = subprocess.Popen(['Xvfb', '-displayfd', str(write), '-screen', '0',
                              '800x450x24', '-nolisten', 'tcp', '-ac'],
                             pass_fds=(write,), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    processes.append(child)
    os.close(write)
    with os.fdopen(read) as stream:
        number = stream.readline().strip()
    assert number and child.poll() is None
    return ':' + number


def color(connection, root):
    image = X.XGetImage(connection, root, 400, 225, 1, 1, 0xffffffff, 2)
    if not image:
        return None
    value = X.XGetPixel(image, 0, 0)
    X.XDestroyImage(image)
    return tuple((value >> shift) & 255 for shift in (16, 8, 0))


def key_down(connection):
    keys = C.create_string_buffer(32)
    X.XQueryKeymap(connection, keys)
    return bool(keys.raw[38 // 8] & (1 << (38 % 8)))


def window(connection, root):
    root_out, parent, children, count = U(), U(), C.POINTER(U)(), C.c_uint()
    assert X.XQueryTree(connection, root, C.byref(root_out), C.byref(parent), C.byref(children), C.byref(count))
    result = None
    for index in range(count.value):
        x, y, width, height, border, depth = I(), I(), C.c_uint(), C.c_uint(), C.c_uint(), C.c_uint()
        if X.XGetGeometry(connection, children[index], C.byref(root_out), C.byref(x), C.byref(y),
                          C.byref(width), C.byref(height), C.byref(border), C.byref(depth)):
            if width.value > 200 and height.value > 100:
                result = children[index]
                break
    if children:
        X.XFree(children)
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary', default='target/debug/remote-control')
    args = parser.parse_args()
    binary = str(Path(args.binary).resolve())
    processes, connections = [], []
    with tempfile.TemporaryDirectory(prefix='rc-desktop-test-') as directory:
        try:
            root = Path(directory)
            source, target = display(processes), display(processes)
            base = dict(os.environ, XDG_CONFIG_HOME=str(root / 'config'), XDG_SESSION_TYPE='x11')
            base.pop('WAYLAND_DISPLAY', None)
            base.pop('XAUTHORITY', None)
            host_env, view_env = dict(base, DISPLAY=source), dict(base, DISPLAY=target)
            source_x, target_x = X.XOpenDisplay(source.encode()), X.XOpenDisplay(target.encode())
            assert source_x and target_x
            connections.extend([source_x, target_x])
            source_root, target_root = X.XDefaultRootWindow(source_x), X.XDefaultRootWindow(target_x)
            X.XWarpPointer(source_x, 0, source_root, 0, 0, 0, 0, 4, 4)
            X.XSetWindowBackground(source_x, source_root, 0x2468ac)
            X.XClearWindow(source_x, source_root)
            X.XSync(source_x, 0)
            identity = subprocess.check_output([binary, '--key', str(root / 'viewer.key'), 'id'], env=base, text=True).strip()
            with (root / 'host.log').open('w+') as host_log, (root / 'view.log').open('w+') as view_log:
                host = subprocess.Popen([binary, '--key', str(root / 'host.key'), 'host', '--allow', identity,
                                         '--port', '0', '--no-lan', '--backend', 'x11'], env=host_env,
                                        stdout=host_log, stderr=host_log)
                processes.append(host)
                def address():
                    host_log.seek(0)
                    match = re.search(r'Linux host ([a-f0-9]+) on UDP ([0-9]+)', host_log.read())
                    return match.groups() if match else None
                host_id, port = wait(address)
                assert int(port) > 0
                viewer = subprocess.Popen([binary, '--key', str(root / 'viewer.key'), 'view', host_id,
                                           '--addr', '127.0.0.1:' + port], env=view_env,
                                          stdout=view_log, stderr=view_log)
                processes.append(viewer)
                def video():
                    assert viewer.poll() is None, (root / 'view.log').read_text()
                    rgb = color(target_x, target_root)
                    return rgb and all(abs(a - b) < 12 for a, b in zip(rgb, (0x24, 0x68, 0xac)))
                wait(video, 20)
                top = wait(lambda: window(target_x, target_root))
                X.XSetInputFocus(target_x, top, 1, 0)
                T.XTestFakeKeyEvent(target_x, 38, 1, 0)
                X.XSync(target_x, 0)
                wait(lambda: key_down(source_x))
                T.XTestFakeKeyEvent(target_x, 38, 0, 0)
                X.XSync(target_x, 0)
                wait(lambda: not key_down(source_x))
                viewer.send_signal(signal.SIGINT)
                viewer.wait(timeout=10)
                assert viewer.returncode == 0, (root / 'view.log').read_text()
                wait(lambda: not key_down(source_x))
                host.send_signal(signal.SIGINT)
                host.wait(timeout=10)
                assert host.returncode == 0, (root / 'host.log').read_text()
                print('PASS: real host/viewer, decoded desktop color, GTK keyboard round-trip, clean shutdown')
        except Exception:
            for name in ('host.log', 'view.log'):
                path = Path(directory) / name
                if path.exists():
                    print(name + ':\n' + path.read_text(), file=__import__('sys').stderr)
            raise
        finally:
            for connection in connections:
                X.XCloseDisplay(connection)
            for process in reversed(processes):
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)


if __name__ == '__main__':
    main()

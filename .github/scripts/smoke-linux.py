#!/usr/bin/env python3
"""Exercise the Linux CLI without touching the real user's identity.

Use --x11 only in an authorized X11 session (or under xvfb-run). A temporary
screenshot is checked and removed without being printed or uploaded.
"""
import argparse
import json
import os
from pathlib import Path
import stat
import struct
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', default='target/debug/remote-control')
    parser.add_argument('--x11', action='store_true')
    args = parser.parse_args()
    binary = str(Path(args.binary).resolve())
    with tempfile.TemporaryDirectory(prefix='rc-linux-smoke-') as directory:
        root = Path(directory)
        env = dict(os.environ, XDG_CONFIG_HOME=str(root / 'config'))
        env.pop('DISPLAY', None)
        env.pop('WAYLAND_DISPLAY', None)
        env.pop('HOME', None)

        def run(*arguments, success=True, environment=env):
            result = subprocess.run([binary, *arguments], env=environment,
                                    text=True, capture_output=True, timeout=20)
            if (result.returncode == 0) != success:
                raise RuntimeError(f'{arguments}: exit {result.returncode}: {result.stderr}')
            return result

        report = json.loads(run('doctor', '--json').stdout)
        assert report['desktop_sessions_implemented']
        assert report['wayland_requires_user_authorization']
        assert report['architecture']
        run('--help')
        run()
        headless = root / 'headless.png'
        run('snapshot', '--output', str(headless), success=False)
        assert not headless.exists()
        assert not (root / 'config').exists(), 'read-only commands created an identity'
        for command in ['view', 'shell', 'exec']:
            run(command, success=False)
        for seconds in ['NaN', 'inf', '0', '61']:
            run('devices', '--scan', seconds, success=False)
        assert not (root / 'config').exists()
        run('host', success=False)
        identity = run('id').stdout.strip()
        assert identity and identity == run('id').stdout.strip()
        key = root / 'config' / 'remote-control' / 'device.key'
        assert key.stat().st_size == 32
        assert stat.S_IMODE(key.stat().st_mode) == 0o600
        explicit = root / 'explicit.key'
        assert run('--key', str(explicit), 'id').stdout.strip() != identity
        assert stat.S_IMODE(explicit.stat().st_mode) == 0o600
        print('PASS: headless CLI, no identity side effects, persistent private identity')

        if args.x11:
            if (os.environ.get('XDG_SESSION_TYPE') == 'wayland'
                    or 'WAYLAND_DISPLAY' in os.environ):
                raise RuntimeError('--x11 requires a real X11 session, not XWayland')
            display = os.environ.get('DISPLAY')
            if not display:
                raise RuntimeError('--x11 requires DISPLAY from an X11 session')
            xenv = dict(env, DISPLAY=display, XDG_SESSION_TYPE='x11')
            path = root / 'screen.png'
            run('snapshot', '--output', str(path), environment=xenv)
            data = path.read_bytes()
            assert data[:8] == b'\x89PNG\r\n\x1a\n'
            assert data[12:16] == b'IHDR'
            width, height = struct.unpack('>II', data[16:24])
            assert width > 0 and height > 0
            assert data[24:26] == bytes([8, 2]), 'expected 8-bit RGB PNG'
            assert stat.S_IMODE(path.stat().st_mode) == 0o600
            run('snapshot', '--output', str(path), success=False, environment=xenv)
            assert path.read_bytes() == data, 'existing screenshot was overwritten'
            blocked = dict(xenv, XDG_SESSION_TYPE='wayland')
            result = run('snapshot', '--output', str(root / 'wayland.png'),
                         success=False, environment=blocked)
            assert 'Wayland' in result.stderr
            assert not (root / 'wayland.png').exists()
            print(f'PASS: X11 PNG {width}x{height}, no overwrite, explicit Wayland rejection')


if __name__ == '__main__':
    main()

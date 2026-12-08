#!/usr/bin/env python3
"""Package an existing Linux binary; does not select a Rust release profile."""
import argparse, hashlib, os, pathlib, re, shutil, subprocess, tempfile
ROOT = pathlib.Path(__file__).resolve().parents[2]

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=pathlib.Path, required=True)
    parser.add_argument('--output', type=pathlib.Path, default=ROOT/'dist')
    parser.add_argument('--version', default='1.0.4~ubuntu-preview.20261208')
    args = parser.parse_args()
    binary = args.binary.resolve()
    assert re.fullmatch(r'[0-9][a-zA-Z0-9.+:~\-]*', args.version), 'invalid Debian version'
    headers = subprocess.check_output(['readelf', '-h', str(binary)], text=True)
    assert 'Advanced Micro Devices X86-64' in headers, 'this package currently targets amd64'
    symbols = subprocess.check_output(['readelf', '--version-info', str(binary)], text=True)
    versions = [tuple(map(int, x.split('.'))) for x in re.findall(r'GLIBC_([0-9.]+)', symbols)]
    assert versions and max(versions) <= (2, 31), 'build on Ubuntu 20.04 to support all three versions'
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='rc-deb-') as folder:
        stage = pathlib.Path(folder)
        def install(source, target, mode=0o644):
            target = stage/target; target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, target);target.chmod(mode);return target
        executable = install(binary, 'usr/bin/remote-control', 0o755)
        subprocess.run(['strip', '--strip-debug', str(executable)], check=True)
        install(ROOT/'packaging/linux/remote-control.desktop', 'usr/share/applications/remote-control.desktop')
        install(ROOT/'apps/remote-control/assets/icon.svg', 'usr/share/icons/hicolor/scalable/apps/remote-control.svg')
        install(ROOT/'LICENSE', 'usr/share/doc/remote-control/copyright')
        install(ROOT/'docs/guides/ubuntu-desktop.md', 'usr/share/doc/remote-control/ubuntu-desktop.md')
        install(ROOT/'docs/guides/ubuntu-services.md', 'usr/share/doc/remote-control/ubuntu-services.md')
        # Ubuntu 20.04's backported ownership check ignores safe.directory in
        # command-line config. Use a temporary HOME for this metadata read.
        with tempfile.TemporaryDirectory(prefix='rc-build-git-') as git_home:
            config = pathlib.Path(git_home)/'.gitconfig'
            git_env = dict(os.environ, HOME=git_home, XDG_CONFIG_HOME=git_home, GIT_CONFIG_GLOBAL=str(config))
            subprocess.run(['git', 'config', '--file', str(config), '--add', 'safe.directory', str(ROOT)], env=git_env, check=True)
            commit = subprocess.check_output(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], env=git_env, text=True).strip()
        build_info = stage/'usr/share/doc/remote-control/build-info.txt'
        build_info.write_text('Source: https://github.com/WeiJK99/remote-control\nBranch: ubuntu22.04\nCommit: '+commit+'\nProfile: debug\nGLIBC maximum: '+'.'.join(map(str, max(versions)))+'\n')
        size = sum(p.stat().st_size for p in stage.rglob('*') if p.is_file())//1024
        control = stage/'DEBIAN';control.mkdir()
        (control/'control').write_text(f'''Package: remote-control
Version: {args.version}
Section: net
Priority: optional
Architecture: amd64
Maintainer: WeiJK99 <86346896+WeiJK99@users.noreply.github.com>
Installed-Size: {size}
Depends: libc6 (>= 2.31), libgcc-s1, python3, python3-gi, python3-gst-1.0, gir1.2-gtk-3.0, librsvg2-common, adwaita-icon-theme, ffmpeg, pulseaudio-utils, gstreamer1.0-plugins-base, gstreamer1.0-plugins-bad, gstreamer1.0-libav
Recommends: xdg-desktop-portal, gstreamer1.0-pipewire, gnome-terminal
Homepage: https://github.com/WeiJK99/remote-control
Description: Remote desktop with explicit device authorization
 GTK connection window, X11 and consent-based Wayland desktop backends,
 audio, text/image clipboard and remote Linux terminal. Development preview.
''')
        checks=[]
        for path in sorted(stage.rglob('*')):
            if path.is_file() and 'DEBIAN' not in path.parts:
                checks.append(hashlib.md5(path.read_bytes()).hexdigest()+'  '+str(path.relative_to(stage)))
        (control/'md5sums').write_text('\n'.join(checks)+'\n')
        output=args.output/('remote-control_'+args.version+'_amd64.deb')
        subprocess.run(['dpkg-deb', '--root-owner-group', '-Zxz', '--build', str(stage), str(output)], check=True)
        digest=hashlib.sha256(output.read_bytes()).hexdigest()
        output.with_suffix('.deb.sha256').write_text(digest+'  '+output.name+'\n')
        print(output);print('SHA256', digest)

if __name__ == '__main__': main()

"""Linux connection window, launching the installed executable without a shell."""
import json, os, pathlib, shutil, signal, subprocess, sys, tempfile, threading
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, GLib
BINARY = sys.argv[1]
PREFIX = [BINARY] + (['--key', sys.argv[2]] if len(sys.argv) > 2 else [])
CONFIG = pathlib.Path(os.environ.get('XDG_CONFIG_HOME') or pathlib.Path.home()/'.config') / 'remote-control' / 'connections.json'

class Window(Gtk.Window):
    def __init__(self):
        super().__init__(title='Remote Control')
        self.set_default_size(760, 620)
        self.set_border_width(18)
        self.host = None
        self.children = []
        self.saved = {}
        try: self.saved = json.loads(CONFIG.read_text())
        except (OSError, ValueError): pass
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        self.add(box)
        title = Gtk.Label(); title.set_markup('<span size="x-large" weight="bold">Remote Control</span>')
        title.set_xalign(0); box.pack_start(title, False, False, 0)
        self.identity = Gtk.Entry(editable=False)
        self.identity.set_placeholder_text('正在读取本机设备 ID…')
        box.pack_start(self.identity, False, False, 0)
        notebook = Gtk.Notebook(); box.pack_start(notebook, True, True, 0)
        connect = Gtk.Grid(column_spacing=12, row_spacing=12, margin=14)
        notebook.append_page(connect, Gtk.Label(label='连接设备'))
        self.device = self.entry(connect, 0, '远端设备 ID', self.saved.get('device', ''))
        self.address = self.entry(connect, 1, 'IP 地址和端口', self.saved.get('address', '192.168.1.112:47822'))
        self.readonly = Gtk.CheckButton(label='仅查看画面'); self.audio = Gtk.CheckButton(label='播放远端声音'); self.audio.set_active(True)
        self.clip = Gtk.CheckButton(label='同步文本和图片剪贴板'); self.clip.set_active(True)
        connect.attach(self.readonly, 1, 2, 1, 1);connect.attach(self.audio, 1, 3, 1, 1);connect.attach(self.clip, 1, 4, 1, 1)
        controls = Gtk.Box(spacing=8)
        for label, action in [('连接桌面', self.connect_desktop), ('打开远程终端', self.terminal), ('扫描局域网', self.scan)]:
            button = Gtk.Button(label=label);button.connect('clicked', action);controls.pack_start(button, True, True, 0)
        connect.attach(controls, 0, 5, 2, 1)
        self.devices = Gtk.ComboBoxText();self.devices.connect('changed', self.selected)
        connect.attach(self.devices, 0, 6, 2, 1)
        self.command = self.entry(connect, 7, '远程命令', 'uname -a')
        execute = Gtk.Button(label='执行命令');execute.connect('clicked', self.execute);connect.attach(execute, 1, 8, 1, 1)
        host = Gtk.Grid(column_spacing=12, row_spacing=12, margin=14)
        notebook.append_page(host, Gtk.Label(label='允许远程连接'))
        self.allow = self.entry(host, 0, '允许的主控设备 ID', self.saved.get('allow', ''))
        self.allow.set_placeholder_text('多个 ID 使用空格或逗号分隔')
        self.port = self.entry(host, 1, '监听端口', str(self.saved.get('port', 47822)))
        self.host_readonly = Gtk.CheckButton(label='只允许查看画面，禁用键鼠、剪贴板写入和终端')
        host.attach(self.host_readonly, 1, 2, 1, 1)
        self.host_button = Gtk.Button(label='开始接受连接');self.host_button.connect('clicked', self.toggle_host)
        host.attach(self.host_button, 1, 3, 1, 1)
        note = Gtk.Label(label='请把本机 ID 和监听地址提供给主控。Wayland 桌面会弹出系统共享授权。')
        note.set_line_wrap(True);host.attach(note, 0, 4, 2, 1)
        scrolled = Gtk.ScrolledWindow();scrolled.set_min_content_height(130)
        self.output = Gtk.TextView(editable=False, monospace=True, wrap_mode=Gtk.WrapMode.WORD_CHAR)
        scrolled.add(self.output);box.pack_start(scrolled, True, True, 0)
        self.connect('destroy', self.close)
        self.show_all()
        threading.Thread(target=self.load_id, daemon=True).start()

    def entry(self, grid, row, label, text):
        grid.attach(Gtk.Label(label=label, xalign=0), 0, row, 1, 1)
        field = Gtk.Entry(text=text, hexpand=True);grid.attach(field, 1, row, 1, 1);return field

    def log(self, text):
        buf = self.output.get_buffer();buf.insert(buf.get_end_iter(), text)
        if buf.get_char_count() > 100000:buf.delete(buf.get_start_iter(), buf.get_iter_at_offset(buf.get_char_count()-80000))
        return False

    def load_id(self):
        try:
            result = subprocess.check_output(PREFIX+['id'], text=True, timeout=20).strip()
            GLib.idle_add(self.identity.set_text, result)
        except Exception as e:GLib.idle_add(self.log, str(e)+'\n')

    def target(self):
        device, addr = self.device.get_text().strip(), self.address.get_text().strip()
        if len(device) != 64 or any(c not in '0123456789abcdef' for c in device.lower()):raise ValueError('请填写有效的 64 位设备 ID')
        if not addr: raise ValueError('请填写 IP 地址和端口')
        self.save();return [device, '--addr', addr]

    def save(self):
        data = dict(device=self.device.get_text(), address=self.address.get_text(), allow=self.allow.get_text(), port=self.port.get_text())
        CONFIG.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(mode='w', prefix='.connections-', dir=CONFIG.parent, delete=False) as stream:
            os.fchmod(stream.fileno(), 0o600);json.dump(data, stream);temp = stream.name
        os.replace(temp, CONFIG)

    def launch(self, args, on_exit=None):
        try:
            child = subprocess.Popen(PREFIX+args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            self.children.append(child)
            def read():
                while True:
                    chunk = child.stdout.read1(4096)
                    if not chunk:break
                    GLib.idle_add(self.log, chunk.decode('utf-8', errors='replace'))
                code = child.wait();GLib.idle_add(self.log, '已结束，退出码 %s\n' % code)
                if on_exit:GLib.idle_add(on_exit, child)
            threading.Thread(target=read, daemon=True).start()
            return child
        except Exception as e:self.log(str(e)+'\n')

    def connect_desktop(self, *_):
        try:
            args = ['view']+self.target()
            if self.readonly.get_active():args.append('--read-only')
            if not self.audio.get_active():args.append('--no-audio')
            if not self.clip.get_active():args.append('--no-clipboard')
            self.launch(args)
        except Exception as e:self.log(str(e)+'\n')

    def terminal(self, *_):
        try:
            target = self.target()
            terminal = shutil.which('gnome-terminal') or shutil.which('x-terminal-emulator')
            if not terminal:raise ValueError('请先安装 gnome-terminal 或其他终端模拟器')
            subprocess.Popen([terminal, '--' if pathlib.Path(terminal).name == 'gnome-terminal' else '-e']+PREFIX+['shell']+target, stdin=subprocess.DEVNULL)
        except Exception as e:self.log(str(e)+'\n')

    def execute(self, *_):
        try:self.launch(['exec']+self.target()+['--', self.command.get_text()])
        except Exception as e:self.log(str(e)+'\n')

    def toggle_host(self, *_):
        if self.host and self.host.poll() is None:
            self.host.send_signal(signal.SIGINT);return
        try:
            allowed = self.allow.get_text().replace(',', ' ').split()
            if not allowed:raise ValueError('先填写至少一个允许连接的主控设备 ID')
            args = ['host', '--port', str(int(self.port.get_text()))]
            for device in allowed:args += ['--allow', device]
            if self.host_readonly.get_active():args.append('--read-only')
            self.save();self.host = self.launch(args, self.host_ended)
            if self.host:self.host_button.set_label('停止接受连接')
        except Exception as e:self.log(str(e)+'\n')

    def host_ended(self, child):
        if self.host is child:self.host = None;self.host_button.set_label('开始接受连接')

    def scan(self, *_):
        def work():
            try:
                output = subprocess.check_output(PREFIX+['devices', '--scan', '2', '--json'], timeout=12, text=True)
                GLib.idle_add(self.found, json.loads(output))
            except Exception as e:GLib.idle_add(self.log, str(e)+'\n')
        threading.Thread(target=work, daemon=True).start()

    def found(self, devices):
        self.found_devices = devices;self.devices.remove_all()
        for device in devices:self.devices.append_text(device['name']+' — '+device['address'])
        self.log('发现 %d 台设备；选择后仍需对方授权本机 ID。\n' % len(devices))

    def selected(self, *_):
        index = self.devices.get_active()
        if index >= 0:
            device = self.found_devices[index];self.device.set_text(device['id']);self.address.set_text(device['address'])

    def close(self, *_):
        for child in self.children:
            if child.poll() is None:
                try:child.send_signal(signal.SIGINT)
                except ProcessLookupError:pass
        if Gtk.main_level():Gtk.main_quit()

if __name__ == '__main__':
    Window();Gtk.main()

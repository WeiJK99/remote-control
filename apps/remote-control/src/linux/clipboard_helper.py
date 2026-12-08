"""GTK clipboard bridge: bounded binary records [format u8][length u32 BE]."""
import os, struct, sys, threading
# XWayland clipboard bridges native GNOME selections; no desktop capture here.
if os.environ.get('WAYLAND_DISPLAY') and os.environ.get('DISPLAY'):
    os.environ['GDK_BACKEND'] = 'x11'
elif os.environ.get('WAYLAND_DISPLAY'):
    raise RuntimeError('Clipboard requires the desktop XWayland selection bridge; pure Wayland clipboard is not supported yet')
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, Gdk, GdkPixbuf, GLib
MAX = 64 << 20
clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
last = None
busy = False
owned_image = None

def send(fmt, data):
    global last
    if len(data) > MAX or (fmt, data) == last: return
    last = (fmt, data)
    sys.stdout.buffer.write(struct.pack('>BI', fmt, len(data)) + data)
    sys.stdout.buffer.flush()

def changed(*_):
    global busy
    if busy: return
    busy = True
    clipboard.request_targets(targets, None)

def targets(_clip, atoms, *_data):
    names = {atom.name() for atom in atoms or []}
    if names & {'UTF8_STRING', 'text/plain;charset=utf-8', 'text/plain', 'STRING'}:
        clipboard.request_text(text, None)
    elif 'image/png' in names:
        clipboard.request_contents(Gdk.Atom.intern('image/png', False), image, None)
    else:
        global busy
        busy = False

def text(_clip, value, _data):
    global busy
    busy = False
    if value is not None and len(value.encode()) <= 16 << 20: send(1, value.encode())

def image(_clip, selection, _data):
    global busy
    busy = False
    value = selection.get_data()
    if value: send(2, bytes(value))

def apply(fmt, data):
    global last, owned_image
    last = (fmt, data)
    if fmt == 1:
        clipboard.set_text(data.decode('utf-8'), -1)
    elif fmt == 2:
        loader = GdkPixbuf.PixbufLoader.new_with_type('png')
        loader.write(data); loader.close()
        owned_image = loader.get_pixbuf()
        if owned_image: clipboard.set_image(owned_image)
    return False

def read_exact(n):
    out = bytearray()
    while len(out) < n:
        b = sys.stdin.buffer.read(n-len(out))
        if not b: raise EOFError()
        out.extend(b)
    return bytes(out)

def read():
    try:
        while True:
            fmt, size = struct.unpack('>BI', read_exact(5))
            if size > MAX: raise ValueError('clipboard too large')
            data = read_exact(size)
            GLib.idle_add(apply, fmt, data)
    except EOFError: pass
    except Exception as e: print('Clipboard bridge:', e, file=sys.stderr)
    finally: GLib.idle_add(Gtk.main_quit)

clipboard.connect('owner-change', changed)
# Record initial selection to suppress it; only later user changes synchronize.
def baseline(_clip, value, _data):
    global last
    if value is not None: last = (1, value.encode())
    sys.stdout.buffer.write(struct.pack('>BI', 0, 0));sys.stdout.buffer.flush()
clipboard.request_text(baseline, None)
threading.Thread(target=read, daemon=True).start()
Gtk.main()

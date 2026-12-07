"""GTK viewer. stdin: Annex-B H.264; stdout: protocol input JSON only."""
import json
import sys
import threading
import gi
gi.require_version('Gtk', '3.0')
gi.require_version('Gst', '1.0')
gi.require_version('GstVideo', '1.0')
from gi.repository import Gtk, Gdk, GdkPixbuf, GLib, Gst, GstVideo


def event(message):
    print(json.dumps(message), flush=True)


class Viewer:
    def __init__(self):
        Gst.init(None)
        self.read_only = '--read-only' in sys.argv
        self.pending = None
        self.scheduled = False
        self.lock = threading.Lock()
        self.window = Gtk.Window(title='Remote Control — Linux')
        self.window.set_default_size(1280, 720)
        self.image = Gtk.Image()
        area = Gtk.EventBox()
        area.add(self.image)
        area.add_events(Gdk.EventMask.POINTER_MOTION_MASK | Gdk.EventMask.BUTTON_PRESS_MASK |
                        Gdk.EventMask.BUTTON_RELEASE_MASK | Gdk.EventMask.SCROLL_MASK |
                        Gdk.EventMask.SMOOTH_SCROLL_MASK)
        self.window.add(area)
        self.window.connect('destroy', self.close)
        self.window.connect('focus-out-event', lambda *_: event({'type': 'release'}))
        if not self.read_only:
            area.connect('motion-notify-event', self.motion)
            area.connect('button-press-event', self.button, True)
            area.connect('button-release-event', self.button, False)
            area.connect('scroll-event', self.scroll)
            self.window.connect('key-press-event', self.key, True)
            self.window.connect('key-release-event', self.key, False)
        self.pipeline = Gst.parse_launch(
            'appsrc name=source format=time is-live=true block=true max-bytes=4194304 '
            'caps=video/x-h264,stream-format=byte-stream ! h264parse ! '
            'avdec_h264 ! videoconvert ! video/x-raw,format=RGB ! '
            'appsink name=frames emit-signals=true sync=false max-buffers=1 drop=true')
        self.source = self.pipeline.get_by_name('source')
        self.pipeline.get_by_name('frames').connect('new-sample', self.sample)
        bus = self.pipeline.get_bus()
        bus.add_signal_watch()
        bus.connect('message::error', self.error)
        bus.connect('message::eos', lambda *_: self.close())
        self.pipeline.set_state(Gst.State.PLAYING)
        self.window.show_all()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        try:
            while True:
                chunk = sys.stdin.buffer.read1(65536)
                if not chunk:
                    break
                buffer = Gst.Buffer.new_allocate(None, len(chunk), None)
                buffer.fill(0, chunk)
                if self.source.emit('push-buffer', buffer) != Gst.FlowReturn.OK:
                    break
        except Exception as error:
            print('Viewer input:', error, file=sys.stderr)
        finally:
            self.source.emit('end-of-stream')

    def sample(self, sink):
        sample = sink.emit('pull-sample')
        if hasattr(GstVideo.VideoInfo, 'new_from_caps'):
            info = GstVideo.VideoInfo.new_from_caps(sample.get_caps())
        else:
            info = GstVideo.VideoInfo()
            if not info.from_caps(sample.get_caps()):
                raise RuntimeError('Invalid video caps')
        width, height, stride = info.width, info.height, info.stride[0]
        if not (0 < width <= 65535 and 0 < height <= 65535 and width * height * 3 <= 256 * 1024 * 1024):
            return Gst.FlowReturn.ERROR
        buffer = sample.get_buffer()
        ok, mapped = buffer.map(Gst.MapFlags.READ)
        if not ok:
            return Gst.FlowReturn.ERROR
        try:
            data = b''.join(mapped.data[row * stride:row * stride + width * 3] for row in range(height))
        finally:
            buffer.unmap(mapped)
        with self.lock:
            self.pending = (data, width, height)
            if not self.scheduled:
                self.scheduled = True
                GLib.idle_add(self.draw)
        return Gst.FlowReturn.OK

    def draw(self):
        with self.lock:
            frame, self.pending = self.pending, None
            self.scheduled = False
        if frame:
            data, width, height = frame
            box = self.window.get_allocation()
            scale = min(box.width / width, box.height / height)
            pixbuf = GdkPixbuf.Pixbuf.new_from_bytes(GLib.Bytes.new(data), GdkPixbuf.Colorspace.RGB,
                                                    False, 8, width, height, width * 3)
            self.image.set_from_pixbuf(pixbuf.scale_simple(max(1, int(width * scale)), max(1, int(height * scale)),
                                                         GdkPixbuf.InterpType.BILINEAR))
        return False

    def motion(self, _widget, motion):
        pixbuf = self.image.get_pixbuf()
        if not pixbuf:
            return False
        box = self.window.get_allocation()
        x = (motion.x - (box.width - pixbuf.get_width()) / 2) / max(1, pixbuf.get_width() - 1)
        y = (motion.y - (box.height - pixbuf.get_height()) / 2) / max(1, pixbuf.get_height() - 1)
        event({'type': 'move', 'x': round(max(0, min(1, x)) * 65535),
               'y': round(max(0, min(1, y)) * 65535)})
        return True

    def button(self, _widget, button, down):
        mapped = {1: 0, 2: 2, 3: 1, 8: 3, 9: 4}.get(button.button)
        if mapped is not None:
            self.motion(_widget, button)
            event({'type': 'button', 'button': mapped, 'down': down})
        return True

    def scroll(self, _widget, scroll):
        if scroll.direction == Gdk.ScrollDirection.SMOOTH:
            _, dx, dy = scroll.get_scroll_deltas()
            if dx:
                event({'type': 'wheel', 'horizontal': True, 'delta': round(dx * 120)})
            if dy:
                event({'type': 'wheel', 'horizontal': False, 'delta': round(-dy * 120)})
        else:
            horizontal = scroll.direction in (Gdk.ScrollDirection.LEFT, Gdk.ScrollDirection.RIGHT)
            positive = scroll.direction in (Gdk.ScrollDirection.UP, Gdk.ScrollDirection.RIGHT)
            event({'type': 'wheel', 'horizontal': horizontal, 'delta': 120 if positive else -120})
        return True

    def key(self, _widget, key, down):
        event({'type': 'key', 'evdev': int(key.hardware_keycode) - 8, 'down': down})
        return True

    def error(self, _bus, message):
        error, debug = message.parse_error()
        print('Viewer decode:', error, debug, file=sys.stderr)
        self.close()

    def close(self, *_args):
        event({'type': 'release'})
        self.pipeline.set_state(Gst.State.NULL)
        Gtk.main_quit()


if __name__ == '__main__':
    try:
        Viewer()
        Gtk.main()
    except Exception as error:
        print('Linux viewer:', error, file=sys.stderr)
        sys.exit(1)

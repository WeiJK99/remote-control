"""Private Portal/PipeWire helper. stdout carries framed RGB, stderr diagnostics."""
import json
import os
import struct
import sys
import threading
import uuid
import gi
gi.require_version('Gst', '1.0')
gi.require_version('GstVideo', '1.0')
from gi.repository import Gio, GLib, Gst, GstVideo
DEST = 'org.freedesktop.portal.Desktop'
ROOT = '/org/freedesktop/portal/desktop'
REMOTE = 'org.freedesktop.portal.RemoteDesktop'
SCREEN = 'org.freedesktop.portal.ScreenCast'
MAX_FRAME = 256 * 1024 * 1024

class Portal:
    def __init__(self, read_only):
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.session = None
        self.interface = SCREEN if read_only else REMOTE
        self.logical_size = None
        self.node = None
        self.read_only = read_only
        self.stopped = threading.Event()
        self.held_keys = set()
        self.held_buttons = set()
        self.input_lock = threading.Lock()
        self.loop = GLib.MainLoop()
        self.pipeline = None
        self.fd = None

    def call(self, interface, method, signature, arguments):
        return self.bus.call_sync(DEST, ROOT, interface, method,
                                  GLib.Variant(signature, arguments), None,
                                  Gio.DBusCallFlags.NONE, 15000, None)

    def request(self, interface, method, signature, arguments, options):
        token = 'rc_' + uuid.uuid4().hex
        options['handle_token'] = GLib.Variant('s', token)
        sender = self.bus.get_unique_name()[1:].replace('.', '_')
        path = ROOT + '/request/' + sender + '/' + token
        result = []
        loop = GLib.MainLoop()
        def response(_bus, _sender, _path, _interface, _signal, parameters):
            result.append(parameters.unpack())
            loop.quit()
        subscription = self.bus.signal_subscribe(DEST, 'org.freedesktop.portal.Request',
                                                  'Response', path, None,
                                                  Gio.DBusSignalFlags.NONE, response)
        def expire():
            loop.quit()
            return False
        timeout = GLib.timeout_add_seconds(90, expire)
        try:
            returned = self.call(interface, method, signature,
                                 tuple(arguments) + (options,)).unpack()[0]
            if returned != path:
                raise RuntimeError('Portal returned an unexpected request handle')
            if not result:
                loop.run()
            if not result:
                self.bus.call_sync(DEST, path, 'org.freedesktop.portal.Request',
                                   'Close', None, None, Gio.DBusCallFlags.NONE, 1000, None)
                raise TimeoutError('Portal authorization timed out')
            code, values = result[0]
            if code != 0:
                raise RuntimeError('Portal request cancelled or denied (response %s)' % code)
            return values
        finally:
            self.bus.signal_unsubscribe(subscription)
            GLib.source_remove(timeout)

    def authorize(self):
        result = self.request(self.interface, 'CreateSession', '(a{sv})', (),
                              {'session_handle_token': GLib.Variant('s', 'rc_' + uuid.uuid4().hex)})
        self.session = result['session_handle']
        self.bus.signal_subscribe(DEST, 'org.freedesktop.portal.Session', 'Closed',
                                  self.session, None, Gio.DBusSignalFlags.NONE,
                                  lambda *_args: self.stopped.set())
        if not self.read_only:
            self.request(REMOTE, 'SelectDevices', '(oa{sv})', (self.session,),
                         {'types': GLib.Variant('u', 3)})
        self.request(SCREEN, 'SelectSources', '(oa{sv})', (self.session,),
                     {'types': GLib.Variant('u', 1), 'multiple': GLib.Variant('b', False),
                      'cursor_mode': GLib.Variant('u', 2)})
        result = self.request(self.interface, 'Start', '(osa{sv})', (self.session, ''), {})
        streams = result.get('streams', [])
        if len(streams) != 1:
            raise RuntimeError('Portal must grant exactly one monitor stream')
        if not self.read_only and result.get('devices', 0) & 3 != 3:
            raise RuntimeError('Portal did not grant pointer and keyboard control')
        self.node = streams[0][0]
        self.logical_size = streams[0][1].get('logical_size', streams[0][1].get('size'))
        result, descriptors = self.bus.call_with_unix_fd_list_sync(
            DEST, ROOT, SCREEN, 'OpenPipeWireRemote', GLib.Variant('(oa{sv})', (self.session, {})),
            GLib.VariantType.new('(h)'), Gio.DBusCallFlags.NONE, 15000, None, None)
        self.fd = descriptors.get(result.unpack()[0])

    def start(self):
        self.authorize()
        Gst.init(None)
        self.pipeline = Gst.parse_launch(
            'pipewiresrc fd=%d path=%d do-timestamp=true ! videoconvert ! '
            'video/x-raw,format=RGB ! appsink name=frames sync=false max-buffers=2 drop=true' %
            (self.fd, self.node))
        if self.pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            raise RuntimeError('PipeWire capture could not start')
        threading.Thread(target=self.loop.run, daemon=True).start()
        threading.Thread(target=self.inputs, daemon=True).start()
        sink = self.pipeline.get_by_name('frames')
        while not self.stopped.is_set():
            sample = sink.emit('try-pull-sample', Gst.SECOND)
            if sample is None:
                error = self.pipeline.get_bus().pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS)
                if error:
                    raise RuntimeError('PipeWire stream ended: %s' % error.type)
                continue
            self.frame(sample)

    def frame(self, sample):
        if hasattr(GstVideo.VideoInfo, 'new_from_caps'):
            info = GstVideo.VideoInfo.new_from_caps(sample.get_caps())
        else:
            info = GstVideo.VideoInfo()
            if not info.from_caps(sample.get_caps()):
                raise RuntimeError('Invalid video caps')
        width, height, stride = info.width, info.height, info.stride[0]
        size = width * height * 3
        if self.logical_size is None:
            self.logical_size = (width, height)
        if not (0 < width <= 65535 and 0 < height <= 65535 and size <= MAX_FRAME
                and stride >= width * 3):
            raise RuntimeError('Invalid PipeWire dimensions or stride')
        buffer = sample.get_buffer()
        mapped, frame = buffer.map(Gst.MapFlags.READ)
        if not mapped:
            raise RuntimeError('Cannot map PipeWire frame')
        try:
            if len(frame.data) < stride * (height - 1) + width * 3:
                raise RuntimeError('Truncated PipeWire frame')
            rgb = b''.join(frame.data[row * stride:row * stride + width * 3]
                           for row in range(height))
        finally:
            buffer.unmap(frame)
        sys.stdout.buffer.write(struct.pack('>4sIII', b'RCFR', width, height, len(rgb)))
        sys.stdout.buffer.write(rgb)
        sys.stdout.buffer.flush()

    def notify(self, method, signature, values):
        self.call(REMOTE, method, signature, (self.session, {}) + tuple(values))

    def release(self):
        for key in list(self.held_keys):
            self.notify('NotifyKeyboardKeycode', '(oa{sv}iu)', (key, 0))
            self.held_keys.discard(key)
        for button in list(self.held_buttons):
            self.notify('NotifyPointerButton', '(oa{sv}iu)', (button, 0))
            self.held_buttons.discard(button)

    def inputs(self):
        try:
            for line in sys.stdin:
                if len(line) > 65536:
                    raise RuntimeError('Input message exceeds limit')
                message = json.loads(line)
                with self.input_lock:
                    kind = message['type']
                    if kind == 'release':
                        self.release()
                        continue
                    if self.read_only:
                        continue
                    if kind == 'move':
                        self.notify('NotifyPointerMotionAbsolute', '(oa{sv}udd)',
                                    (self.node, float(message['x']) * max(0, self.logical_size[0] - 1),
                                     float(message['y']) * max(0, self.logical_size[1] - 1)))
                    elif kind == 'delta':
                        self.notify('NotifyPointerMotion', '(oa{sv}dd)',
                                    (float(message['dx']), float(message['dy'])))
                    elif kind == 'key':
                        key = int(message['key'])
                        self.notify('NotifyKeyboardKeycode', '(oa{sv}iu)', (key, int(message['down'])))
                        (self.held_keys.add if message['down'] else self.held_keys.discard)(key)
                    elif kind == 'button':
                        button = int(message['button'])
                        self.notify('NotifyPointerButton', '(oa{sv}iu)', (button, int(message['down'])))
                        (self.held_buttons.add if message['down'] else self.held_buttons.discard)(button)
                    elif kind == 'wheel':
                        self.notify('NotifyPointerAxis', '(oa{sv}dd)', (float(message['dx']), float(message['dy'])))
                    elif kind == 'text':
                        for char in message['text']:
                            code = ord(char)
                            keysym = code if code < 256 else 0x01000000 | code
                            self.notify('NotifyKeyboardKeysym', '(oa{sv}iu)', (keysym, 1))
                            self.notify('NotifyKeyboardKeysym', '(oa{sv}iu)', (keysym, 0))
        except Exception as error:
            print('Portal input:', error, file=sys.stderr)
        finally:
            self.stopped.set()

    def close(self):
        self.stopped.set()
        try:
            with self.input_lock:
                self.release()
        except Exception:
            pass
        if self.pipeline:
            self.pipeline.set_state(Gst.State.NULL)
        if self.fd is not None:
            os.close(self.fd)
        if self.session:
            try:
                self.bus.call_sync(DEST, self.session, 'org.freedesktop.portal.Session',
                                   'Close', None, None, Gio.DBusCallFlags.NONE, 2000, None)
            except Exception:
                pass
        self.loop.quit()


def main():
    portal = Portal('--read-only' in sys.argv)
    try:
        portal.start()
    finally:
        portal.close()


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print('Wayland portal:', error, file=sys.stderr)
        sys.exit(1)

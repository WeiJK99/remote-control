#!/usr/bin/env python3
"""Private D-Bus integration tests. Run with dbus-run-session -- python3 ..."""
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
sys.dont_write_bytecode = True
import gi
from gi.repository import Gio, GLib
ROOT = '/org/freedesktop/portal/desktop'
DEST = 'org.freedesktop.portal.Desktop'
REMOTE = DEST.replace('Desktop', 'RemoteDesktop')
SCREEN = DEST.replace('Desktop', 'ScreenCast')


def server(directory):
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                  'RequestName', GLib.Variant('(su)', (DEST, 0)), None,
                  Gio.DBusCallFlags.NONE, 5000, None)
    methods = {
        REMOTE: {'CreateSession': ['a{sv}'], 'SelectDevices': ['o', 'a{sv}'],
                 'Start': ['o', 's', 'a{sv}'],
                 'NotifyPointerMotionAbsolute': ['o', 'a{sv}', 'u', 'd', 'd'],
                 'NotifyPointerMotion': ['o', 'a{sv}', 'd', 'd'],
                 'NotifyPointerButton': ['o', 'a{sv}', 'i', 'u'],
                 'NotifyPointerAxis': ['o', 'a{sv}', 'd', 'd'],
                 'NotifyKeyboardKeycode': ['o', 'a{sv}', 'i', 'u'],
                 'NotifyKeyboardKeysym': ['o', 'a{sv}', 'i', 'u']},
        SCREEN: {'CreateSession': ['a{sv}'], 'SelectSources': ['o', 'a{sv}'],
                 'Start': ['o', 's', 'a{sv}'], 'OpenPipeWireRemote': ['o', 'a{sv}']}}
    xml = '<node>'
    for interface, members in methods.items():
        xml += '<interface name="%s">' % interface
        for method, inputs in members.items():
            xml += '<method name="%s">' % method
            xml += ''.join('<arg type="%s" direction="in"/>' % kind for kind in inputs)
            if not method.startswith('Notify'):
                xml += '<arg type="%s" direction="out"/>' % ('h' if method == 'OpenPipeWireRemote' else 'o')
            xml += '</method>'
        xml += '</interface>'
    xml += '</node>'
    introspection = Gio.DBusNodeInfo.new_for_xml(xml)
    session_info = Gio.DBusNodeInfo.new_for_xml(
        '<node><interface name="org.freedesktop.portal.Session"><method name="Close"/></interface></node>')
    handles = []
    def call(_bus, sender, _path, interface, method, parameters, invocation):
        values = parameters.unpack()
        with open(Path(directory) / 'events.jsonl', 'a') as log:
            log.write(json.dumps([interface, method, values]) + '\n')
        if method.startswith('Notify') or method == 'Close':
            invocation.return_value(GLib.Variant('()', ()))
            return
        if method == 'OpenPipeWireRemote':
            descriptors = Gio.UnixFDList.new()
            descriptor = os.open('/dev/null', os.O_RDONLY)
            index = descriptors.append(descriptor)
            os.close(descriptor)
            invocation.return_value_with_unix_fd_list(GLib.Variant('(h)', (index,)), descriptors)
            return
        options = values[-1]
        path = ROOT + '/request/' + sender[1:].replace('.', '_') + '/' + options['handle_token']
        result = {}
        if method == 'CreateSession':
            session = ROOT + '/session/' + sender[1:].replace('.', '_') + '/' + options['session_handle_token']
            handles.append(bus.register_object(session, session_info.interfaces[0], call, None, None))
            result['session_handle'] = GLib.Variant('s', session)
        elif method == 'Start':
            result = {'devices': GLib.Variant('u', 3), 'streams': GLib.Variant('a(ua{sv})',
                      [(42, {'size': GLib.Variant('(ii)', (640, 360)),
                             'logical_size': GLib.Variant('(ii)', (320, 180))})])}
        code = 1 if (Path(directory) / 'deny').exists() else 0
        invocation.return_value(GLib.Variant('(o)', (path,)))
        def response():
            bus.emit_signal(None, path, 'org.freedesktop.portal.Request', 'Response',
                            GLib.Variant('(ua{sv})', (code, result)))
            return False
        GLib.timeout_add(10, response)
    for interface in introspection.interfaces:
        handles.append(bus.register_object(ROOT, interface, call, None, None))
    (Path(directory) / 'ready').touch()
    GLib.MainLoop().run()


def test():
    helper = Path(__file__).resolve().parents[2] / 'apps/remote-control/src/linux/portal_helper.py'
    spec = importlib.util.spec_from_file_location('portal_helper', helper)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    with tempfile.TemporaryDirectory(prefix='rc-portal-test-') as directory:
        mock = subprocess.Popen([sys.executable, __file__, '--server', directory])
        try:
            for _ in range(500):
                if (Path(directory) / 'ready').exists():
                    break
                assert mock.poll() is None, 'mock portal exited'
                time.sleep(0.01)
            assert (Path(directory) / 'ready').exists()
            portal = module.Portal(False)
            portal.authorize()
            assert portal.node == 42 and portal.logical_size == (320, 180)
            assert os.fstat(portal.fd)
            saved = sys.stdin
            sys.stdin = io.StringIO('\n'.join(json.dumps(item) for item in [
                {'type': 'move', 'x': 1.0, 'y': 0.0},
                {'type': 'key', 'key': 97, 'down': True},
                {'type': 'button', 'button': 272, 'down': True},
                {'type': 'wheel', 'dx': 0, 'dy': -15},
                {'type': 'text', 'text': '中'}, {'type': 'release'}]))
            try:
                portal.inputs()
            finally:
                sys.stdin = saved
                portal.close()
            before = (Path(directory) / 'events.jsonl').read_text().splitlines()
            view = module.Portal(True)
            view.authorize()
            view.close()
            after = (Path(directory) / 'events.jsonl').read_text().splitlines()[len(before):]
            assert all(json.loads(line)[0] != REMOTE for line in after)
            denied = module.Portal(False)
            (Path(directory) / 'deny').touch()
            try:
                denied.authorize()
                raise AssertionError('denied authorization was accepted')
            except RuntimeError as error:
                assert 'denied' in str(error)
            finally:
                denied.close()
            events = [json.loads(line) for line in before]
            keys = [values[-2:] for _, method, values in events if method == 'NotifyKeyboardKeycode']
            assert keys == [[97, 1], [97, 0]], keys
            moves = [values[-3:] for _, method, values in events if method == 'NotifyPointerMotionAbsolute']
            assert moves == [[42, 319.0, 0.0]], moves
            buttons = [values[-2:] for _, method, values in events if method == 'NotifyPointerButton']
            assert buttons == [[272, 1], [272, 0]], buttons
            assert any(method == 'Close' for _, method, _ in events)
            print('PASS: real D-Bus Portal requests, Unix FD transfer, scaled input, release, read-only and denial')
        finally:
            mock.terminate()
            mock.wait(timeout=5)


if __name__ == '__main__':
    if len(sys.argv) > 1 and sys.argv[1] == '--server':
        server(sys.argv[2])
    else:
        test()

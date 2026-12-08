#!/usr/bin/env python3
"""Drive the real GTK lobby against a real local host. Run inside Xvfb."""
import argparse, importlib.util, os, pathlib, re, signal, subprocess, sys, tempfile, time
sys.dont_write_bytecode=True
ROOT=pathlib.Path(__file__).resolve().parents[2]
import gi
gi.require_version('Gtk','3.0')
from gi.repository import Gtk,Gdk

def wait(check, seconds=15):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        while Gtk.events_pending():Gtk.main_iteration_do(False)
        value=check()
        if value:return value
        time.sleep(.03)
    raise RuntimeError('GUI test timed out')

def main():
    parser=argparse.ArgumentParser();parser.add_argument('--binary',default='target/debug/remote-control');parser.add_argument('--screenshot');args=parser.parse_args()
    binary=str(pathlib.Path(args.binary).resolve())
    with tempfile.TemporaryDirectory(prefix='rc-lobby-test-') as folder:
        root=pathlib.Path(folder);key=root/'viewer.key'
        os.environ['XDG_CONFIG_HOME']=str(root/'config')
        identity=subprocess.check_output([binary,'--key',str(key),'id'],text=True).strip()
        processes=[]
        spec=importlib.util.spec_from_file_location('desktop_smoke',ROOT/'.github/scripts/smoke-desktop.py')
        util=importlib.util.module_from_spec(spec);spec.loader.exec_module(util)
        source=util.display(processes)
        env=dict(os.environ,DISPLAY=source,XDG_SESSION_TYPE='x11');env.pop('WAYLAND_DISPLAY',None);env.pop('XAUTHORITY',None)
        log=(root/'host.log').open('w+')
        host=subprocess.Popen([binary,'--key',str(root/'host.key'),'host','--allow',identity,'--port','0','--no-lan','--no-audio','--no-clipboard','--backend','x11'],env=env,stdout=log,stderr=log);processes.append(host)
        window=None
        try:
            def address():
                log.seek(0);m=re.search(r'Linux host ([a-f0-9]+) on UDP ([0-9]+)',log.read());return m.groups() if m else None
            host_id,port=wait(address)
            saved=sys.argv;sys.argv=['lobby_helper',binary,str(key)]
            spec=importlib.util.spec_from_file_location('lobby_helper',ROOT/'apps/remote-control/src/linux/lobby_helper.py')
            module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
            sys.argv=saved
            window=module.Window()
            wait(lambda:window.identity.get_text()==identity)
            window.device.set_text(host_id);window.address.set_text('127.0.0.1:'+port)
            window.command.set_text("printf 'GUI_EXEC_OK'; exit 17");window.execute()
            def output():
                buf=window.output.get_buffer();return buf.get_text(buf.get_start_iter(),buf.get_end_iter(),True)
            wait(lambda:'GUI_EXEC_OK' in output() and '17' in output())
            window.audio.set_active(False);window.clip.set_active(False);window.connect_desktop()
            wait(lambda:'Linux FFmpeg H.264' in output(),20)
            assert module.CONFIG.exists()
            # Start/stop hosting through the graphical authorization form.
            window.allow.set_text(host_id);window.port.set_text('0');window.toggle_host()
            wait(lambda:window.host and window.host.poll() is None and 'Linux host '+identity in output())
            window.toggle_host();wait(lambda:window.host is None)
            if args.screenshot:
                window.present()
                wait(lambda:window.is_active(),3)
                painted=time.monotonic()+.8
                wait(lambda:time.monotonic()>painted,3)
                width,height=window.get_size()
                image=Gdk.pixbuf_get_from_window(window.get_window(),0,0,width,height)
                assert image and len(set(image.get_pixels()))>16, "window did not render"
                image.savev(args.screenshot,'png',[],[])
            print('PASS: GTK identity, saved target, remote exec, desktop connect, host authorization/start/stop')
        except Exception:
            if window:
                buf=window.output.get_buffer();print(buf.get_text(buf.get_start_iter(),buf.get_end_iter(),True),file=sys.stderr)
            log.seek(0);print(log.read(),file=sys.stderr);raise
        finally:
            if window:
                for child in window.children:
                    if child.poll() is None:child.send_signal(signal.SIGINT)
                for child in window.children:
                    try:child.wait(timeout=10)
                    except subprocess.TimeoutExpired:child.kill();child.wait()
                window.destroy()
            for process in reversed(processes):
                if process.poll() is None:process.terminate();process.wait(timeout=10)
            log.close()

if __name__=='__main__':main()

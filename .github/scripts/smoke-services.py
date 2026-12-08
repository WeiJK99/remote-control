#!/usr/bin/env python3
"""Real encrypted terminal, clipboard and audio against isolated X11/PulseAudio."""
import argparse, importlib.util, math, os, pathlib, re, selectors, signal, struct, subprocess, sys, tempfile, threading, time
sys.dont_write_bytecode = True
ROOT = pathlib.Path(__file__).resolve().parents[2]


def wait(check, seconds=15):
    end = time.monotonic()+seconds
    while time.monotonic()<end:
        value=check()
        if value:return value
        time.sleep(.05)
    raise RuntimeError('service test condition timed out')


def pulse(root, name, processes, logs):
    folder=root/name;folder.mkdir(mode=0o700)
    sock=folder/'native'
    log=(folder/'pulse.log').open('w+');logs.append(log)
    env=dict(os.environ, HOME=str(root/'home'), XDG_CONFIG_HOME=str(root/'config'),
             XDG_RUNTIME_DIR=str(folder), PULSE_SERVER='unix:'+str(sock))
    child=subprocess.Popen(['dbus-run-session','--','pulseaudio','-n','--daemonize=no','--exit-idle-time=-1','--use-pid-file=no','--disable-shm=true',
        '--load=module-native-protocol-unix socket='+str(sock)+' auth-anonymous=1',
        '--load=module-null-sink sink_name=rc_test rate=48000 channels=2'],env=env,stdout=log,stderr=log,start_new_session=True)
    child.rc_group=True
    processes.append(child)
    def ready():
        assert child.poll() is None, (folder/'pulse.log').read_text()
        return subprocess.run(['pactl','info'],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL).returncode==0
    wait(ready)
    return env


def bridge(env, processes):
    helper=(ROOT/'apps/remote-control/src/linux/clipboard_helper.py').read_text()
    child=subprocess.Popen(['python3','-u','-c',helper],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
    processes.append(child);assert get_clip(child)==(0,b'');return child


def set_clip(child, fmt, value):
    child.stdin.write(struct.pack('>BI',fmt,len(value))+value);child.stdin.flush()


def read_exact(pipe, count, timeout=12):
    end=time.monotonic()+timeout;data=bytearray()
    while len(data)<count:
        left=end-time.monotonic()
        if left<=0:raise RuntimeError('clipboard read timed out')
        import select
        if not select.select([pipe],[],[],left)[0]:continue
        part=os.read(pipe.fileno(), count-len(data))
        if not part:raise RuntimeError('clipboard bridge ended')
        data.extend(part)
    return bytes(data)


def get_clip(child):
    fmt,size=struct.unpack('>BI',read_exact(child.stdout,5))
    assert size<=64<<20
    return fmt,read_exact(child.stdout,size)


def main():
    parser=argparse.ArgumentParser();parser.add_argument('--binary',default='target/debug/remote-control');args=parser.parse_args()
    binary=str(pathlib.Path(args.binary).resolve());processes=[];logs=[]
    spec=importlib.util.spec_from_file_location('desktop_smoke',ROOT/'.github/scripts/smoke-desktop.py')
    util=importlib.util.module_from_spec(spec);spec.loader.exec_module(util)
    with tempfile.TemporaryDirectory(prefix='rc-services-test-') as folder:
      root=pathlib.Path(folder)
      try:
        (root/"home").mkdir()
        source,target=util.display(processes),util.display(processes)
        source_env=pulse(root,'source-audio',processes,logs);target_env=pulse(root,'target-audio',processes,logs)
        for env,display in [(source_env,source),(target_env,target)]:
            env.update(NO_AT_BRIDGE='1',DISPLAY=display,XDG_SESSION_TYPE='x11',XDG_CONFIG_HOME=str(root/'config'),HOME=str(root/'home'),SHELL='/bin/bash')
            env.pop('WAYLAND_DISPLAY',None);env.pop('XAUTHORITY',None)
        key=root/'viewer.key'
        identity=subprocess.check_output([binary,'--key',str(key),'id'],env=target_env,text=True).strip()
        host_log=(root/'host.log').open('w+');logs.append(host_log)
        host=subprocess.Popen([binary,'--key',str(root/'host.key'),'host','--allow',identity,'--port','0','--no-lan','--backend','x11'],env=source_env,stdout=host_log,stderr=host_log);processes.append(host)
        def address():
            assert host.poll() is None
            host_log.seek(0);m=re.search(r'Linux host ([a-f0-9]+) on UDP ([0-9]+)',host_log.read());return m.groups() if m else None
        host_id,port=wait(address);target_args=[host_id,'--addr','127.0.0.1:'+port]
        def command(text, data=b'', cwd=None, timeout=15):
            return subprocess.run([binary,'--key',str(key),'exec']+target_args+(['--cwd',cwd] if cwd else [])+['--',text],env=target_env,input=data,capture_output=True,timeout=timeout)
        blocked=root/'unauthorized-ran'
        stranger=subprocess.run([binary,'--key',str(root/'stranger.key'),'exec']+target_args+['--','touch '+str(blocked)],env=target_env,input=b'',capture_output=True,timeout=15)
        assert stranger.returncode!=0 and not blocked.exists(), stranger
        print('PASS: unauthorized terminal rejected without executing command',flush=True)
        result=command("printf '中文:'; cat; printf 'stderr_ok' >&2; exit 7",b'stdin_ok',folder)
        assert result.returncode==7 and result.stdout=='中文:stdin_ok'.encode() and result.stderr==b'stderr_ok',(result.returncode,result.stdout,result.stderr)
        result=subprocess.run([binary,'--key',str(key),'shell']+target_args,env=target_env,input=b"printf 'PTY_OK:'; tty; stty size; exit 0\n",capture_output=True,timeout=15)
        assert result.returncode==0 and b'PTY_OK:' in result.stdout and b'/dev/pts/' in result.stdout,result
        pidfile=root/'child.pid'
        long=subprocess.Popen([binary,'--key',str(key),'exec']+target_args+['--',"sleep 120 & echo $! > '"+str(pidfile)+"'; wait"],env=target_env,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.PIPE);processes.append(long)
        wait(pidfile.exists);child_pid=int(pidfile.read_text());long.terminate();long.wait(timeout=10)
        def child_ended():
            try:return pathlib.Path('/proc/%d/stat'%child_pid).read_text().split()[2]=='Z'
            except FileNotFoundError:return True
        wait(child_ended)
        print('PASS: encrypted exec stdout/stderr, UTF-8, stdin EOF, exit code, PTY and disconnect cleanup',flush=True)
        tone=subprocess.Popen(['pacat','--playback','--raw','--format=float32le','--rate=48000','--channels=2','--latency-msec=40'],env=source_env,stdin=subprocess.PIPE,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL);processes.append(tone)
        def feed():
            data=b''.join(struct.pack('<ff',.25*math.sin(2*math.pi*440*i/48000),.25*math.sin(2*math.pi*660*i/48000)) for i in range(4800))
            try:
                while tone.poll() is None:tone.stdin.write(data);tone.stdin.flush()
            except (OSError,ValueError):pass
        threading.Thread(target=feed,daemon=True).start()
        for lossless in (False,True):
            log=(root/('view-lossless.log' if lossless else 'view-opus.log')).open('w+');logs.append(log)
            viewer=subprocess.Popen([binary,'--key',str(key),'view']+target_args+(['--lossless-audio'] if lossless else []),env=target_env,stdin=subprocess.DEVNULL,stdout=log,stderr=log);processes.append(viewer)
            def connected():
                assert viewer.poll() is None
                log.seek(0);return 'Linux FFmpeg H.264' in log.read()
            wait(connected,20)
            if not lossless:
                def clip_ready():
                    log.seek(0);host_log.seek(0)
                    return 'Clipboard ready' in log.read() and 'Clipboard ready' in host_log.read()
                wait(clip_ready,20)
                left,right=bridge(source_env,processes),bridge(target_env,processes);time.sleep(.6)
                a='来自 Linux 主控的剪贴板 Ω'.encode();set_clip(right,1,a);assert get_clip(left)==(1,a)
                b='来自 Linux 被控的回复 🌍'.encode();set_clip(left,1,b);assert get_clip(right)==(1,b)
                # A real PNG selection is decoded and re-encoded by GTK.
                pngfile=root/'clip-image.png'
                subprocess.run([binary,'snapshot','--output',str(pngfile)],env=source_env,check=True,capture_output=True)
                png=pngfile.read_bytes()
                set_clip(left,2,png);fmt,received=get_clip(right);assert fmt==2 and received[:8]==b'\x89PNG\r\n\x1a\n'
                for child in (left,right):child.terminate();child.wait(timeout=5)
                print('PASS: bidirectional encrypted UTF-8 and PNG clipboard',flush=True)
            record=subprocess.Popen(['parec','--record','--raw','--device=rc_test.monitor','--format=s16le','--rate=48000','--channels=2','--latency-msec=30'],env=target_env,stdout=subprocess.PIPE,stderr=subprocess.PIPE);processes.append(record)
            import select
            received=bytearray();deadline=time.monotonic()+6
            while time.monotonic()<deadline:
                assert viewer.poll() is None
                if select.select([record.stdout],[],[],.1)[0]:received.extend(os.read(record.stdout.fileno(),65536))
            record.terminate();record.wait(timeout=5)
            samples=[x[0]/32768 for x in struct.iter_unpack('<h',received[:len(received)//2*2])]
            # Include silence at startup but require substantial actual playback energy.
            rms=math.sqrt(sum(x*x for x in samples)/max(1,len(samples)))
            assert len(samples)>48000 and rms>.04, ('lossless' if lossless else 'opus',len(samples),rms)
            viewer.send_signal(signal.SIGINT);viewer.wait(timeout=10);assert viewer.returncode==0
            time.sleep(.3)
            print('PASS: %s monitor capture -> encrypted network -> decoded playback RMS %.3f'%('PCM24' if lossless else 'Opus',rms),flush=True)
        host.send_signal(signal.SIGINT);host.wait(timeout=10);assert host.returncode==0
        # Reuse the host identity and test that even an allowed device cannot
        # start processes when the host forces read-only access.
        host_log=(root/'readonly-host.log').open('w+');logs.append(host_log)
        host=subprocess.Popen([binary,'--key',str(root/'host.key'),'host','--allow',identity,'--port','0','--no-lan','--backend','x11','--read-only'],env=source_env,stdout=host_log,stderr=host_log);processes.append(host)
        host_id,port=wait(address);target_args=[host_id,'--addr','127.0.0.1:'+port]
        blocked=root/'readonly-ran';result=command('touch '+str(blocked))
        assert result.returncode!=0 and not blocked.exists(),result
        print('PASS: read-only host rejects terminal for an authorized device',flush=True)
        host.send_signal(signal.SIGINT);host.wait(timeout=10);assert host.returncode==0
      except Exception:
        for path in root.rglob('*.log'):
            print(str(path)+':\n'+path.read_text()[-6000:],file=sys.stderr)
        raise
      finally:
        for process in reversed(processes):
            if process.poll() is None:
                if getattr(process,'rc_group',False):os.killpg(process.pid,signal.SIGTERM)
                else:process.terminate()
                try:process.wait(timeout=5)
                except subprocess.TimeoutExpired:process.kill();process.wait(timeout=5)
        for log in logs:log.close()

if __name__=='__main__':main()

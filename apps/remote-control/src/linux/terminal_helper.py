"""Supervise one Linux shell/process. Private framed pipes match rc/term/1."""
import errno, fcntl, json, os, pty, selectors, signal, struct, subprocess, sys, termios
MAX = 1 << 20
child = None

def stop(*_):
    if child is not None:
        try: os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError: pass
        child.wait()
    raise SystemExit(0)

def write(kind, data=b''):
    sys.stdout.buffer.write(struct.pack('>BI', kind, len(data)) + data)
    sys.stdout.buffer.flush()

def main():
    global child
    config = json.loads(sys.argv[1])
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    shell = os.environ.get('SHELL', '/bin/bash')
    if not os.path.isabs(shell) or not os.access(shell, os.X_OK): shell = '/bin/bash'
    cwd = os.path.expanduser(config.get('cwd') or '~')
    interactive = config['shell']
    env = dict(os.environ, TERM='xterm-256color', COLORTERM='truecolor')
    sel = selectors.DefaultSelector()
    if interactive:
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', config['rows'], config['cols'], 0, 0))
        def setup():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)
        child = subprocess.Popen([shell, '-i'], stdin=slave, stdout=slave, stderr=slave, cwd=cwd, env=env, preexec_fn=setup)
        os.close(slave)
        output = master
        sel.register(master, selectors.EVENT_READ, 20)
        input_fd = master
    else:
        child = subprocess.Popen([shell, '-c', config['text']], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.PIPE, cwd=cwd, env=env, start_new_session=True)
        input_fd = child.stdin.fileno()
        sel.register(child.stdout, selectors.EVENT_READ, 20)
        sel.register(child.stderr, selectors.EVENT_READ, 21)
    sel.register(sys.stdin.buffer, selectors.EVENT_READ, 10)
    os.set_blocking(input_fd, False)
    input_buffer = bytearray()
    pending = bytearray()
    eof = False
    while True:
        for key, _ in sel.select(0.02):
            fd = key.fd
            try: data = os.read(fd, 65536)
            except OSError as e:
                if e.errno != errno.EIO: raise
                data = b''
            if key.data != 10:
                if data: write(key.data, data)
                else: sel.unregister(key.fileobj)
                continue
            if not data: stop()
            input_buffer.extend(data)
            while len(input_buffer) >= 5:
                kind, length = struct.unpack('>BI', input_buffer[:5])
                if length > MAX: raise ValueError('input frame too large')
                if len(input_buffer) < 5 + length: break
                body = bytes(input_buffer[5:5+length]); del input_buffer[:5+length]
                if kind == 10:
                    if len(pending) + len(body) > MAX: raise ValueError('terminal input backlog exceeded')
                    pending.extend(body)
                elif kind == 11:
                    if interactive: pending.extend(b'\x04')
                    else: eof = True
                elif kind == 12 and interactive and len(body) == 4:
                    cols, rows = struct.unpack('>HH', body)
                    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack('HHHH', max(1, min(rows, 1000)), max(1, min(cols, 1000)), 0, 0))
        if pending:
            try:
                n = os.write(input_fd, pending); del pending[:n]
            except BlockingIOError: pass
            except (BrokenPipeError, OSError): pending.clear()
        if eof and not pending and child.stdin and not child.stdin.closed: child.stdin.close()
        if child.poll() is not None and not any(k.data in (20, 21) for k in sel.get_map().values()): break
    code = child.wait()
    # Children must not retain a shell or open descriptors after the session.
    try: os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError: pass
    write(22, struct.pack('>I', code if code >= 0 else 128 - code))

if __name__ == '__main__':
    try: main()
    except Exception as e:
        write(21, (str(e)+'\n').encode()); write(22, struct.pack('>I', 1))
    finally:
        if child is not None and child.poll() is None:
            try: os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError: pass
            child.wait()

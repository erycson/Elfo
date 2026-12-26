# Throwaway: runs a program that fills a tmpfs past the limit, and shows what the killer saw when it lived.
import collections, os, shutil, subprocess, sys, threading, time
root = os.path.abspath('target/hogs'); os.makedirs(root + '/ctx', exist_ok=True)
shutil.copy('fixtures/alpine/busybox', root + '/ctx/busybox')
open(root + '/ctx/Dockerfile', 'w', newline='\n').write('FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nRUN ["/bin/busybox","--install","-s","/bin"]\nENV PATH=/bin\n')
env = dict(os.environ, ELFO_HOME=root + '/home', LOADER_TRACE='1')
EACH = float(sys.argv[1]) if len(sys.argv) > 1 else 480
def run(*a): return subprocess.run([exe, *a], capture_output=True, text=True, errors='replace', env=env, stdin=subprocess.DEVNULL, timeout=120, creationflags=0x08000000)
def hog(where, load):
    s = f'exec dd if=/dev/zero of={where}/big bs=1M count=200 2>/dev/null'
    while time.time() < LAST:
        o = run('run', '--rm', '-m', '64m', '--tmpfs', '/t', '--shm-size', '1g', 'bb:1', 'sh', '-c', s)
        with lock:
            seen[where, o.returncode] += 1
            if o.returncode != 137 and shown[0] < 4:
                shown[0] += 1
                lines = [l[:400] for l in o.stderr.splitlines() if 'HOG' in l or 'oom k' in l or 'exit' in l or 'syscall 231' in l]
                print(f'=== {where} ended {o.returncode}, {len(lines)} lines'); print('\n'.join(lines[-70:]), flush=True)
def spin():
    p = subprocess.Popen([sys.executable, '-c', f'import time\nwhile time.time() < {LAST}: pass'], creationflags=0x08000000); p.wait()
def work():
    while time.time() < LAST:
        run('run', '--rm', '-m', '64m', 'bb:1', 'sh', '-c', 'dd if=/dev/urandom of=/big bs=1M count=200 2>/dev/null; sha256sum /big')
for exe in ('target/release/elfo.exe', '../new/target/release/elfo.exe'):
  exe = os.path.abspath(exe); LAST = time.time() + EACH
  print(exe, run('build', '-t', 'bb:1', root + '/ctx').returncode, flush=True)
  seen = collections.Counter(); shown = [0]; lock = threading.Lock()
  threads = [threading.Thread(target=hog, args=(w, 0)) for w in ('/t', '/dev/shm')] + [threading.Thread(target=work)] + [threading.Thread(target=spin) for _ in range(6)]
  [t.start() for t in threads]; [t.join() for t in threads]
  for k, v in seen.items(): print(k, v)

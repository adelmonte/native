import os,socket,time
open('/run/t/notifier.runs','a').write('x\n')
a=os.environ.get('NOTIFY_SOCKET')
open('/run/t/notifier.sock','w').write(str(a))
time.sleep(0.5)
if a:
    s=socket.socket(socket.AF_UNIX,socket.SOCK_DGRAM); s.connect('\0'+a[1:] if a[0]=='@' else a); s.send(b'READY=1')
time.sleep(1000)

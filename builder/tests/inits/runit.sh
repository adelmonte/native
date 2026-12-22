INIT=runit; . $W/rt/common.sh
mkdir -p /run/runit /run/svc; cp -r /etc/sv/inst@ /etc/sv/inst@a1
for s in base worker plain filer afterfiler notifier forker quitter giveup crasher stopper forkstopper loopstop stubborn inst@a1; do ln -s /etc/sv/$s /run/svc/; done
export SVDIR=/run/svc; env --default-signal runsvdir -P /run/svc >/run/runsvdir.log 2>&1 &
stop() { sv stop $1 >/dev/null; }; reload() { sv reload $1 >/dev/null; }
SETTLE=12 checks; sv status /run/svc/*; cat /run/runsvdir.log | tail; ls /etc/sv/worker/ -la
sv stop base; ok "oneshot's stop command" 'grep -q "base down" /run/t/order'

INIT=dinit; . $W/rt/common.sh
mkdir -p /etc/dinit.d/boot.d; for s in worker plain filer afterfiler notifier forker quitter giveup crasher stopper forkstopper loopstop stubborn; do : >/etc/dinit.d/boot.d/$s; done
printf 'type=internal\nwaits-for.d=boot.d\nwaits-for: inst@a1\n' >/etc/dinit.d/boot
dinitcheck=$(dinit-check worker plain filer forker inst@a1 2>&1); echo "dinit-check: $dinitcheck"
env --default-signal dinit -s -p /run/dctl -l /run/dinit.log >/run/dinit.out 2>&1 & 
export DINIT_SOCKET_PATH=/run/dctl
stop() { dinitctl stop --force $1 >/dev/null; }
reload() { case $1 in plain) dinitctl signal USR1 $1;; *) dinitctl signal HUP $1;; esac >/dev/null; }
checks; dinitctl list; cat /run/dinit.log | tail -20
dinitctl stop --force base; sleep 1; ok "oneshot's stop command" 'grep -q "base down" /run/t/order'

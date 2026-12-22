INIT=s6; . $W/rt/common.sh
raw=$(s6-rc-compile /run/raw /usr/share/s6-rc/sources 2>&1) && echo "  ok    plain s6-rc-compile takes the sources $raw" || echo "  FAIL raw compile: $raw"
export PATH=$PATH:$W/rt/init-boot
mkdir -p /run/service; env --default-signal s6-svscan /run/service >/run/svscan.log 2>&1 & sleep 1
s6-services enable worker plain filer afterfiler notifier forker quitter giveup crasher stopper forkstopper loopstop stubborn inst@a1 || echo FAIL enable
s6-rc-init -c /etc/s6-rc/compiled/current /run/service
s6-rc -v2 -u -t 30000 change default 2>&1 | tail -30
stop() { s6-rc -d change $1; }; reload() { s6-svc -l /dev/null 2>/dev/null; s6-rc reload $1 2>/dev/null || s6-svc -h /run/service/$1; }
checks; s6-rc -a list; tail /run/svscan.log
s6-rc -d change base; ok "oneshot's stop command" 'grep -q "base down" /run/t/order'
s6-services disable crasher giveup && ok "disable, live update" '! s6-rc -a list | grep -q crasher'

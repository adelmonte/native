INIT=openrc; sed -i "s/^nice = 5/nice = 19/" $W/rt/toml/worker.toml; . $W/rt/common.sh
rm -rf /etc/runlevels; mkdir -p /etc/runlevels/{sysinit,boot,default,shutdown} /run/openrc; ln -s inst@ /etc/init.d/inst@a1
echo 'rc_logger="NO"' >>/etc/rc.conf; mkdir -p /var/log /var/cache/rc /var/run 2>/dev/null
for s in worker plain filer afterfiler notifier forker quitter giveup crasher stopper forkstopper loopstop stubborn inst@a1; do rc-update add $s default >/dev/null; done
openrc sysinit 2>&1 | tail -3; openrc boot 2>&1 | tail -3; openrc default 2>&1 | tail -40
stop() { rc-service $1 stop >/dev/null 2>&1; }; reload() { rc-service $1 reload >/dev/null; }
SETTLE=16 checks; rc-status -a 2>&1 | tail -40
rc-service base stop; ok "oneshot's stop command" 'grep -q "base down" /run/t/order'

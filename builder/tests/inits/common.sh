mkdir -p /run/t; chmod 1777 /run/t; cp $W/rt/probe $W/rt/notifier.py /run/t/; chmod 755 /run/t/*; : >/run/t/order; chmod 666 /run/t/order
PB=$W/package-build
for f in $W/rt/toml/*.toml; do $PB services $f / --init $INIT --config /dev/null >/dev/null; done
ok() { if eval "$2" >/dev/null 2>&1; then echo "  ok    $1"; else echo "  FAIL  $1   [$2]"; fi; }
alive() { kill -0 $(cat /run/t/$1) 2>/dev/null; }
wait_for() { for i in $(seq 100); do eval "$1" >/dev/null 2>&1 && return; sleep 0.1; done; return 1; }
checks() {
	wait_for '[ -s /run/t/plain.pid ]'; sleep ${SETTLE:-6}
	echo "order: $(tr '\n' ';' </run/t/order)"; cat /run/t/worker.seen; cat /run/t/plain.seen
	ok "argv" '[ "$(sed -n 1,2p /run/t/worker.seen)" = "$(printf "argv:<two words><it'"'"'s><\$HOME \"q\" \\\\ %%i><line one\n  line two\ttab><>")" ]'
	ok "user, groups" 'grep -q "^id: 65534 65534 65534$" /run/t/worker.seen'
	ok "limits and nice (over the harness's 19)" 'grep -q "nofile: 777" /run/t/worker.seen'
	ok "env" 'grep -qF "ONE=<a  \$b '"'c'"'>" /run/t/worker.seen'
	ok "order: base, worker, plain" '[ "$(grep -nx "base up" /run/t/order | cut -d: -f1)" -lt "$(grep -nx "worker start" /run/t/order | cut -d: -f1)" ]'
	ok "plain: group and directory" 'grep -q "^id: 0 $(getent group daemon | cut -d: -f3) " /run/t/plain.seen && grep -q "cwd: /usr$" /run/t/plain.seen'
	ok "ready by file waited for" 'grep -q "filer was ready" /run/t/order'
	ok "notify: running, socket $(cat /run/t/notifier.sock)" '[ "$(wc -l </run/t/notifier.runs)" = 1 ]'
	ok "clean exit isn't restarted ($(wc -l </run/t/quitter.runs) runs)" '[ "$(wc -l </run/t/quitter.runs)" = 1 ]'
	ok "give-up-codes ($(wc -l </run/t/giveup.runs) runs)" '[ "$(wc -l </run/t/giveup.runs)" = 1 ]'
	ok "restart-limit 3 ($(wc -l </run/t/crasher.runs) runs)" '[ "$(wc -l </run/t/crasher.runs)" = 4 ]'
	ok "template instance" 'grep -qF "<x a1 y>" /run/t/inst-a1.seen'
	old=$(cat /run/t/worker.pid); kill -9 $old; wait_for "[ \$(cat /run/t/worker.pid) != $old ]"; sleep 2
	ok "restarted after kill -9" "[ \$(cat /run/t/worker.pid) != $old ] && alive worker.pid"
	reload worker; sleep 0.5; ok "reload HUP" 'grep -q HUP /run/t/worker.sig'
	reload plain; sleep 0.5; ok "reload USR1" 'grep -q USR1 /run/t/plain.sig'
	c=$(cat /run/t/forker.pid); ok "forking daemon runs" "kill -0 $c"; stop forker; sleep 1.5; ok "forking daemon stops" "! kill -0 $c"
	c=$(cat /run/t/plain.child); stop plain; sleep 1; ok "stop: plain and its child gone" "! alive plain.pid && ! kill -0 $c"
	ok "a crash with a stop command ($(wc -l </run/t/loopstop.runs) runs, limit 3)" '[ "$(wc -l </run/t/loopstop.runs)" = 4 ] && [ ! -e /run/t/loopstop.stop ]'
	reload stopper; sleep 0.5; ok "reload HUP, with a stop command" 'grep -q HUP /run/t/stopper.sig && alive stopper.pid'
	old=$(cat /run/t/stopper.pid); kill -9 $old; wait_for "[ \$(cat /run/t/stopper.pid) != $old ]"; sleep 1
	ok "restarted after kill -9, without the stop command" "[ \$(cat /run/t/stopper.pid) != $old ] && alive stopper.pid && [ ! -e /run/t/stopper.stop ]"
	for s in stopper forkstopper; do
		c=$(cat /run/t/$s.pid) n=$(wc -l </run/t/$s.runs); stop $s; sleep 3
		ok "$s: its command, to the end, with its pid ($(tr '\n' ' ' </run/t/$s.stop))" "[ \"\$(cat /run/t/$s.stop)\" = \"\$(printf 'stop $c\ncleared')\" ] && ! kill -0 $c && [ \$(wc -l </run/t/$s.runs) = $n ]"
	done
	# runit has no timeout of its own.
	[ $INIT = runit ] || { c=$(cat /run/t/stubborn.pid); stop stubborn; sleep 4; ok "killed when its command doesn't stop it" "! kill -0 $c && [ \$(cat /run/t/stubborn.pid) = $c ]"; }
	stop worker; sleep 1; ok "stop with INT" 'grep -q INT /run/t/worker.sig && ! alive worker.pid'
}

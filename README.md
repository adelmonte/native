# native

A package manager for systems whose packages are built by
[buildbot](https://github.com/adelmonte/buildbot). One CLI for installing, removing,
updating and asking questions about packages, with notes on why each package
is there, a full history of every change, undo, and config files that
merge instead of piling up beside yours.

It installs `.native.tar.zst` packages and runs their hooks and install
scripts, from buildbot's repo. Its database is `/var/lib/native/native.db`.

## Commands

```
native update [-n]              refresh, upgrade, take same-version rebuilds
native refresh                  check the repos for updates without installing
native install <pkg|file>...    from the repo, or package files from disk
                                 a package the build server's tree has but hasn't published is
                                 asked for there, and installed by the update that finds it;
                                 one only the official tree has, the server takes from it first
native waiting                  what was asked for and isn't published yet, and where each stands
native first <pkg>              have the build server build it before everything else waiting
native cancel <pkg>...          call off its build on the server, and stop waiting for it
native remove <pkg>...          [--cascade] [--purge] [--keep-deps]
native undo                     reverse the last transaction
native downgrade <pkg> [ver]    an older cached version, held there
native hold [<pkg> [why]]       keep a package at its version; no args lists holds
native unhold <pkg>
native clean [--keep N]         cached packages, keeping installed and N older versions
native search [words] [-q]      the repos, and what the official tree has that they don't

native list [--explicit|--deps|--orphans|--noted|--unnoted|--foreign|--upgradable]
native mark <pkg>... --dep|--explicit
native check [<pkg>] [--full]   installed files against the packages
native info <pkg>               details, note, who needs it
native why <pkg>                your note, and the chain of packages that pulled it in
native note <pkg> "text"        attach a note; `--clear` removes it
native files <pkg>
native owns <path|command>
native history [<pkg>] [-n N]

native diff [<path>]            your config files against the package defaults

native sandbox <pkg>...         install as apps, each in its own sandbox
native unsandbox <app>...       back onto the system; `--delete` removes them
native run <app> [args]
native sandboxed                list what's sandboxed
native allow <app> <permission> [value]
native deny <app> <permission> [value]
native reset <app>              permissions back to native's defaults
```

`-n` shows the plan and stops. `--root <dir>` acts on a system installed
under another directory. `native <command> --help` and `man native` have
every option; [SANDBOX.md](SANDBOX.md) covers sandboxed apps.

## Config files

A package's config files (its `backup` list) go to `/usr/share/defaults/`.
The copy in `/etc` is yours: it's created from the default on first install
and follows the default on upgrades as long as you haven't changed it.

Once you have changed it, an upgrade whose default changed too merges the
default's changes into your copy when they don't touch the same lines; your
copy as it was stays beside it as `<file>.bak`. When they do touch the same
lines, yours is left exactly as it is and native says so. `merge_configs =
false` turns the merging off: yours is then never written to. `native diff`
shows your files against the defaults at any time.

## Safety

- Every file is checked for conflicts before anything changes, and written
  under a temporary name, then renamed into place.
- Ctrl-C and a closed terminal don't interrupt a commit. A transaction cut
  short by a crash or power loss is finished by the next one.
- Repo databases and packages are checked against buildbot's signing key
  (`native-keyring` installs it).
- Installing by name never goes backwards; `downgrade` does that on purpose.

## Configuration

`/etc/native.toml`.

```toml
protect = ["glibc", "bash", "native", "init-sv"]  # never removed without --force
hold = []            # never upgraded
skip = []            # paths never written
keep = []            # paths never replaced once present
merge_configs = true # a config you and its package both changed: merge when no lines collide
downloads = 8
prefer = []          # taken when several packages provide a dependency
# lists of build files, one or several: search shows what no repo has, install asks the build server for it
# (unset or "": none; native-install writes the official tree's, and the hub's submissions commented out)
tree_index = ["https://git.nativelinux.io/native/tree/raw/master/index.toml"]
never = []           # packages native acts as if no repo has, even as a dependency

services = ["/usr/lib/supervisor", "/etc/supervisor", "/etc/schedule-daemon"]

[[repos]]
name = "buildbot"
server = "http://buildbot.lan:8081/buildbot/buildbot"

# The buildbot command's settings when builds run on another machine.
[buildbot]
server = "user@buildbot.lan"
remote_command = "sudo buildbot"
```

Repos are read in the order given: the first that has a package is where it
installs from. Sandboxed apps install from the same repos.

## Without systemd

native keeps systemd off the system and fits packages made for it:

- **`never`** lists packages native acts as if no repo has, even as a
  dependency (patterns; a later `"!name"` takes a name back out).
  **`[stand_in]`** maps dependencies onto the packages that meet them here
  (`"systemd-libs" = ["libudev", "libelogind"]`). A package that needs a
  `never` package with no stand-in is refused, and native says why.
- **Install scripts and hooks** that call `systemctl`, `systemd-sysusers`,
  `systemd-tmpfiles`, `systemd-hwdb` or `systemd-detect-virt` get stand-ins
  while they run: the sysusers and tmpfiles calls go to esysusers and
  etmpfiles, and systemctl does nothing.
- **Daemons with only a systemd unit** aren't installed: when a package's
  unit runs a program that none of its service files or jobs (under
  `services`) does, native stops before changing anything and names it.
  Patch its package.build in buildbot to ship a service or leave the unit out; buildbot
  refuses to build such a package too. Units the installed version already
  has are left alone.

## Building packages

`package-build` is the builder that takes makepkg's place: a program and
package of its own (`builder/` in this repository), separate from `native`.
It reads the same build files (`package.build`). What it does:

```
package-build info [dir]    what a build file says: its fields, then each package's own
                            (or, given a package file, what that says of itself)
package-build fetch [dir]   fetch the sources and check them against the checksums and keys
package-build sums [dir]    fetch the sources and print the checksum arrays they give
package-build build [dir]   fetch and check, lay the sources out, run prepare(), build(),
                            check() and each package function, tidy what they installed
                            and pack each package into <name>-<version>-<arch>.native.tar.zst
package-build busnames <dir>  the names bus-daemon gets for a package's files in dir, and the services
                            made to start them: printed, or written there (--write NAME)
package-build services <file.toml> [dir]
                            the files other inits get from an init-sv service file: printed,
                            or written under dir (--init NAME for one init, --user for a user's service)
```

`--sources DIR` is where fetched sources are kept, `--work DIR` where the
build happens, `--out DIR` where the package files go, `--offline` downloads
nothing, `--no-check` leaves check() out, `--list` prints every file of each
built package. `--only build` stops after check() and `--only package` does
the rest on what that left; with `--as-root` the package functions run as the
caller is. The two are for a build server that runs the first half as its
build user and the second as root over a range of ids it set up itself.

A build file is bash, so reading it runs it: in a sandbox with the system
read-only, no network and an empty /tmp. Its functions run in a sandbox too:
the system read-only, only the work directory writable (`--no-sandbox` when
whatever runs the builder already confines the build). The package functions
run as root over a private range of user ids, so what they install can belong
to any user or group without fakeroot; that takes a line for you in
`/etc/subuid` and `/etc/subgid` (`name:100000:65536`).

A build file can offer **choices**: parts it can be built with or without.

```sh
choices=('x11: run on an X server too'      # off unless asked for
         '+vaapi: decode video on the GPU') # + is on unless asked otherwise
depends=(glibc wayland $(pick x11 'libx11 libxcb'))

build() {
  meson setup build $(pick x11 -Dx11=enabled -Dx11=disabled)
  if with vaapi; then ...; fi
}
```

`pick NAME ON [OFF]` gives the words for with it or without it, and `with NAME`
is a test. Dependencies go through `pick` or stand outside the functions, so
that they are known before the build. `package-build build --choose "x11 -vaapi"`
builds with X11 and without VA-API; `$CHOICES` and `choices` in
`/etc/package-build.toml` say it for every package that has such a choice. The
package's `package.toml` records what was on (`choices` under `[build]`).

The compiler flags and the defaults a build file's `options` turn on or off
are the `[build]` section of `/etc/package-build.toml`:

```toml
[build]
cflags = "-march=x86-64 -mtune=generic -O2 -pipe …"
cxxflags = "…"
ldflags = "…"
ltoflags = "-flto=auto"
makeflags = "-j16"
options = ["strip", "docs", "!libtool", "!staticlibs", "emptydirs", "zipman", "purge", "!debug", "lto"]
choices = []           # what packages are built with or without, where a build file offers it: ["x11", "-pulse"]
compress_level = 19    # zstd, 1 to 22: higher packs smaller and slower; unpacking stays fast
debug_packages = false # true: a package built with options=(debug) also gives <name>-debug (its symbols, under usr/lib/debug)
checks = true          # warn about files in odd places, small files naming the build directory, a missing license
compress_threads = 0   # 0: every CPU
service_inits = []     # other inits to make a package's service files for: "dinit", "openrc", "runit", "s6", "systemd"; none by default
bus_names = true       # names for bus-daemon and services to start them, made from a package's files for dbus-daemon

[build.env]            # more variables for the build steps
GOFLAGS = "-buildmode=pie"
```

What `options` control once the package functions have run: `strip`
(programs and libraries lose their symbols), `zipman` (man and info pages are
gzipped), `purge` (the files named in `purge` go), `docs`, `libtool`,
`staticlibs` and `emptydirs` (off: documentation, `.la` files, a static
library beside its shared one, and empty directories go). `lto` and `debug`
add their flags to the build, and `ccache` puts ccache's compilers first in
PATH. With `debug_packages`, a package built with
the `debug` option also gives `<name>-debug`, with its symbols.

### First builds, for packages that need each other

When two packages each need the other to be built, one of them has to be built
without it once. Its build file says what it can do without:

```bash
bootstrap_without=(harfbuzz)   # names from depends, makedepends or checkdepends, without a version
build() {
    ((BOOTSTRAP)) && opts=(-Dharfbuzz=disabled)
    …
}
```

`package-build build --bootstrap` makes that first build: those names are left
out of its dependencies, `check()` and what only it needs are left out too,
and `BOOTSTRAP` is 1 (0 in any other build; it isn't exported to the programs
the functions run). With `--only`, both halves take the option. `package-build
info` prints `bootstrap_without`, and `info --bootstrap` the dependencies as a
first build has them.

The package has the same name, version and file name as the finished one, and
says `bootstrap = true` in its `package.toml`; `package-build info FILE`
prints that. The full build then replaces it like any rebuild of the same
version: `native update` takes one when its build date is another, and a first
build is dated a second early so that this holds with a fixed
`SOURCE_DATE_EPOCH` too.

### Names for bus-daemon

bus-daemon reads no XML. When a package has a policy for dbus-daemon, in
`/usr/share/dbus-1/system.d` or `/etc/dbus-1/system.d`, `package-build` makes
`/usr/share/bus-daemon/system.d/NAME.toml` from it: who may own each name, who
may call it, and the service that starts it on demand, where the package has
one. What bus-daemon's rules can't say (prefixes, paths, who is at the console,
single methods for a group) is left out so that less is allowed, and named in a
comment.

dbus-daemon starts a program when its name is called, by
`/usr/share/dbus-1/system-services`; bus-daemon has init-sv start a service.
Where the package has none that runs the same, `package-build` makes one from
that file's `Exec` and `User`, in `/usr/lib/supervisor`, named as its systemd
unit or else as the name on the bus. It says at the top what it was made from.
Nothing enables it: it's started when the name is called, and a program that
ends isn't started again until the next call. The other inits get no file for
it; dbus-daemon starts these there.

A session bus needs no list of who may take a name, so there only the start
is made: for each name in `/usr/share/dbus-1/services` whose file has an
`Exec`, `/usr/share/bus-daemon/session.d/<package>.toml` names the user
service to start, one of the package's own that runs the same program, or
one made from that `Exec` in `/usr/lib/supervisor/user`. A name whose file
starts nothing itself (`Exec=/bin/false` with a systemd unit) is left out and
said so in a comment; the names bus-daemon's own `session.toml` has are left
to it.

`options=('!busnames')` turns all of it off for one package, and a package
with a file of its own in `/usr/share/bus-daemon/system.d` or `session.d`
keeps it and gets nothing made for that bus.

### Services for every init

A service is written once, as init-sv's TOML. When a package holds one, in
`/usr/lib/supervisor` or `/etc/supervisor` (or their `user` directory),
`package-build` can make the files for dinit, OpenRC, runit, s6 and systemd
from it. It makes them only for the inits `service_inits` names, none by
default: a machine's packages hold only its own init's files, and a build
server for a machine with another init names that one (native-install sets it).

`service_inits` chooses the inits, and `options=('!services')` in a build file
turns it off for one package. A file the package already has at one of these
paths stays as it is, and that init is left out for that service. A service
file that can't be read, or has a key init-sv doesn't know, stops the build
with its name.

| Init | Where | Why there |
|---|---|---|
| dinit | `/usr/lib/dinit.d/NAME`, a user's in `/usr/lib/dinit.d/user` | One of dinit's own default directories (its `/lib/dinit.d`); `/etc/dinit.d` comes first, for your own |
| OpenRC | `/etc/init.d/NAME`, a user's in `/etc/user/init.d` | Where OpenRC looks |
| runit | `/etc/sv/NAME/`, a user's in `/etc/user/sv` | runit has no place of its own for services that aren't enabled; Void and Debian use this one |
| s6 | `/usr/share/s6-rc/sources/NAME/`, a user's in `/usr/share/s6-rc/user-sources` | What s6-rc's manual proposes for packages, with `/etc/s6-rc/sources` for your own |
| systemd | `/usr/lib/systemd/system/NAME.service`, a user's in `/usr/lib/systemd/user`; `NAME.socket` beside it for `listen` | Where packages put units |

The ones under `/etc` are config files (`backup`), so an update keeps your
changes to them. runit writes in a service's directory while it runs, so
`supervise` there is a link into `/run/runit`.

A service that needs another starts without it when it isn't installed. A
template (`getty@.toml`) gives one file, `getty` for dinit and `getty@` for
the others. Every file says at its top what its init does differently, for the
keys the service sets and for init-sv's defaults:

A daemon's `stop` command finds the program's process ID in `$MAINPID` under
each of them, as with init-sv. dinit doesn't give one, so there the script that
starts the program writes it to `/run/dinit-NAME.pid`; for a `forking` service
it comes from the `pidfile`. The command runs when the service is stopped, not
after a crash.

A unit the package brings itself wins, also under another name: when upstream's
`polkit.service` starts the program of the service `polkitd`, `polkitd.service`
is only a link to it. `needs = ["early"]` and the names of other boot steps
are left out, systemd has done those before any ordinary service; `dbus`,
`network`, `udev-settle` and `elogind` become systemd's `dbus.socket`,
`network.target` (`network-online.target` when it's needed or wanted),
`systemd-udev-settle.service` and `systemd-logind.service`.

| Key | dinit | OpenRC | runit | s6 | systemd |
|---|---|---|---|---|---|
| `description` | same | same | same | same | same |
| `type` | same | same | `oneshot`: approximated (runit only has daemons: after its command it sleeps, so that it counts as up); `forking`: approximated (a shell stays in its place and follows the process in the pidfile) | `forking`: approximated (a shell stays in its place and follows the process in the pidfile) | same |
| `run` | same | same | same | same | same |
| `stop` | same | approximated (for a daemon, supervise-daemon starts the program again when the command goes on for longer than restart-delay after it has ended; that one gets the signal) | approximated (for a daemon, runit doesn't take note that the program has ended before the command has) | approximated (for a daemon, a shell stays in its place and runs it when s6 says TERM; when it fails, the stop signal follows) | approximated (for a daemon, the stop signal follows as soon as the command ends) |
| `pidfile` | same | same | approximated (the process in it isn't runit's own child) | approximated (the process in it isn't s6's own child) | same |
| `needs` | approximated (one that isn't installed doesn't keep this one from starting) | approximated (one that isn't installed doesn't keep this one from starting) | approximated (waited for when it's enabled; it isn't started otherwise, and stopping it doesn't stop this one) | approximated (one outside this package is in wants.d/needs: s6-services makes it a dependency when it's there) | approximated (one from another package that isn't installed doesn't keep this one from starting) |
| `wants` | same | same | approximated (waited for when it's enabled; it isn't started otherwise) | approximated (s6-rc has no weak dependencies: in wants.d, and s6-services makes one that is enabled a dependency) | same |
| `after` | same | same | approximated (waited for when it's enabled) | approximated (s6-rc has no weak dependencies: in wants.d, and s6-services makes one that is enabled a dependency) | same |
| `restart` | `on-failure`: approximated (after a crash dinit also restarts the services that need this one) | `on-failure`: approximated (supervise-daemon also restarts it after a clean exit); `never`: approximated (started without a supervisor) | `never`: approximated (taken down when it ends, sv up starts it again); `on-failure`: approximated (taken down after a clean exit) | same | `on-failure`: approximated (an end by HUP, INT, TERM or PIPE isn't a failure to systemd); `always`: approximated (for a oneshot only after a failure) |
| `restart-delay` | same | same | same | same | same |
| `restart-limit` | same | same | left out (runit tries for ever) | same | same |
| `ready` | `notify`: approximated (dinit doesn't know sd_notify, so it counts as ready once started); `fd`: approximated (the message has to end in a newline) | `fd`: approximated (the message has to end in a newline); `notify`: approximated (only READY=1 is understood) | `notify`: approximated (runit doesn't know sd_notify, so it counts as ready once started); `fd`: approximated (sv start and the services that need it look for the message in a file); `file`: approximated (sv start and the services that need it look for the file) | `fd`: approximated (the message has to end in a newline); `notify`: approximated (only READY=1 is understood) | `fd`: approximated (bash waits for the message and tells systemd); `file`: approximated (a shell looks for it) |
| `start-timeout` | same | approximated (OpenRC waits without a limit for a program that says when it's ready) | left out (sv has its own (sv -w)) | approximated (s6-rc then counts it as failed, and doesn't stop it) | same |
| `stop-timeout` | same | same | left out (sv has its own: sv -w &lt;seconds> force-stop kills it) | same | same |
| `stop-signal` | same | same | same | same | same |
| `user` | same | same | same | same | same |
| `group` | same | same | same | same | same |
| `working-dir` | same | same | same | same | same |
| `env` | same | same | same | same | same |
| `env-file` | same | same | same | same | approximated (a line that starts with export is left out, and a backslash takes the next character as it is) |
| `log` | `syslog`: approximated (kept in memory instead (dinitctl catlog)); `file`: approximated (in /var/log/dinit-&lt;name>.log, or ~/.dinit-&lt;name>.log for a user's; it isn't rotated) | `file`: approximated (in /var/log/&lt;name>.log, or ~/.&lt;name>.log for a user's; it isn't rotated) | `file`: approximated (in /var/log/&lt;name>.log, or ~/.&lt;name>.log for a user's; it isn't rotated) | `file`: approximated (in /var/log/&lt;name>.log, or ~/.&lt;name>.log for a user's; it isn't rotated) | `syslog`: approximated (in the journal); `file`: approximated (in /var/log/&lt;name>.log, or ~/.&lt;name>.log for a user's; it isn't rotated) |
| `max-open-files` | same | same | same | same | same |
| `max-processes` | approximated (counted per user, not for the service) | same | approximated (counted per user, not for the service) | approximated (counted per user, not for the service) | same |
| `nice` | same | same | same | same | same |
| `login-line` | same | left out (the login record stays until the next login) | same | left out (the login record stays until the next login) | same |
| `console` | same | approximated (for a daemon left out, there is no console to hold) | approximated (it gets the console, without waiting for another that has it) | approximated (it gets the console, without waiting for another that has it) | same |
| `stop-children` | `true`: approximated (reaches the process group only, not a child that left it) | `true`: approximated (reaches the process group only, not a child that left it) | `true`: approximated (reaches the process group only, not a child that left it) | `true`: approximated (reaches the process group only, not a child that left it) | same |
| `provides` | approximated (dinit has no other names: put a service of that name in /etc/dinit.d, with type = internal and depends-on: this one) | same | approximated (runit has no other names: link the service directory under that name) | approximated (in the file provides, which s6-services reads; s6-rc has no other names) | same |
| `give-up-codes` | left out (it is restarted up to the limit) | left out (it is restarted up to the limit) | same | same | same |
| `restart-delay-max` | left out (the delay stays the same) | approximated (the delay grows by a step each time, it doesn't double) | left out (the delay stays the same) | left out (the delay stays the same) | approximated (the delay only starts over when the service is started by hand) |
| `watchdog` | left out | left out | left out | left out | same |
| `reload-signal` | approximated (dinit has no reload: dinitctl signal &lt;signal> &lt;name>) | same | same | same | same |
| `memory-max` | left out | same | left out | left out | same |
| `cpu-weight` | left out | same | left out | left out | same |
| `out-of-memory` | left out | left out | left out | left out | same |
| `listen` | approximated (only a single socket file is opened by dinit; others are left to the program) | left out (the program has to open its sockets itself) | left out (the program has to open its sockets itself) | left out (the program has to open its sockets itself) | same |
| `on-demand` | left out (it starts at boot) | left out (it starts at boot) | left out (it starts at boot) | left out (it starts at boot) | same |
| `listen-mode` | approximated (for the socket file dinit opens) | left out (with listen) | left out (with listen) | left out (with listen) | same |
| `listen-group` | approximated (for the socket file dinit opens) | left out (with listen) | left out (with listen) | left out (with listen) | same |

`builder/tests/inits` has the test that runs the made files under each of the
first four inits, in a namespace without root. systemd's units were only checked
against its documentation (257) and the parser in its source.

## Building native

```sh
cd packaging && package-build build .
```

The database lives at `/var/lib/native/native.db` (override with `--db` or `NATIVE_DB`).

## License

GPL-3.0-or-later

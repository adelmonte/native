# native

A package manager for systems whose packages are built by
[forge](https://github.com/adelmonte/forge). One CLI for installing, removing,
updating and asking questions about packages, with notes on why each package
is there, a full history of every change, undo, and config files that
merge instead of piling up beside yours.

It takes pacman's place: it installs the same `.pkg.tar.zst` packages and
runs the same ALPM hooks and install scripts, from forge's repo. Its own
database is `/var/lib/native/native.db`; nothing of pacman's is kept or
needed. `makepkg` keeps working: the `makepkg` package asks native wherever
it used to ask pacman.

## Commands

```
native update [-n]              refresh, upgrade, take same-version rebuilds
native refresh                  check the repos for updates without installing
native install <pkg|file>...    from the repo, or package files from disk
native remove <pkg>...          [--cascade] [--purge] [--keep-deps]
native undo                     reverse the last transaction
native downgrade <pkg> [ver]    an older cached version, held there
native hold [<pkg> [why]]       keep a package at its version; no args lists holds
native unhold <pkg>
native clean [--keep N]         cached packages, keeping installed and N older versions
native search [words] [-q]

native list [--explicit|--deps|--orphans|--noted|--unnoted|--foreign|--prebuilt|--upgradable]
native mark <pkg>... --dep|--explicit
native check [<pkg>] [--full]   installed files against the packages
native info <pkg>               details, note, who needs it
native why <pkg>                your note, and the chain of packages that pulled it in
native note <pkg> "text"        attach a note; `--clear` removes it
native files <pkg>
native owns <path|command>
native history [<pkg>] [-n N]

native diff [<path>]            your config files against the package defaults
native prebuilt [<pkg>...]      keep packages as the distro's binaries; no args lists them
native unprebuilt <pkg>...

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
- Repo databases and packages are checked against forge's signing key, and
  upstream packages against the distros' (`native-keyring` installs both).
- Installing by name never goes backwards; `downgrade` does that on purpose.

## Configuration

`/etc/native.toml`.

```toml
protect = ["glibc", "bash", "native", "init-sv"]  # never removed without --force
hold = []            # never upgraded
skip = []            # paths never written (NoExtract)
keep = []            # paths never replaced once present (NoUpgrade)
merge_configs = true # a config you and its package both changed: merge when no lines collide
downloads = 8
prefer = []          # taken when several packages provide a dependency
apps_from_forge = [] # sandboxed apps whose roots take forge's builds only ("*": all)

services = ["/usr/lib/supervisor", "/etc/supervisor", "/etc/schedule-daemon"]

[[repos]]
name = "forge"
server = "http://forge.lan:8081/forge"

# The distro repos: the ones forge builds against (its upstream.toml, fetched
# on every refresh), each through this machine's mirrorlist for its distro.
upstream_from = "forge"

[mirrorlists]
arch = "/etc/pacman.d/mirrorlist"
artix = "/etc/pacman.d/mirrorlist-artix"

# The forge command's settings when builds run on another machine.
[forge]
server = "user@forge.lan"
remote_command = "sudo forge"
```

The distro repos are for what forge doesn't build yet and for sandboxed
apps. Without `upstream_from`, list them yourself, in order:

```toml
[[upstream]]
name = "extra"
distro = "arch"      # or mirrorlist = "/etc/pacman.d/mirrorlist"
```

A repo marked `sandboxed = true` (in forge's list or yours) is fetched, but
only sandboxed apps install from it; the system never sees its packages.

## Arch and Artix packages

Packages from the distro repos are made for systemd and the usual inits.
native fits them to this system:

- **Rules** ship in `/usr/share/native/compat.toml`. `never` lists packages
  native acts as if no repo has, even as a dependency: systemd, other inits
  and their per-service packages. `stand_in` maps dependencies onto the
  packages that meet them here (`systemd-libs` → `libudev` + `libelogind`).
  A package that needs systemd itself is refused, and native says why.
  `/etc/native.toml` adds to both lists: `"!name"` in its `never` takes a name
  back out, and its stand-ins replace the shipped ones.
- **Install scripts and hooks** that call `systemctl`, `systemd-sysusers`,
  `systemd-tmpfiles`, `systemd-hwdb` or `systemd-detect-virt` get stand-ins
  while they run: the sysusers and tmpfiles calls go to esysusers and
  etmpfiles, and systemctl does nothing.
- **Daemons with only a systemd unit** aren't installed: when a package's
  unit runs a program that none of its service files or jobs (under
  `services`) does, native stops before changing anything and names it.
  Patch the PKGBUILD in forge to ship a service or leave the unit out; forge
  refuses to build such a package too. Units the installed version already
  has are left alone.

## Building packages

`native-build` is the builder that takes makepkg's place, a program and
package of its own (`builder/` in this repository). It reads the same build
files (`PKGBUILD`). `native build` is `native-build build`. What it does:

```
native-build info [dir]     what a build file says: its fields, then each package's own
native-build fetch [dir]    fetch the sources and check them against the checksums and keys
native-build sums [dir]     fetch the sources and print the checksum arrays they give
native-build build [dir]    fetch and check, lay the sources out, run prepare(), build(),
                            check() and each package function, tidy what they installed
                            and pack each package into <name>-<version>-<arch>.pkg.tar.zst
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

The compiler flags and the defaults a build file's `options` turn on or off
are the `[build]` section of `/etc/native.toml`:

```toml
[build]
cflags = "-march=x86-64 -mtune=generic -O2 -pipe …"
cxxflags = "…"
ldflags = "…"
ltoflags = "-flto=auto"
makeflags = "-j16"
options = ["strip", "docs", "!libtool", "!staticlibs", "emptydirs", "zipman", "purge", "!debug", "lto"]

[build.env]            # more variables for the build steps
GOFLAGS = "-buildmode=pie"
```

What `options` control once the package functions have run: `strip`
(programs and libraries lose their symbols), `zipman` (man and info pages are
gzipped), `purge` (the files named in `purge` go), `docs`, `libtool`,
`staticlibs` and `emptydirs` (off: documentation, `.la` files, a static
library beside its shared one, and empty directories go). `lto` and `debug`
add their flags to the build, and `ccache` puts ccache's compilers first in
PATH. Not done yet: the separate `-debug` package a
build file's `debug` option asks for, and running `pkgver()`.

## Building native

```sh
cd packaging && makepkg
```

The database lives at `/var/lib/native/native.db` (override with `--db` or `NATIVE_DB`).

## License

GPL-3.0-or-later

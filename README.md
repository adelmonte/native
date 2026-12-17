# native

A package manager for systems whose packages are built by
[forge](https://github.com/adelmonte/forge). One CLI for installing, removing,
updating and asking questions about packages, with notes on why each package
is there, a full history of every change, undo, and no `.pacnew` files.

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

## Config files without .pacnew

A package's config files (its `backup` list) go to `/usr/share/defaults/`.
The copy in `/etc` is yours: it's created from the default on first install,
follows the default on upgrades as long as you haven't changed it, and is
never overwritten once you have. `native diff` shows what you changed, and
when a package's default moves on under your changes, native says so.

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

## Building

```sh
cd packaging && makepkg
```

The database lives at `/var/lib/native/native.db` (override with `--db` or `NATIVE_DB`).

## License

GPL-3.0-or-later

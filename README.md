# native

A package manager for systems whose packages are built by
[forge](https://github.com/adelmonte/forge). One CLI for installing, removing,
updating and asking questions about packages, with notes on why each package
is there, a full history of every change, undo, and no `.pacnew` files.

It replaces pacman. It installs the same `.pkg.tar.zst` packages and runs
the same ALPM hooks and install scripts, from forge's repo and, for what
forge doesn't build, the distro repos. `makepkg` keeps working: the
`makepkg` package asks native wherever it used to ask pacman.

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

native list [--explicit|--deps|--orphans|--noted|--unnoted|--foreign|--upgradable]
native mark <pkg>... --dep|--explicit
native missing <dep>...         which dependencies nothing installed satisfies
native check [<pkg>] [--full]   installed files against the packages
native info <pkg>               details, note, who needs it
native why <pkg>                your note, and the chain of packages that pulled it in
native note <pkg> "text"        attach a note; `--clear` removes it
native files <pkg>
native owns <path>
native history [<pkg>] [-n N]

native diff [<path>]            your config files against the package defaults
native defaults                 defaults for packages installed before native
native import-pacman-conf       print pacman.conf as native.toml
native import                   take over a system pacman installed (once)
```

`-n` shows the plan and stops. `--root <dir>` acts on a system installed
under another directory.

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

`/etc/native.toml`; `native import-pacman-conf` writes one from
`/etc/pacman.conf`.

```toml
protect = ["glibc", "bash", "native", "init-sv"]  # never removed without --force
hold = []            # never upgraded
skip = []            # paths never written (NoExtract)
keep = []            # paths never replaced once present (NoUpgrade)
downloads = 8

[[repos]]
name = "forge"
server = "http://forge.lan:8081/forge"
```

## Moving a pacman system over

1. Install native, then `native import-pacman-conf > /etc/native.toml` and
   check it.
2. `native import` reads pacman's database and log into native's, along
   with the install scripts native needs for later removals.
3. Move your own hooks from `/etc/pacman.d/hooks` to `/etc/native/hooks`.
4. `native update` with forge's repo listing `makepkg`, `native-keyring` and
   `native-base`: they replace pacman, the distro keyrings and `base`.
5. Archive `/var/lib/pacman`, `/etc/pacman.conf` and `/etc/pacman.d/gnupg`,
   then delete them. The mirrorlists in `/etc/pacman.d` stay; native reads
   them.

## Building

```sh
cd packaging && makepkg
```

The database lives at `/var/lib/native/native.db` (override with `--db` or `NATIVE_DB`).

## License

GPL-3.0-or-later

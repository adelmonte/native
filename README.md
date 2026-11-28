# native

A package manager for systems whose packages are built by
[forge](https://github.com/adelmonte/forge). One CLI for installing, removing,
updating and asking questions about packages, with notes on why each package
is there and a full history of every change.

Early days: native currently mirrors pacman's database into its own and answers
questions about it. Installing is still pacman's job. See [PLAN.md](PLAN.md)
for where it's going.

## Commands

```
native sync                     mirror pacman's database (the pacman hook does this)
native list [--explicit|--deps|--orphans|--noted|--unnoted]
native info <pkg>               details, note, who needs it
native why <pkg>                your note, and the chain of packages that pulled it in
native note <pkg> "text"        attach a note; `native note <pkg>` shows it, `--clear` removes it
native files <pkg>
native owns <path>
native history [<pkg>] [-n N]   installs, upgrades and removals, newest first
```

The first `native sync` also reads `/var/log/pacman.log`, so the history reaches
back before native was installed.

## Install

```sh
cargo build --release
sudo install -Dm755 target/release/native /usr/bin/native
sudo install -Dm644 contrib/native-sync.hook /usr/share/libalpm/hooks/native-sync.hook
sudo native sync
```

The database lives at `/var/lib/native/native.db` (override with `--db` or `NATIVE_DB`).

## License

GPL-3.0-or-later

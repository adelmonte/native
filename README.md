# spm

A package manager for systems whose packages are built by
[forge](https://github.com/adelmonte/forge). One CLI for installing, removing,
updating and asking questions about packages, with notes on why each package
is there and a full history of every change.

Early days: spm currently mirrors pacman's database into its own and answers
questions about it. Installing is still pacman's job. See [PLAN.md](PLAN.md)
for where it's going.

## Commands

```
spm sync                     mirror pacman's database (the pacman hook does this)
spm list [--explicit|--deps|--orphans|--noted|--unnoted]
spm info <pkg>               details, note, who needs it
spm why <pkg>                your note, and the chain of packages that pulled it in
spm note <pkg> "text"        attach a note; `spm note <pkg>` shows it, `--clear` removes it
spm files <pkg>
spm owns <path>
spm history [<pkg>] [-n N]   installs, upgrades and removals, newest first
```

The first `spm sync` also reads `/var/log/pacman.log`, so the history reaches
back before spm was installed.

## Install

```sh
cargo build --release
sudo install -Dm755 target/release/spm /usr/bin/spm
sudo install -Dm644 contrib/spm-sync.hook /usr/share/libalpm/hooks/spm-sync.hook
sudo spm sync
```

The database lives at `/var/lib/spm/spm.db` (override with `--db` or `SPM_DB`).

## License

GPL-3.0-or-later

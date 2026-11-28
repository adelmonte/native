# native: plan

One tool that replaces pacman, yay and the forge client on Native Linux.
Packages are built by forge (from source, tuned, signed) and installed by native.
This file is the plan. It changes as decisions are made.

## Decisions so far

- **Name:** `native`, after Native Linux: the command, `/etc/native.toml`,
  `/var/lib/native`. The bash SPM (`spm-arch` in the AUR, /usr/bin/spm) stays
  as it is for Arch users and is developed separately; the two don't share
  files or names, so both can be installed during the switch.
- **Language:** Rust. A new program, not a fork of pacman's C code.
- **Formats kept:** `.pkg.tar.zst` packages and PKGBUILDs. forge, makepkg and
  the 726 packages in the tree keep working unchanged.
- **Local database:** SQLite, one file, `/var/lib/native/native.db`.
- **Every package comes through forge.** No direct installs from Arch, Artix
  or the AUR. The AUR is replaced by `native add <git url>`.
- **No `.pacnew` files.** Package defaults live in `/usr/share/defaults/`, and
  `/etc` holds only what you changed. `native diff` shows what you changed.

## One CLI

One binary, `native`, with plain-word commands. No flag soup.

```
native install <pkg>... [--note "why"]   install from [forge]; the note is stored with it
native remove <pkg>...                   remove, plus dependencies nothing else needs
native update                            refresh, upgrade everything, report anything that needs you
native search <term>                     search the repo (and, with --upstream, Arch/Artix/GitHub)
native info <pkg>                        what it is, version, size, note, who needs it
native why <pkg>                         your note, plus the chain of packages that pulled it in
native note <pkg> "text"                 attach or replace a note; `--clear` removes it
native list [--explicit|--deps|--orphans|--noted|--unnoted]
native files <pkg> / native owns <path>
native history [<pkg>]                   every transaction, with notes
native undo [<txn>]                      roll a transaction back from forge's kept versions
native diff [<path>]                     your /etc changes against the package defaults
native clean                             cache, orphans
native tui                               the interactive browser (today's bash SPM, rebuilt)
```

forge's commands move in under the same binary. On the laptop they run on the
build server over SSH, as forge does today:

```
native add <pkg|git-url> [--note]        put a package into the tree (git URL: generate the PKGBUILD)
native drop <pkg>                        remove it from the tree
native status [--all]                    builds, failures, anything that needs you
native build / retry / bump / stage      as forge today
native tree check                        the soundness check (see below)
native serve                             the build server daemon (forge's `daemon`)
```

`yay` becomes nothing: its two jobs (AUR installs, `-Syu`) are `native add` and
`native update`.

`update` stays as the shorthand for `native update` (today it's a fish function
that runs yay, `forge sync`, the old SPM's cache refresh and Flatpak). `native
update` does the system part in one step: refresh, upgrade, swap in
same-version forge rebuilds, and report anything that needs you. Flatpak
stays a separate step in the shell function.

The TUI is a view over the same library, not a wrapper script around another
program.

## How the pieces fit

```
                 build server                          laptop
 ┌─────────────────────────────────────┐   ┌──────────────────────────────┐
 │ native serve (forge daemon)            │   │ native (CLI and TUI)            │
 │  tree/ PKGBUILDs + trim patches     │   │  /var/lib/native/native.db         │
 │  origins: Arch, Artix, git, local   │   │    packages, files, deps,    │
 │  builds in a clean chroot           │   │    notes, history            │
 │  repo/ signed .pkg.tar.zst + index  │──▶│  /var/cache/native/ packages    │
 └─────────────────────────────────────┘   │  /usr/share/defaults/ + /etc │
                                           └──────────────────────────────┘
```

One Cargo workspace:

| Crate | What it holds |
|---|---|
| `native-core` | versions (vercmp), package metadata, dependency strings |
| `native-db` | the SQLite store: schema, migrations, queries |
| `native-pkg` | reading `.pkg.tar.zst`: `.PKGINFO`, `.MTREE`, `.INSTALL`, file list |
| `native-tx` | the transaction engine: resolve, download, verify, extract, hooks, undo |
| `native-forge` | today's forge, moved in |
| `native` | the CLI and TUI binary |

Phase 1 starts as one crate with modules (`version`, `pkginfo`, `db`,
`pacman`), split into the workspace once the transaction engine exists.

## Filesystem layout

| What | pacman today | native |
|---|---|---|
| Installed packages | `/var/lib/pacman/local/<pkg>/{desc,files,mtree}` | `/var/lib/native/native.db` (SQLite) |
| Repo indexes | `/var/lib/pacman/sync/*.db` | `/var/cache/native/repos/`: cache, re-downloadable |
| Downloaded packages | `/var/cache/pacman/pkg/` | `/var/cache/native/pkg/` |
| Log | `/var/log/pacman.log` | the `history` table, plus `native history` |
| Config | `/etc/pacman.conf` | `/etc/native.toml` |
| Hooks | `/usr/share/libalpm/hooks/`, `/etc/pacman.d/hooks/` | `/usr/share/native/hooks/`, `/etc/native/hooks/` |
| Keys | `/etc/pacman.d/gnupg/` (every distro's keyring) | `/etc/native/keys/`: forge's key only |
| Package defaults | in `/etc`, with `.pacnew` on conflict | `/usr/share/defaults/<path>` |

The rest stays: `/usr` is already merged (`/bin`, `/sbin` and `/lib` are
symlinks), and changing that would break every package for no gain.

### Config files without .pacnew

- A package's files under `etc/` are installed to `/usr/share/defaults/etc/...`.
- If `/etc/<path>` doesn't exist, native copies the default there.
- If it exists and matches the *old* default, native replaces it with the new one.
- If you edited it, native leaves it alone and records "default changed, your
  copy kept". `native update` lists those at the end.
- `native diff` shows every `/etc` file that differs from its default.
  `native diff <path> --upstream` shows what the package changed in the default
  since your copy was made, so you can merge that change by hand. Nothing is
  ever overwritten.

This needs the old default's hash, which the database keeps.

### Notes

- A note belongs to a package on this machine: "why I installed this".
  It lives in the database, set with `install --note` or `native note`.
- `native list --unnoted --explicit` lists explicit installs with no reason
  recorded. That's the cleanup list.
- Tree-level reasons (why a package is in forge, why it's trimmed) go in a
  `NOTES` file next to the PKGBUILD in the tree, not in the PKGBUILD itself,
  so origin merges never touch them.
- The current pacman database has no notes, so phase 1 starts with none.
  Seed: `native note jdk17-openjdk "building Android apps"`.

## The automatic git PKGBUILD builder (`native add <url>`)

1. Clone the repo, pick the latest release tag (or the default branch for `-git`).
2. Detect the build system: Cargo, meson, CMake, autotools, Go, pyproject, npm,
   plain Makefile.
3. Find the dependencies deterministically. Read `pkg-config` names,
   `find_package`/`dependency()` calls and linked libraries from the build files
   (and, after a first build, from the binary's `NEEDED` entries). Then look each
   one up in the repo's file index to get the package that ships it.
4. Write a PKGBUILD in the house style: tag tarball, checksum, `check()` where
   the project has tests, license from the repo.
5. Put it in the tree with origin `git` and the URL. forge builds it, and the
   release check follows new tags.
6. If something can't be worked out (a vendored submodule, an unusual build),
   native says exactly what and stops. That recipe gets fixed once by hand and
   kept as a trim patch.

## The package tree: making it sound

The aim is one tree, built entirely from source, with no hidden dependency on
Arch or Artix binaries. `native tree check` proves it, and the daemon runs it
every cycle:

1. **Closure:** every `depends`, `makedepends` and `checkdepends` resolves to a
   package in the tree (or a `provides` of one).
2. **Libraries:** every `NEEDED` soname of every built file is shipped by a
   tree package (forge already records `elf-needed.json` and `elf-sonames.json`).
3. **No outsiders on clients:** every installed package comes from `[forge]`.
4. **No file conflicts** between any two packages in the repo.
5. **Every recipe is accounted for:** an origin, a release source (nvchecker),
   a documented trim patch if it's edited, and a known signing key.
6. **Builds from its own repo:** the self-hosting check
   (`forge selfhost-check`) passes, so the chroot no longer needs distro repos.
   This is the step that cuts the binary tie to Arch and Artix.

Later: a scheduled full rebuild in dependency order, to catch packages that
only build because of something stale in the chroot.

### Where the tree stands (2026-11-27)

A first closure check over the 726 recipes found:

- **Build dependencies:** 333 names aren't in the tree, so builds still install
  them from Artix/Arch binaries. This is the real gap to self-hosting. Most are
  documentation tools (sphinx and its themes, docbook, gtk-doc, doxygen, xmlto,
  asciidoc, pandoc, help2man, po4a), code generators (vala, swig, gperf),
  headers (vulkan-headers, wayland-protocols, spirv-headers) and language
  toolchains (nodejs, npm, nasm, yasm, cython, the python build backends).
- **Runtime dependencies:** 125 names aren't in the tree. Nearly all belong to
  split packages that are built but never installed (gstreamer's plugin sets,
  ruby's bundled gems, syslog-ng's modules), so nothing installed is missing
  a library today. `native tree check` should only count split packages a client
  actually has.
- **Test dependencies:** 111 names. They only matter for the packages whose
  tests run.

The way down: turn off documentation builds by default (a flag in forge's
build settings, kept as trim patches where a recipe needs it), which removes
most of the documentation tools. Then add the remaining build tools to the
tree, worst-offender first, until `forge selfhost-check` passes for every
package, not just base-devel.

## Arch and Artix as upstreams

forge pulls 648 recipes from Artix. About 460 of those are Arch's recipe
unchanged, or with cosmetic edits (`artix-meson`). Plan:

- **Arch recipe, unmodified by Artix:** switch the origin to Arch. Updates
  arrive days sooner (zstd 1.6.0 and parallel were stuck waiting on Artix).
- **Systemd removed by Artix** (filesystem, pam, polkit, dbus, util-linux,
  networkmanager, pipewire, mesa, …): keep following Artix. They do that work
  every release.
- **Artix-only, in use:** `elogind`, `udev`, keyrings and mirrorlists.
  bootlogd is gone (init-sv holds service output itself). elogind gets
  replaced by seat-session: seatd for devices plus the slice of the logind
  D-Bus API that's actually used. udev stays: libinput needs libudev.
- **Long term:** recipes become ours (origin `local`), with Arch and Artix kept
  as "advisory" upstreams that forge diffs against and reports on, but never
  merges automatically.

## Configuration: /etc/native.toml replaces pacman.conf

`native import-pacman-conf` writes it from the current pacman.conf.

| pacman.conf | native.toml | |
|---|---|---|
| `[repo]` + `Server` | `[[repos]]` name, server | Only forge. Artix, Arch and CachyOS stop being install sources; their recipes reach you as forge origins. No mirrorlists. |
| `HoldPkg` | `protect` | Never removed without `--force`. Defaults: glibc, bash, native, init-sv. |
| `IgnorePkg` | `hold` | Never upgraded. |
| `NoExtract` | `skip` | Same globs, `!` to bring a path back, last match wins. A leading `/` is stripped (pacman silently never matches those, so three of today's Firefox rules don't work). |
| `NoUpgrade` | `keep` | The package's version goes to /usr/share/defaults instead of a .pacnew. |
| `SigLevel` | (none) | Always required: forge signs everything. |
| `Architecture`, `DBPath`, `CacheDir`, `LogFile`, `Include` | (none) | forge decides the architecture; paths are fixed. |
| `Color`, `VerbosePkgLists`, `CheckSpace`, `ILoveCandy` | (none) | Color when on a terminal; plans always list versions. |
| `ParallelDownloads` | `downloads` | At most 64; default 8. |

## TUI

ratatui 0.30 and crossterm 0.29, like the other TUIs. Keeps the bash SPM's
layout: a filterable list on the left with multi-select, a live preview on
the right (Alt+[ and Alt+] resize it), the title in the border and key hints
in the header. Screens: installed (with notes), updates, orphans, history,
config files that differ from their defaults, hooks.

Browsing for new packages searches forge's repo first, then Arch's repos and
the AUR, read-only. Picking something forge doesn't have yet adds it to the
tree with that origin (`forge set`), and it installs once built. That's the
Arch compatibility: Arch's whole catalogue stays one keypress away, but
everything still comes through forge.

## Switch-over checklist

1. Every installed package comes from the forge repo (or is a local build
   that's about to be).
2. forge's public key in /etc/native/keys/forge.gpg.
3. `native import-pacman-conf > /etc/native.toml`, reviewed.
4. `native sync` (database taken from pacman's), then
   `native update --dry-run` matches `checkupdates`.
5. Rehearsals in a copy of the root filesystem (contrib/rehearse.sh):
   update; install, reinstall and remove; every package reinstalled by
   native with `pacman -Qkk` clean; native killed mid-transaction and
   recovering; undo and downgrade; the copy booted in a VM.
6. Backup of /var/lib/pacman, /etc and /var/lib/native.
7. Scripts that call pacman or yay moved over; yay removed.
8. pacman stays installed (native keeps its database valid) as the
   fallback until nothing reads it.

## Phases

Everything below is built and tested first. The laptop then switches over
in one go (phase 4); there's no period of running native and pacman side by
side for installing.

1. **Shadow database (done).** native reads pacman's local database into
   SQLite and keeps it in sync through an ALPM hook. Read-only commands:
   `list`, `info`, `why`, `files`, `owns`, `history`, plus `note`.
   Nothing on the system changes. pacman still installs.
2. **Package reader and transaction engine**, tested against a scratch root
   (`--root`): resolve, download from `[forge]`, verify forge's signature,
   check conflicts, extract to a staging dir, rename into place, run hooks,
   record history. Install, remove and update work in a test root.
3. **Defaults model:** `/usr/share/defaults`, `native diff`, the no-.pacnew rules.
4. **Switch-over, in one go:** native becomes the installer on the laptop.
   Before it: a full dry run (`native update --dry-run` against the real
   system), a backup of `/var/lib/pacman` and `/etc`, and a rehearsal in a
   copy of the root filesystem. pacman's database is still written as a
   compatibility copy until nothing reads it. `native undo` works.
5. **forge moves in:** `native-forge`, the remote commands, `native serve`.
6. **`native add <url>`:** the git PKGBUILD builder.
7. **TUI:** see above.
8. **Tree soundness and self-hosting:** `native tree check` green, then the
   chroot builds from forge's own repo only.

## Open questions

- Whether `native undo` keeps a filesystem snapshot (btrfs) or only reinstalls
  the previous package versions. Reinstalling is enough unless a package's
  install script did something irreversible.

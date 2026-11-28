# spm: plan

One tool that replaces pacman, yay, the forge client and the old bash SPM.
Packages are built by forge (from source, tuned, signed) and installed by spm.
This file is the plan. It changes as decisions are made.

## Decisions so far

- **Name:** `spm`, everywhere. The bash SPM (`spm-arch`) gets replaced by this.
- **Language:** Rust. A new program, not a fork of pacman's C code.
- **Formats kept:** `.pkg.tar.zst` packages and PKGBUILDs. forge, makepkg and
  the 726 packages in the tree keep working unchanged.
- **Local database:** SQLite, one file, `/var/lib/spm/spm.db`.
- **Every package comes through forge.** No direct installs from Arch, Artix
  or the AUR. The AUR is replaced by `spm add <git url>`.
- **No `.pacnew` files.** Package defaults live in `/usr/share/defaults/`, and
  `/etc` holds only what you changed. `spm diff` shows what you changed.

## One CLI

One binary, `spm`, with plain-word commands. No flag soup.

```
spm install <pkg>... [--note "why"]   install from [forge]; the note is stored with it
spm remove <pkg>...                   remove, plus dependencies nothing else needs
spm update                            refresh, upgrade everything, report anything that needs you
spm search <term>                     search the repo (and, with --upstream, Arch/Artix/GitHub)
spm info <pkg>                        what it is, version, size, note, who needs it
spm why <pkg>                         your note, plus the chain of packages that pulled it in
spm note <pkg> "text"                 attach or replace a note; `--clear` removes it
spm list [--explicit|--deps|--orphans|--noted|--unnoted]
spm files <pkg> / spm owns <path>
spm history [<pkg>]                   every transaction, with notes
spm undo [<txn>]                      roll a transaction back from forge's kept versions
spm diff [<path>]                     your /etc changes against the package defaults
spm clean                             cache, orphans
spm tui                               the interactive browser (today's bash SPM, rebuilt)
```

forge's commands move in under the same binary. On the laptop they run on the
build server over SSH, as forge does today:

```
spm add <pkg|git-url> [--note]        put a package into the tree (git URL: generate the PKGBUILD)
spm drop <pkg>                        remove it from the tree
spm status [--all]                    builds, failures, anything that needs you
spm build / retry / bump / stage      as forge today
spm tree check                        the soundness check (see below)
spm serve                             the build server daemon (forge's `daemon`)
```

`yay` becomes nothing: its two jobs (AUR installs, `-Syu`) are `spm add` and
`spm update`.

`update` stays as the shorthand for `spm update` (today it's a fish function
that runs yay, `forge sync`, the old SPM's cache refresh and Flatpak). `spm
update` does the system part in one step: refresh, upgrade, swap in
same-version forge rebuilds, and report anything that needs you. Flatpak
stays a separate step in the shell function.

The TUI is a view over the same library, not a wrapper script around another
program.

## How the pieces fit

```
                 build server                          laptop
 ┌─────────────────────────────────────┐   ┌──────────────────────────────┐
 │ spm serve (forge daemon)            │   │ spm (CLI and TUI)            │
 │  tree/ PKGBUILDs + trim patches     │   │  /var/lib/spm/spm.db         │
 │  origins: Arch, Artix, git, local   │   │    packages, files, deps,    │
 │  builds in a clean chroot           │   │    notes, history            │
 │  repo/ signed .pkg.tar.zst + index  │──▶│  /var/cache/spm/ packages    │
 └─────────────────────────────────────┘   │  /usr/share/defaults/ + /etc │
                                           └──────────────────────────────┘
```

One Cargo workspace:

| Crate | What it holds |
|---|---|
| `spm-core` | versions (vercmp), package metadata, dependency strings |
| `spm-db` | the SQLite store: schema, migrations, queries |
| `spm-pkg` | reading `.pkg.tar.zst`: `.PKGINFO`, `.MTREE`, `.INSTALL`, file list |
| `spm-tx` | the transaction engine: resolve, download, verify, extract, hooks, undo |
| `spm-forge` | today's forge, moved in |
| `spm` | the CLI and TUI binary |

Phase 1 starts as one crate with modules (`version`, `pkginfo`, `db`,
`pacman`), split into the workspace once the transaction engine exists.

## Filesystem layout

| What | pacman today | spm |
|---|---|---|
| Installed packages | `/var/lib/pacman/local/<pkg>/{desc,files,mtree}` | `/var/lib/spm/spm.db` (SQLite) |
| Repo indexes | `/var/lib/pacman/sync/*.db` | `/var/cache/spm/repos/`: cache, re-downloadable |
| Downloaded packages | `/var/cache/pacman/pkg/` | `/var/cache/spm/pkg/` |
| Log | `/var/log/pacman.log` | the `history` table, plus `spm history` |
| Config | `/etc/pacman.conf` | `/etc/spm.toml` |
| Hooks | `/usr/share/libalpm/hooks/`, `/etc/pacman.d/hooks/` | `/usr/share/spm/hooks/`, `/etc/spm/hooks/` |
| Keys | `/etc/pacman.d/gnupg/` (every distro's keyring) | `/etc/spm/keys/`: forge's key only |
| Package defaults | in `/etc`, with `.pacnew` on conflict | `/usr/share/defaults/<path>` |

The rest stays: `/usr` is already merged (`/bin`, `/sbin` and `/lib` are
symlinks), and changing that would break every package for no gain.

### Config files without .pacnew

- A package's files under `etc/` are installed to `/usr/share/defaults/etc/...`.
- If `/etc/<path>` doesn't exist, spm copies the default there.
- If it exists and matches the *old* default, spm replaces it with the new one.
- If you edited it, spm leaves it alone and records "default changed, your
  copy kept". `spm update` lists those at the end.
- `spm diff` shows every `/etc` file that differs from its default.
  `spm diff <path> --upstream` shows what the package changed in the default
  since your copy was made, so you can merge that change by hand. Nothing is
  ever overwritten.

This needs the old default's hash, which the database keeps.

### Notes

- A note belongs to a package on this machine: "why I installed this".
  It lives in the database, set with `install --note` or `spm note`.
- `spm list --unnoted --explicit` lists explicit installs with no reason
  recorded. That's the cleanup list.
- Tree-level reasons (why a package is in forge, why it's trimmed) go in a
  `NOTES` file next to the PKGBUILD in the tree, not in the PKGBUILD itself,
  so origin merges never touch them.
- The current pacman database has no notes, so phase 1 starts with none.
  Seed: `spm note jdk17-openjdk "building Android apps"`.

## The automatic git PKGBUILD builder (`spm add <url>`)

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
   spm says exactly what and stops. That recipe gets fixed once by hand and
   kept as a trim patch.

## The package tree: making it sound

The aim is one tree, built entirely from source, with no hidden dependency on
Arch or Artix binaries. `spm tree check` proves it, and the daemon runs it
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
  a library today. `spm tree check` should only count split packages a client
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

## Phases

Everything below is built and tested first. The laptop then switches over
in one go (phase 4); there's no period of running spm and pacman side by
side for installing.

1. **Shadow database (done).** spm reads pacman's local database into
   SQLite and keeps it in sync through an ALPM hook. Read-only commands:
   `list`, `info`, `why`, `files`, `owns`, `history`, plus `note`.
   Nothing on the system changes. pacman still installs.
2. **Package reader and transaction engine**, tested against a scratch root
   (`--root`): resolve, download from `[forge]`, verify forge's signature,
   check conflicts, extract to a staging dir, rename into place, run hooks,
   record history. Install, remove and update work in a test root.
3. **Defaults model:** `/usr/share/defaults`, `spm diff`, the no-.pacnew rules.
4. **Switch-over, in one go:** spm becomes the installer on the laptop.
   Before it: a full dry run (`spm update --dry-run` against the real
   system), a backup of `/var/lib/pacman` and `/etc`, and a rehearsal in a
   copy of the root filesystem. pacman's database is still written as a
   compatibility copy until nothing reads it. `spm undo` works.
5. **forge moves in:** `spm-forge`, the remote commands, `spm serve`.
6. **`spm add <url>`:** the git PKGBUILD builder.
7. **TUI:** today's SPM screens over the library.
8. **Tree soundness and self-hosting:** `spm tree check` green, then the
   chroot builds from forge's own repo only.

## Open questions

- Distro name.
- Whether `spm undo` keeps a filesystem snapshot (btrfs) or only reinstalls
  the previous package versions. Reinstalling is enough unless a package's
  install script did something irreversible.

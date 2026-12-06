# native: plan

What's still open. Packages are built by forge (from PKGBUILDs that are all
ours, tuned, signed) and installed by native. This file changes as decisions
are made; what's built is described in README.md and SANDBOX.md.

## Settled

- **Name:** `native`, after Native Linux: the command, `/etc/native.toml`,
  `/var/lib/native`.
- **Language:** Rust. A new program, not a fork of pacman's C code.
- **Formats kept:** `.pkg.tar.zst` packages, PKGBUILDs and makepkg.
- **Local database:** SQLite, one file, `/var/lib/native/native.db`.
- **The tree is ours.** Every PKGBUILD in forge is written and kept by us.
  No origins are followed or merged; new upstream versions come from
  forge's release checks.
- **No `.pacnew` files.** Package defaults live in `/usr/share/defaults/`, and
  `/etc` holds only what you changed. `native diff` shows what you changed.

## The tree: building from its own packages only

The aim is one tree, built entirely from source, with no hidden dependency on
Arch or Artix binaries. Today forge's build chroot still takes build
dependencies the tree lacks from Arch's `core` and `extra`, and sandboxed
apps take distro binaries. A `native tree check` (run by the daemon every
cycle) would prove the system part:

1. **Closure:** every `depends`, `makedepends` and `checkdepends` resolves to a
   package in the tree (or a `provides` of one).
2. **Libraries:** every `NEEDED` soname of every built file is shipped by a
   tree package (forge already records `elf-needed.json` and `elf-sonames.json`).
3. **No outsiders on clients:** every installed package comes from `[forge]`.
4. **No file conflicts** between any two packages in the repo.
5. **Every PKGBUILD is accounted for:** a release source (nvchecker) and a
   known signing key.
6. **Builds from its own repo:** `forge selfhost-check` passes, so the chroot
   no longer needs distro repos. This cuts the binary tie to Arch and Artix.

The way down: turn off documentation builds by default (a flag in forge's
build settings), which removes most of the documentation tools (sphinx,
docbook, gtk-doc, doxygen, xmlto, asciidoc, pandoc, help2man, po4a). Then add
the remaining build tools to the tree, worst-offender first, until
`forge selfhost-check` passes for every package, not just base-devel.

Later: a scheduled full rebuild in dependency order, to catch packages that
only build because of something stale in the chroot.

Once that holds, native's Arch and Artix handling (`compat.toml`, the
systemd stand-ins for install scripts, `[mirrorlists]` and upstream repos)
has nothing left to do for the system, only for sandboxed apps.

## Writing PKGBUILDs (`native add <url>`)

With every PKGBUILD ours, starting one should be cheap:

1. Clone the repo, pick the latest release tag (or the default branch for `-git`).
2. Detect the build system: Cargo, meson, CMake, autotools, Go, pyproject, npm,
   plain Makefile.
3. Find the dependencies deterministically. Read `pkg-config` names,
   `find_package`/`dependency()` calls and linked libraries from the build files
   (and, after a first build, from the binary's `NEEDED` entries). Then look each
   one up in the repo's file index to get the package that ships it.
4. Write a PKGBUILD in the house style: tag tarball, checksum, `check()` where
   the project has tests, license from the repo.
5. Put it in the tree; forge builds it, and the release check follows new tags.
6. If something can't be worked out (a vendored submodule, an unusual build),
   native says exactly what and stops, and the PKGBUILD gets finished by hand.

## forge moving in

forge's commands could move in under the same binary, running on the build
server over SSH as `forge` does today: `native drop`, `native status`,
`native build`/`retry`/`bump`, and `native serve` for the daemon. Not started.

## TUI

The Install tab still lists the AUR (the `aur` setting, `native_core::aur`)
and the distro repos, and picking something forge lacks adopts it into the
tree. With the tree all ours that path goes away: what's left to browse is
forge's repo. Open: what the Install tab is for then, unless there's a shared
repo of generic builds that others contribute to.

## Open questions

- `native undo` reinstalls the previous package versions from the cache; it
  doesn't snapshot the filesystem. Enough unless a package's install script
  did something irreversible.

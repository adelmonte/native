# native: apps in their own root

Flatpak's job, done by native: an app and its libraries live in their own
tree, run under bwrap, and leave the host alone. This file is the plan. It
changes as decisions are made.

## Why

- Flatpak needs python and python-gobject, and pulls in ostree, appstream,
  composefs and libxmlb. Python is leaving this machine.
- Installing the apps on the host instead drags in huge dependency piles
  (Blender, Inkscape, Anki, Chromium, OBS, Steam) and they break when a host
  library moves.
- Flathub isn't needed: the packages come from the repos the host already
  uses (the distro's, and forge for what the distro lacks).

## Decisions so far

- **Name:** "Apps". Never "containers". The CLI words are `sandbox`,
  `unsandbox` and `run`.
- **One root per app, built by native itself** (`--root`): its own `/usr`, its
  own glibc, Mesa and Qt, its own native database. The host's library versions
  can never break it, and the host never carries its dependencies.
- **Libraries live in the app's folder but are shared.** A file identical to
  one already in another app is hardlinked, not copied (see Dedup).
- **Run with bwrap.** `/usr` read-only, private home, only the permissions
  granted.
- **Reuse the portal stack.** Apps get a `/.flatpak-info`, so
  xdg-desktop-portal treats them as sandboxed apps with an app id. File
  chooser, document portal, screencast (xdg-desktop-portal-plain) and
  per-app permissions all work unchanged.
- **D-Bus through xdg-dbus-proxy** for now: it's small C on glib, no Python.
  Replacing it is optional and comes last.
- **Permissions live in native-tui**, which takes over Flatseal's job.
- **Zoom first.** Flatpak stays installed (built on forge without Python)
  until every app has moved.
- **Data stays where Flatpak kept it:** `~/.var/app/<id>`, used in place.
  Nothing is copied or moved, and removing Flatpak leaves it alone (never
  `flatpak uninstall --delete-data`).
- **Wayland only on the host.** Steam needs X11, so its root carries
  xwayland-satellite and Xwayland and starts them inside the sandbox (`wrap`
  in its settings): its windows are ordinary Wayland windows and nothing X11
  is installed on the system. Upscayl is dropped (Electron).
- **Every root is forge's packages alone.** `apps_from_forge = ["*"]`
  (native.toml): the app is the vendor's own binary packaged by a PKGBUILD in
  forge's tree (Blender, xemu, Ladybird, Audacity 4, Zoom, Inkscape, Steam) or
  forge's build (OBS, Dolphin), and its libraries are forge's. No distro repo
  is configured any more. A root made before an app was listed is made again
  to change over (`native unsandbox --delete`, then `native sandbox`); its
  data stays. What a root needs that no system has (an app's `with`) is kept
  in forge's repo with `forge set <pkg> keep on`.
- **Steam is 64-bit only.** Its client runs in Valve's own runtime; nothing
  32-bit is installed, so 32-bit games don't start. A new install can't start
  on its own (Valve's bootstrap is 32-bit): copy the client's program files
  from a machine that has them.
- **Dolphin needs X11 too**, the same way as Steam, plus Qt's X11 plugin
  (`qt6-xcb`), a package only its root installs.
- **A root is the package's whole dependency closure**, so the package
  decides its size: the distro's blender made a 4.8 GiB root (compilers,
  Intel oneAPI), blender.org's binary a 2.1 GiB one. Roots leave out headers,
  docs, man pages and pkg-config files (`apps::SKIP`).
- **`never` in native.toml** (here `["*systemd*"]`) hides packages from every
  list, roots included. Programs built for Arch that load libsystemd.so.0 get
  elogind's: each root has the same link the host does.

## CLI

```
native sandbox <pkg>...        install into its own root; if it's on the host, move it (host orphans go)
native unsandbox <pkg>...      move it back onto the host; the app root goes
native run <app> [-- args]     start it under bwrap (what the exported .desktop file calls)
native apps                    list apps: version, size, size not shared with other apps
native allow <app> <perm>      grant a permission;  native deny <app> <perm> takes it back
native update                  as today, and every app root too, from the same cache
```

`sandbox`/`unsandbox` change the app's own database, not the host's, so
they aren't in `native history` or `native undo`. `native reset <app>` puts
an app's permissions back to the defaults.

## Layout

| What | Where |
|---|---|
| App root | `/var/lib/native/apps/<app>/` (`usr/`, `etc/`, `var/lib/native/native.db`) |
| Shared file store | `/var/lib/native/apps/.store/` |
| Default permissions | `/usr/share/native/apps/<app>.toml` (shipped with native) |
| Your permission changes | `/etc/native/apps/<app>.toml` (only what differs, like `/etc` vs defaults) |
| App data | `~/.var/app/<id>/` (Flatpak's place): its `config`, `data` and `cache` appear as `~/.config`, `~/.local/share` and `~/.cache` inside |
| Exported launchers/icons | `/usr/local/share` (already on `XDG_DATA_DIRS`), `<id>.desktop` |
| Downloads | the host's `/var/cache/native/pkg/`, shared by every root |

Everything is on `/` (ext4), so hardlinks work. There are no reflinks on ext4,
so the store is hardlinks only.

## Dedup

- When extracting into an app root, native hashes each regular file. The key
  is the content hash plus mode, owner and xattrs.
- If the key is already in `.store/`, native hardlinks it. Otherwise it writes
  the file and links it into the store.
- Configs (`backup` files and `/etc`) are never shared.
- Safe because `/usr` is read-only inside bwrap. An app can't change a file
  other apps share.
- An upgrade in one app writes new files and leaves the others' links alone.
- `sandbox` and `unsandbox` drop store entries whose link count is 1.
- Hook point: `tx.rs` `extract()` → `write_file()`, behind a `store` option
  that only app roots set.
- Hooks (ldconfig, glib schemas, gdk-pixbuf, fontconfig caches) already run
  chrooted for `--root`.

## Running (bwrap profile)

Always:
- `--unshare-all`, `--die-with-parent`, `--new-session`.
- `--proc /proc`, `--dev /dev`, `--tmpfs /tmp`.
- The app's `usr` read-only, with `/bin`, `/lib` and `/lib64` as symlinks.
- The app's `etc`, plus from the host: `resolv.conf`, `hosts`, `localtime`
  and `machine-id`, and a two-line passwd/group.
- The app home at the real `$HOME` path.
- From the host, read-only: fonts, icons, cursors, themes.
- A private `XDG_RUNTIME_DIR`.
- `/.flatpak-info` with the app id (e.g. `us.zoom.Zoom`), so existing portal
  permissions and app ids carry over.

Per permission:

| Permission | Gives |
|---|---|
| `wayland` | the compositor socket |
| `audio` | the `pipewire-0` and `pulse/native` sockets |
| `gpu` | `/dev/dri` |
| `camera` | `/dev/video*` (apps that skip the camera portal) |
| `network` | `--share-net` |
| `dbus` | the proxy socket. The default only talks to portals and notifications; `talk`/`own` lists add names |
| `files` | `~/Downloads:rw`, `~/Pictures:ro` …: host paths bound in |
| `devices` | `input`, `hidraw` (controllers) |
| `nested` | user namespaces inside the sandbox (Chromium's own sandbox, Steam's pressure-vessel) |

Example `/usr/share/native/apps/zoom.toml`:

```toml
package = "zoom"
id = "us.zoom.Zoom"
vendor = true
command = ["/opt/zoom/ZoomLauncher"]

[allow]
wayland = true
audio = true
gpu = true
network = true
camera = true
files = ["~/Downloads"]
persistent = [".zoom"]
dbus = ["org.freedesktop.ScreenSaver", "org.freedesktop.Notifications"]
dbus_own = ["org.kde.*"]
```

Other settings, beside `[allow]`:

| Setting | Does |
|---|---|
| `with` | more packages in the root (a Qt style, libraries a binary loads without declaring them) |
| `prefer` | which package to take when several provide what it needs |
| `command` | what `native run` starts, when it isn't the launcher's command |
| `wrap` | put in front of whatever starts, launchers included: a helper that has to be up first, ending in `exec "$@"` (Steam's X server and private session bus) |
| `no_flatpak_info` | no `/.flatpak-info`, for a program that acts differently when it finds one (Steam asks for Flatpak's own services) |
| `vendor` | its package wraps the vendor's binary though its name doesn't end in `-bin`: shown as prebuilt |
| `gpu_driver` | (global.toml) a host folder with a GPU driver's own libraries, bound at `/run/host/gpu` into apps allowed the GPU, ahead of the root's: for NVIDIA, whose libraries must match the host's kernel module, the way Flatpak's GL extension does it. `/dev/nvidia*` come along with `gpu` |
| `[env]` | environment variables |

## native-tui: the Sandboxed tab (done)

- The seventh tab, "Sandboxed": sandboxed apps, then the ones native has
  settings for. Each row says `prebuilt` (a distro's or the vendor's binary)
  or `forge` (compiled on the build server).
- Ctrl+S on a package in Install or Remove sandboxes it, after a box with
  warnings drawn from what the package is.
- Enter on an app not sandboxed sandboxes it; on a sandboxed one it opens the
  permissions box: Space toggles, a adds a folder, Ctrl+R goes back to the
  defaults, Enter saves (through `native allow`/`deny`).
- Ctrl+O opens the app, Ctrl+D unsandboxes it.

## Moving off Flatpak

- Zoom, Anki, Inkscape, Audacity (4.0, upstream's own build), Blender, OBS,
  Chromium, xemu, Ladybird, Steam. Flatseal just goes. Upscayl doesn't come
  along.
- Then remove flatpak and its stack. ~/.var/app stays.

## Hard cases

- **Chromium:** `nested` lets its namespace sandbox work as on the host. No
  zypak needed.
- **Mesa in every root:** the copies are shared through the store while
  versions match. `native update` updates every root in one go, so they stay
  matched.
- **Security:** this mainly contains libraries and clutter. Without seccomp,
  and with `nested` on for Chromium, it's a modest boundary. A seccomp filter
  like Flatpak's can be added later.

## Phases

1. Done: `sandbox`, `run`, the store, permission files, `allow`/`deny`,
   launcher export, `update` covering app roots, `unsandbox` (and
   `--delete`), `reset`, the Sandboxed tab, Ctrl+S with warnings.
2. Done: every Flatpak app moved (Zoom, Anki, Inkscape, Audacity 4,
   Blender, OBS, Chromium, xemu, Ladybird, then Steam); Flatpak removed, ~/.var/app kept,
   overrides backed up in ~/.local/share/native/flatpak-overrides-backup.
3. Tried and dropped: tuned builds of the apps (a second forge repo,
   `sandboxed`, built against the distro's libraries; then builds against
   forge's own). They cost days of build time and saved no space. The repo,
   its chroot and the compiled app packages are gone; apps are prebuilt.
   `apps = true` on a `[[repos]]` entry and `forge add --sandboxed` remain in
   the code, unused.
4. Later, optionally: seccomp, an own D-Bus proxy.

## Open questions

- Chromium's own sandbox inside bwrap (`nested`), and a seccomp filter.

# Shoptalk: our soft fork of Matras

*Last validated: 2026-12-07 (0.4.0 Mattermost colours; 0.3.5 icon; 0.3.0, Homefront look; renamed to Shoptalk; import tested in the Nura VM with a fake account on matras-testserver)*

This repo is Bo's copy of [Matras](https://altlinux.space/toxblh/matras), the GTK 4 / Rust
Mattermost client by Anton Palgunov (toxblh), made into a Nura phone app. It is a **soft fork**:
we keep pulling upstream's work in, and our own changes sit on top as small, separate commits.

The name **Shoptalk** is Bo's pick (2026-12-06). Until then the fork was called "Matras Nura"
(app id `io.github.ballparkbanter.MatrasNura`, repo `bobray/matras-nura`, now marked superseded).
`scripts/set-name.sh` changes the name in one go if it ever changes again (see [Renaming](#renaming)).

* * *

## Where things are

| What | Where |
|---|---|
| This repo (working copy) | `~/projects/shoptalk` on ROG-STRIX |
| Gitea (origin) | `ssh://git@git.bray.house:2222/bobray/shoptalk.git`, web https://gitea.apps.bray.house/bobray/shoptalk |
| GitHub (public mirror) | `git@github.com:BallParkBanter/shoptalk.git` |
| Upstream | `https://altlinux.space/toxblh/matras.git` (remote `upstream`, branch `master`) |
| Build output | `~/build/<slug>` (targets, Flatpak staging), bundles in `dist/` (not in git) |
| Issues | the Gitea repo's issues: #1 fork setup, #2 Homefront look, #3 speed switching conversations, #4 quick taps on sidebar rows (earlier: homefront #108-#110, then matras-nura #1/#2) |

## Branches and tags

| Ref | What it is |
|---|---|
| `main` | **Our main branch** (called `nura` in the matras-nura repo; its last tip is `archive/nura`). Upstream `master` plus each topic merged in with `--no-ff`. Builds come from here. |
| `topic/phone-header` | On a phone, the inbox and call buttons move into the channel menu (the header was too crowded at 360 px). |
| `topic/english-calls` | The call screens were in Russian; they now read in English. |
| `topic/composer-focus` | Opening a channel on a phone no longer focuses the message box. Its blinking cursor redrew the whole window at 60 fps for 10 s after every switch, and the keyboard popped up. |
| `topic/demo-busy` | `MATRAS_DEMO_BUSY=1` fills two demo channels with sixty messages, for speed tests. |
| `topic/feed-views` | Keeps the last four conversations' lists alive so going back is instant (x86: 0.22 s to 0.04 s), and the cache snapshot only writes posts and users that changed. |
| `topic/nura-identity` | Our name, app id, version line, the first-start import from `ru.toxblh.Matras`, the build scripts and this file. |
| `topic/perf-bench` | `MATRAS_BENCH=1` times the phone routine (switching, scrolling, typing, sending) and prints `BENCH` lines; the fake server's `MM_FILLER_HISTORY=N` fills its generated channels. How to run it: below. |
| `topic/open-speed`, `topic/open-speed-2` | Kept conversations are hidden widgets (they were restyled with every layout); the hover bar is built when a pointer arrives; on a phone the conversation scrolls without GTK's fading scrollbar (two seconds of full-rate frames per switch); a conversation opened for the first time shows its newest 25 items first and adds the rest as you scroll up. |
| `topic/homefront-look`, `-2`, `-3`, `-4` | The Homefront look (shoptalk #2) for the two screens of the approved sheet: channel list (chips, one list with tiles and last-message lines, bottom search and menu) and chat (tile header, bubbles, own messages right in green, round composer). Styles in `crates/matras/src/homefront.css` (upstream's `style.css` untouched); numbers in `docs/mockup-specs/`; `scripts/look/measure.py` checks a VM screenshot against them. |
| `topic/mm-colors` | Mattermost's colours in the Homefront look (shoptalk #6, Bo chose option B): button blue #1C58D9, links #5D89EA, counts #4A7CE8, status #3DB887 / #F5AB00 / #D24B4E, own messages Denim #1E325C, Onyx greys, black background. Only `homefront.css` changes; sources in the #6 comment. |
| `topic/sidebar-taps` | A tap on a channel row always opens it (re-tapping the channel you just left, a row rebuilt mid-tap, a quick second tap); `RUST_LOG=shoptalk::taps=info` traces taps. Also `scripts/vm-touch.py`. |
| `archive/*` | The branches from `~/build/matras/src` as they were before formatting (`phone-header`, `english-calls`, `switch-speed`, `perf-rows`), the old repo's loose `feed-views` branch (`archive/feed-views`) and its main branch as it was at the move (`archive/nura`). Kept so nothing is lost; not used. |
| tags `homefront1..3` | The commits behind the builds that were installed on the phone as `ru.toxblh.Matras` on 2026-12-06 (homefront3 = `3d842c3`, the same tree as `nura` before the first rename). |
| tags `v1.x` | Upstream's release tags. |
| tags `nura-0.1.0` and later | Our releases. |

The topics are **stacked** in that order (each one starts where the previous ends), because
they touch the same files (`ui/chat.rs`, `ui/mod.rs`). Tried and dropped: reusing message rows
between channels cost more than rebuilding them (`docs/nura/row-reuse-dropped.diff`).

### Measuring speed

`MATRAS_BENCH=1` with a fake account on the fake server, never a real one:

```bash
# fake server on ROG-STRIX, eight busy channels, quiet bot
MM_TESTSERVER_ADDR=127.0.0.1:8067 MM_CHANNELS=8 MM_FILLER_HISTORY=60 MM_BOT_SECONDS=100000 \
  ~/build/shoptalk/target-host/release/matras-testserver
# in the Nura VM copy (the VM reaches ROG-STRIX's loopback as 10.0.2.2), with an empty app folder:
flatpak run --env=NURA_NO_IMPORT=1 --env=MATRAS_NON_UNIQUE=1 --env=MATRAS_SERVER=http://10.0.2.2:8067 \
  --env=MATRAS_USER=benchuser --env=MATRAS_PASSWORD=fake --env=MATRAS_BENCH=1 io.github.ballparkbanter.Shoptalk
```

Each step prints `BENCH {json}` on stderr (main-thread CPU from `/proc/thread-self/schedstat`,
first frame, settle, frames, layout and paint time, rows built); the app quits at the end.
Match the VM's `color-scheme` to the phone's (`prefer-dark`) before timing: the app forces dark,
which costs a re-theme on a light system that the phone never pays. The first startup in a fresh
VM session also includes the software renderer compiling its drawing pipelines; compare "start
plus first channel open" across builds, not the startup line alone.
Taps in the VM: `scripts/vm-touch.py` (a uinput touchscreen; the VM's own virtio touch sends
nothing).

* * *

## Pulling upstream updates

Upstream is merged into `main`. Our topic commits are never rewritten on `main`.

```bash
cd ~/projects/shoptalk
git fetch upstream --tags
git log --oneline main..upstream/master          # what is new upstream
git checkout main
git merge --no-ff upstream/master -m "Merge upstream Matras $(git describe --tags --abbrev=0 upstream/master)"
# Conflicts: see "Where we differ" below for the files we touch.
scripts/test.sh                                  # all tests, GNOME SDK, no network
git push origin main && git push github main
```

After the merge:

* The version line follows by itself: `Cargo.toml` keeps upstream's version, and the app shows
  "based on Matras <that version>".
* Bump `NURA_VERSION` in `branding.env` (patch for fixes, minor for new things, as in
  `~/projects/nura-design/docs/RELEASES.md`) and add a `<release>` line to
  `data/<APP_ID>.metainfo.xml`. A test fails if the current version has no release note.
* If upstream changed its own `data/ru.toxblh.Matras.desktop`, `.metainfo.xml` or
  `build-aux/ru.toxblh.Matras.yml` (new permission, new MIME type), copy the change into ours
  by hand. Those upstream files are never edited here, so they never conflict, but they also
  never flow into our copies on their own.

Optional, to send a fix upstream or to keep the topics tidy: rebase a topic onto the new upstream.

```bash
git rebase --onto upstream/master <old upstream commit> topic/composer-focus
```

Rebased topics are not merged into `main` again (that would duplicate the commits); `main`
already has them.

* * *

## Where we differ from upstream

Run `git diff upstream/master main --stat` for the exact list. On 2026-12-06:

| File | Why |
|---|---|
| `branding.env` (new) | The one place that names the app. |
| `crates/matras/build.rs` | Reads `branding.env`, bakes in git hash and build date. |
| `crates/matras/src/nura.rs` (new) | Version line, build marker for `nura-versions`, About details. |
| `crates/matras/src/nura_import.rs` (new) | First-start import from the old app id. |
| `crates/matras/src/lib.rs` | `APP_ID` from branding, About credits, import call, metainfo path. |
| `crates/matras/src/session.rs` | Keyring label uses the app name; import runs before sessions load. |
| `crates/matras/src/background.rs` | Autostart entry uses our command and name. |
| `crates/matras/src/ui/mod.rs`, `ui/sidebar.rs` | Window title, "About ..." menu item, settings version line. Plus the topics above. |
| `crates/matras/src/ui/chat.rs`, `ui/composer.rs`, `ui/call_dock.rs`, `demo.rs`, `store.rs` ... | The topic branches. |
| `data/<APP_ID>.desktop`, `.metainfo.xml`, icons (new) | Our launcher entry, release notes, our own icon: Bo's pick S4, the job-site radio in frosted glass (shoptalk #7), drawn by `scripts/icon/make-icon.py` to fill the canvas (3% margin, centred); a one-colour radio as the symbolic icon. The build exports PNGs at 32 to 512 px. Matras's icon stays only under its own id (upstream's files and the built-in resource). |
| `<APP_ID>.yml` (new, top level) | Our Flatpak manifest. Same permissions as upstream plus a read-only view of `~/.var/app/ru.toxblh.Matras` for the import. |
| `scripts/` (new) | `test.sh`, `build-x86.sh`, `build-aarch64.sh`, `set-name.sh`, `env.sh`. |
| `docs/FORK.md`, `docs/nura/` (new) | This file and kept-for-reference material. |

Not renamed on purpose: the cargo package and binary are still `matras` (the Flatpak command is
`APP_BIN`; the build scripts install it under that name), the internal GResource path
`/ru/toxblh/Matras/icons`, the `MATRAS_*` environment switches, and the server plugin ids
`ru.toxblh.read-receipts`, `ru.toxblh.ldapauth`, `ru.toxblh.reactions-notify` (those name
plugins on the Mattermost server, not this app). There is no gettext domain or GSettings schema
in Matras (strings are in the code, settings are a JSON file), so there is nothing to rename there.

* * *

## Renaming

Everything that names the app comes from `branding.env`:

| Key | Working value | Used for |
|---|---|---|
| `APP_NAME` | Shoptalk | launcher, window title, About, keyring label, autostart entry |
| `APP_ID` | io.github.ballparkbanter.Shoptalk | Flatpak id, D-Bus name, icon names, desktop/metainfo file names, config/data/cache folder names, keyring attributes |
| `APP_BIN` | shoptalk | command inside the Flatpak, `Exec=` lines, autostart |
| `APP_SLUG` | shoptalk | repo names, bundle file names, `~/build/<slug>` |
| `APP_REPO_URL` | https://gitea.apps.bray.house/bobray/shoptalk | About website and issue link |
| `NURA_VERSION` | 0.4.0 | our version |
| `IMPORT_FROM` | io.github.ballparkbanter.MatrasNura,ru.toxblh.Matras | app ids to copy the account and settings from on the first start |

To rename, in a clean checkout:

```bash
scripts/set-name.sh "New Name"            # or --dry-run first to see the derived id and command
```

It derives `io.github.ballparkbanter.NewName` and `new-name` (override with `--id`, `--bin`),
renames the five id-named files with `git mv`, rewrites names inside them and in
`branding.env`, puts the old id at the front of `IMPORT_FROM` (so an installed "Shoptalk"
hands its account to the new name) with a matching read-only mount in the manifest, checks for
leftovers, runs the app's 215 tests under the new name, and commits. Then, by hand:

```bash
# Repos (both keep redirects from the old name; update remotes anyway)
curl -s -X PATCH -H "Authorization: token $GITEA_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"new-name","description":"New Name: Mattermost for the Nura phone, a soft fork of Matras"}' \
  https://gitea.apps.bray.house/api/v1/repos/bobray/shoptalk
gh repo rename new-name -R BallParkBanter/shoptalk --yes
git remote set-url origin ssh://git@git.bray.house:2222/bobray/new-name.git
git remote set-url github git@github.com:BallParkBanter/new-name.git
git push origin main && git push github main

# Folder
mv ~/projects/shoptalk ~/projects/new-name
```

Bump `NURA_VERSION` (minor) with a release note, then build. The new app id is a **new Flatpak
app** next to the old one: install it, start it once (it imports), check it, and only then
uninstall the old one if Bo wants (uninstalling never happens automatically, and
`flatpak uninstall` without `--delete-data` keeps the old data).

* * *

## First-start import (how Bo stays signed in)

On its first start under a new app id the app copies, from the first id in `IMPORT_FROM` that
has anything (code: `crates/matras/src/nura_import.rs`):

1. **Files** (before the window opens): `settings.json` (background, autostart, cache limit),
   the plaintext `session.json` fallback if one exists, the cache `snapshot.json` (team and scroll
   positions), and the SQLite message store per server (with its `-wal`/`-shm`). Not the
   image/HTTP cache (can be gigabytes, refills itself) or a half-finished SSO sign-in.
2. **The sign-in token** (before sessions load). In a Flatpak, Matras keeps it in oo7's file
   keyring `~/.var/app/ru.toxblh.Matras/data/keyrings/default.keyring`, encrypted with a key
   that gnome-keyring's Secret portal keeps for that app id in the login keyring
   (`xdg:schema=org.freedesktop.portal.Secret`, `app_id=ru.toxblh.Matras`). The new app reads
   that key over the Secret Service, opens the old file read-only, and stores each server and
   token in its **own** keyring. It uses the service's `SearchItems` + `GetSecrets` calls, not
   per-item calls: gnome-keyring 51 answers "Object does not exist" for any portal key created
   since the daemon last started (seen in the Nura VM on 2026-12-06), while `GetSecrets` works. An old copy that ran outside a Flatpak is read from the host
   Secret Service instead.

Rules: copy only (the old app's folder is mounted read-only, so it cannot be changed even by
mistake), nothing already present under the new id is overwritten, and it happens once
(`~/.var/app/<APP_ID>/config/<APP_ID>/nura-import.json` records what was copied). A keyring
error is retried on the next two starts. `NURA_NO_IMPORT=1` and every `MATRAS_DEMO*` run skip it.

Risks and limits:

* Both apps hold the **same token** afterwards. Signing out in one revokes it on the server, so
  the other one is signed out too. Uninstalling the old app does not sign out.
* Any Flatpak app allowed to talk to `org.freedesktop.secrets` can read the login keyring like
  this; the import uses no permission Matras did not already have, except the read-only view of
  the old app's folder.
* If the login keyring is locked at the first start, the token step fails quietly and is
  retried on the next two starts (no password prompt is shown).
* The old app's key crosses the session bus once in a "plain" Secret Service session (the same
  as `secret-tool lookup`). Only processes of Bo's own login can see that bus.
* Copying the message store while the old app is writing could give a torn copy. It is only a
  cache of the server: if it is unreadable the app resyncs. Close the old app first to be safe.
* If gnome-keyring changes how its portal stores app keys, the token step finds nothing and Bo
  signs in once. Settings and the store still come over.

* * *

## Versions and builds

* Version line (Settings, last line): `Version 0.1.0 · build <hash> · Dec 6 · based on Matras 1.2.1`.
  About shows `0.1.0 (<hash>, Dec 6 2026)`, the Matras version, and credits.
* The binary carries `nura-build:<version>:<hash>:<date>;` for `nura-versions`.
* `scripts/test.sh`: all tests in the GNOME 50 SDK, no network (2026-12-06: 267 in the
  workspace, 215 in the app crate).
* `scripts/build-aarch64.sh`: the phone bundle, cross-compiled in a no-network sandbox, from a
  **committed** tree only. Writes `dist/<slug>-<version>-<hash>-aarch64.flatpak`, the same file
  as `dist/<slug>-aarch64.flatpak`, and `dist/<slug>-aarch64.build-info`.
* `scripts/build-x86.sh`: the same for x86_64 (Nura VM copy, desktop checks).
* Releases are tagged `nura-<version>` on the commit the bundle was built from.

* * *

## GPL-3.0: what we owe

Matras is GPL-3.0-only, so this fork is too.

* Keep `LICENSE` (GPL-3.0 text) as it is, and keep upstream's copyright and author lines.
* Credit Matras and Anton Palgunov in the app: About shows "based on Matras x.y", a "Based on
  Matras" credits section and the upstream copyright line. Do not remove these.
* Mark our changes: the commits do, and About says "changes © 2026 Bo Bray".
* Source for anyone who gets a build: the full source of the exact build (the `nura-<version>`
  tag) on our Gitea and GitHub. The GitHub repo `BallParkBanter/shoptalk` is public, so the source of every tagged build is
  there for anyone. (Before, the builds stayed in the family and the old repo was private, which is
  also fine under the GPL: the duty is to the people you give the app to.) If a build is
  ever given to someone outside the house or published (Flathub, a public download), keep that
  repo public (or ship the source with it).
* No extra restrictions (no added terms, no DRM on the app).

## 📎 Related Docs

* homefront #110 (fork), #108 (look), #109 (speed): https://gitea.apps.bray.house/bobray/homefront/issues/110
* Nura version rules: `~/projects/nura-design/docs/RELEASES.md`
* Nura VM copy: `~/projects/galaxy-s4/docs/2026-11-29-nura-phone-copy.md`

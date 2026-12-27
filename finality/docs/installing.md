# Installing a Finality build

Finality plays **Minecraft 26.4.1**. You need your own copy of Minecraft: Java Edition, with 26.4.1 installed and
started once. Coming from a 26.3 build? See [Updating from 26.3](#updating-from-263).

Finality's launcher and game are unsigned builds from this repository's GitHub releases
(`finality-windows.yml`, `finality-linux.yml`). A Finality build holds everything it needs, so nothing from upstream
Horizon is installed.

## Windows 11 x64

1. Download `horizon-launcher-setup.exe` (or `horizon-launcher-windows-x64.zip`)
   from the [releases](https://github.com/nihilitymeta/finality/releases). Take the newest there is: most releases only
   hold the game, since the launcher is published only when it changed. The launcher is unsigned: SmartScreen shows a warning, choose *More info → Run anyway*.
2. Open the launcher. With no version installed, it downloads the newest Finality release from GitHub by itself and asks
   you to trust it.
3. To get it yourself, on the **Versions** page press **Get Finality**, press **Import a game build…** or drop `horizon-finality-windows-x64.zip` on the launcher window and accept the
   trust question, or from a terminal:

   ```powershell
   horizon-launcher import-build --trust-unsigned horizon-finality-windows-x64.zip
   ```

4. The build appears in **Versions** under *Imported builds* as **Finality · <date>** and is selected for the
   current instance. Press Play. If the version has no prepared resources yet, the launcher prepares them from your
   own Minecraft: Java Edition install (or `horizon-launcher prepare --download` with an owning account).

### Launcher updates

A Finality launcher updates itself from **this repository's releases**, never from upstream's. It is built with its
release tag (`FINALITY_LAUNCHER_TAG`, e.g. `finality-dev-12`) and shows it in the version line (sidebar and
Settings → About: `0.2.0 · Finality finality-dev-12`). At every start it looks, in the background, for a newer
release with the launcher archive (the most recently **published** one, whatever its tag); when there is one it downloads it and puts it in place (`finality_update.rs`),
and the version line then says `… · finality-dev-14 after restart`. Restart the launcher to use it, and the line
shows the new tag. A failed check shows `update check failed: …` there. Skipped for package-managed and Flatpak
launchers ([update the bundle by hand](#updating-the-flatpak)), builds without a tag, and when `HORIZON_LAUNCHER_NO_SELF_UPDATE` is set. The archive is fetched over https
from this repository's release downloads; nothing signs it.

### Offline single-player (no Microsoft sign-in)

This project has no Microsoft app ID, so Finality builds play **offline, single-player only**, with no account: the
launcher starts the game with `--developer-single-player` and Play needs no sign-in. Multiplayer and account
features are refused by the game itself. Set the environment variable `FINALITY_ONLINE=1` to use the account path
instead. The game's resources are still prepared from your own Minecraft: Java Edition install.

Importing a newer Finality zip adds another Finality entry; remove old ones in Versions. Imported builds are never
replaced, pruned or deselected by launcher updates, and this launcher never replaces itself with upstream's
(`FINALITY_NO_SELF_UPDATE`, compiled in).

### Upstream's versions

With **Install new versions automatically** on, the launcher keeps upstream's versions up to date while an instance plays
one of them, and leaves them alone while it plays Finality. They can still be installed on the **Versions** page.

A game program without the files of a release (one you built yourself, say) is imported on an installed version for the
same Minecraft version, which `import-build --version <version>` can name. The launcher says so if there is none.

## Linux

`finality-linux.yml` builds `horizon-launcher-linux-x86_64.tar.gz`, the AppImage,
`horizon-finality-linux-x86_64.tar.gz`, and the single-file Flatpak bundle `finality-linux-x86_64.flatpak`
(targeting `org.freedesktop.Platform//26.08`).

### Flatpak (Debian 13 / modern Linux)

1. Install the bundle (Flatpak pulls `org.freedesktop.Platform//26.08` from Flathub if not already installed):

   ```sh
   flatpak install --user finality-linux-x86_64.flatpak
   ```

2. Import the bundled Finality game:

   ```sh
   flatpak run --command=horizon-launcher io.github.whos_carmen.Finality \
     import-build --trust-unsigned /app/share/finality/horizon-finality-client
   ```

3. Run Finality from your application menu or with `flatpak run io.github.whos_carmen.Finality`. The build is in
   **Versions** as **Finality · <date>**. The sandbox has read-only access to common
   Minecraft launcher folders (including `~/.minecraft` and Flatpak Prism Launcher) so resource preparation
   finds your Minecraft install automatically. Flatpak keeps its own data under
   `~/.var/app/io.github.whos_carmen.Finality/data`.

### Updating the Flatpak

The app's own files are read-only and the bundle names no repository, so neither the launcher nor `flatpak update`
can replace it. **Get Finality** still fetches new games. For a new launcher, download the new bundle, then:

```sh
flatpak install --user --or-update finality-linux-x86_64.flatpak
```

Worlds, settings and installed versions are kept.

### Tarball / AppImage

Use `horizon-launcher-linux-x86_64.tar.gz`, the AppImage, and `horizon-finality-linux-x86_64.tar.gz` as in
the Windows steps above.

## Updating from 26.3

1. **Back up your worlds.** Opening one in 26.4.1 converts it, and there is no way back. The launcher can do it:
   `horizon-launcher worlds backup "<world>"`.
2. Install Minecraft 26.4.1 in the launcher you own it in, and start it once.
3. Download the Finality launcher by hand, once, from the release `finality-2026-12-25` or a later one. Launchers from
   before it refuse every download, because the repository has moved from `whos-carmen/finality`.
4. On the **Versions** page press **Get Finality**.

The 26.3 builds stay in **Versions**. Only use them with worlds that 26.4.1 has not opened.

## Publishing a release

Run both workflows with the same tag. They build only the game unless `launcher=true` is given, which is needed when
`launcher/` or a crate it uses changed:

```sh
gh workflow run finality-linux.yml --ref main -f tag=finality-2026-12-22
gh workflow run finality-windows.yml --ref main -f tag=finality-2026-12-22
```

`-f computer_tests=true` makes the Windows run test in-game computers, their disks and scripts as well. Use it after changing
them.

Without a new launcher the release has no launcher files, and installed launchers stay on the version they have. The
Flatpak bundle holds both, so it is rebuilt around the newest released launcher.

`finality/package.sh` puts the game together with the files the launcher needs. Among them are the *exporters*: small Java
programs that read a player's Minecraft when its resources are prepared. They are kept compiled in
`finality/exporters.tar.gz`, and the release stops when they do not belong to their sources any more, as after a sync with
upstream. With Minecraft played once from its launcher and a JDK, compile them again:

```sh
cargo run --release -p horizon-prepare -- --prepare --server-jar PATH/TO/server.jar
cargo run --release -p horizon-prepare -- compile-exporters   # prints the folder, which has client/, server/ and manifest.json
```

and pack those three, in a folder `exporters`, into `finality/exporters.tar.gz`.

## What CI checks

Each workflow's `smoke` job installs the launcher (the one just built, or else the newest released one) in a scratch home, imports the Finality
game with nothing else installed, and fails unless the imported version is installed, selected, byte-identical to the
built game and answers `--help`. CI has no Minecraft install, so resource preparation and Play are not run there.

## Known limits

- Unsigned: Windows SmartScreen / Smart App Control warn.

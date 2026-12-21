# Installing a Finality build

Finality's launcher and game are unsigned builds from this repository's GitHub releases
(`finality-windows.yml`, `finality-linux.yml`). The launcher still downloads **upstream Horizon's signed Nightly**
as a *base*; the Finality game is imported over that base. Nothing here changes what upstream's server serves.

## Windows 11 x64

1. Download `horizon-launcher-setup.exe` (or `horizon-launcher-windows-x64.zip`) and `horizon-finality-windows-x64.zip`
   from the release. The launcher is unsigned: SmartScreen shows a warning, choose *More info → Run anyway*.
2. Open the launcher. On first start it installs upstream's latest Nightly (Versions page). Wait for it to finish.
3. Import the game: on the **Versions** page press **Get Finality** (downloads the newest release from GitHub and asks
   you to trust it), or press **Import a game build…** / drop `horizon-finality-windows-x64.zip` on the launcher window and accepting the
   trust question, or from a terminal:

   ```powershell
   horizon-launcher import-build --trust-unsigned horizon-finality-windows-x64.zip
   ```

4. The build appears in **Versions** under *Imported builds* as **Finality · <date>** (details: *Game files from <base>*) and is selected for the
   current instance. Press Play. If the version has no prepared resources yet, the launcher prepares them from your
   own Minecraft: Java Edition install (or `horizon-launcher prepare --download` with an owning account).

### Offline single-player (no Microsoft sign-in)

This project has no Microsoft app ID, so Finality builds play **offline, single-player only**, with no account: the
launcher starts the game with `--developer-single-player` and Play needs no sign-in. Multiplayer and account
features are refused by the game itself. Set the environment variable `FINALITY_ONLINE=1` to use the account path
instead. The game's resources are still prepared from your own Minecraft: Java Edition install.

Importing a newer Finality zip adds another Finality entry; remove old ones in Versions. Imported builds are never
replaced, pruned or deselected by launcher updates, and this launcher never replaces itself with upstream's
(`FINALITY_NO_SELF_UPDATE`, compiled in).

## Linux

`finality-linux.yml` builds `horizon-launcher-linux-x86_64.tar.gz`, the AppImage and
`horizon-finality-linux-x86_64.tar.gz`; use them as above. Flatpak packaging is not written yet.

## What CI checks

Each workflow's `smoke` job installs the freshly built launcher in a scratch home, lets it install upstream's latest
base, imports the Finality game, and fails unless the imported version is installed, selected, byte-identical to the
built game and answers `--help`. CI has no Minecraft install, so resource preparation and Play are not run there.

## Known limits

- Unsigned: Windows SmartScreen / Smart App Control warn.
- The imported game plays with the base's prepared-resource layout. If upstream's latest Nightly is much newer than
  the commit this repo is based on (`finality/UPSTREAM.md`), pick an older installed base with
  `import-build --version <base>`.

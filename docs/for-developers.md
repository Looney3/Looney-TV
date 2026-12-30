# For developers

Looney TV is written in Rust, with its screens in [Slint](https://slint.dev).

| Folder | What it is |
| --- | --- |
| `source/crates/launcher` | The screens, shared by every device |
| `source/crates/core` | Rows, search, recommendations, live TV, sports, YouTube |
| `source/crates/resolve` | Finds something playable for a title |
| `source/crates/store` | The local database |
| `source/crates/migrate` | Builds a database from the older app's files |
| `source/crates/desktop` | The Windows app: player, web pages, paid services, voice, remote |
| `windows` | The Windows installer |
| `tv` | The Fire Stick and X96 installer |
| `tools` | Packing a release |

## Build the Windows app

Install [Rust](https://rustup.rs) and the Visual Studio 2022 Build Tools with **Desktop development with C++**. Then:

```powershell
cd source\crates\desktop
cargo build --release --locked
cargo test --release --locked
```

The app is `target\release\LooneyTV.exe`. To pack it, give the script an installed copy to take mpv, yt-dlp, the fonts, the
ad blocker and the voice engine from:

```powershell
tools\make-windows-release.ps1 -Exe source\crates\desktop\target\release\LooneyTV.exe -Starter starter.db
```

`starter.db` is the first-run database. Take it from the last release (`app\seed\looney.db`). It holds only a public list of
titles per service and the free public live channels. Never use a database from a PC someone has used.

Set `LOONEYTV_DATA` to an empty folder to run a test copy without touching your own data.

## What is not here yet

The Fire Stick and X96 apps share `launcher`, `core`, `resolve` and `store`, but their Android parts (the web player, the
helper app, the build scripts and the `.apk` files) are not in this repository yet. When they are added:

1. Copy only tracked source files. Leave out logins, cookies, databases, backups, signing keys and `peer.json`.
2. Replace real names and network addresses in tests and scripts.
3. Put the `.apk` files in `tv/apps/firestick` and `tv/apps/x96`, zip each with its installer, and attach the zips to a release.
4. Remove the "Not ready yet" notes from the two guides and the README.

## Private data

Nothing personal belongs in this repository. Profile names live in `profiles.json` in the app's data folder on each PC:

```json
{ "default": "Alex", "hulu": "Movie Room" }
```

`default` is used for every service that has no entry of its own.

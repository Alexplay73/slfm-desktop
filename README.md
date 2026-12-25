# SLFM Desktop

A desktop inventory manager for **Second Life** and **OpenSim** grids, written in Rust with
[egui](https://github.com/emilk/egui). It is a graphical front end for the same LibreMetaverse
bridge that powers the terminal version: browse your inventory as a real folder tree, filter the
whole inventory with a rich set of conditions, and rename / move / copy / delete live on the server.

![SLFM Desktop — filtered view](docs/screenshot.png)

## What it does

- **Folder tree** (left): the real inventory hierarchy, expand/collapse, click to open,
  double-click to expand or jump into a folder.
- **Login screen**: sign in as any avatar — pick a saved account or type name / password / grid
  URI (Second Life or an OpenSim grid). Accounts are remembered in
  `%LOCALAPPDATA%\hermes\slfm\accounts.json` and each avatar keeps its own scan cache, so alt
  inventories are one click away. The top bar's **⇄ Account** button logs out and returns to
  the login screen.
- **Table** (center): Name · Type · Perms (C/M/T) · Sale · Date · Folder path, per-row checkbox,
  multi-select, double-click a folder to open it or an item to show its details.
- **Advanced filter panel** (right), see below.
- **Live edits** (all write to the grid): new folder, rename (F2), copy →, move →, delete
  (confirmed; system folders are protected), info, refresh (F5), Ctrl+F to focus the search box.
- **Open in Notepad** (`📝 Open in Notepad (F4)` button, F4, or the button in the Info dialog):
  downloads the text of a Notecard or the source of a script from the grid and opens it in
  Windows Notepad (`%LOCALAPPDATA%\hermes\slfm\cache\text\<name>.txt|.lsl`). Read only — edits
  are never uploaded back.
- **CSV export** of the current result set (UTF-8 with BOM, opens cleanly in Excel).
- **Whole-inventory scan** with a persistent cache, so cross-folder filters are instant after the
  first scan.

## Filters

| Group | Options |
|---|---|
| **Text** | search terms across Name / Description / Creator / UUID / Path; match mode: contains (words AND), starts with, ends with, exact, wildcard (`*`, `?`), regex; case sensitive |
| **Scope** | current folder listing · selected folder + subtree · whole inventory (needs a scan) |
| **Type** | multi-select over all SL inventory types (Object, Clothing, Bodypart, Texture, Sound, Animation, Notecard, LSLText, Landmark, Gesture, …) plus All / Items only / Folders only |
| **Permissions** | Copy (C), Modify (M), Transfer (T) each Any / Yes / No, with one-click `CMT` and `no-copy` |
| **Sale** | for sale / not for sale / Original / Copy / Contents, optional L$ price range (max 0 = unlimited) |
| **Date** | creation date range (`YYYY-MM-DD`) with 7 days / 30 days / 1 year shortcuts |
| **Other** | `flags ≠ 0`, empty asset UUID (objects), description present/absent, created by me, creator UUID contains, hide system folders |
| **Sort** | Name / Type / Date / Perms / Path / Sale, descending, folders first |

Fourteen ready-made **presets** (full perms, no-copy, for sale, last 30 days, objects, clothing,
animations, notecards & scripts, textures, created by me, empty description, empty asset UUID,
hide system folders, transferable) fill the panel in one click — then you can keep tweaking.

> Note: SL reports `(No Description)` for items without a description; that placeholder counts as
> empty, so the "empty description" filters behave as you expect.

## Requirements

- Windows 10/11 (the paths and the bridge launch are Windows oriented).
- [.NET 8 runtime](https://dotnet.microsoft.com/download) — the bridge is a .NET console app.
- A Second Life (Agni) or OpenSim account.

## Install

1. **Build the bridge** (C# console app on [LibreMetaverse](https://github.com/GwynethLlanos/LibreMetaverse) 3.5.1)
   and drop it where the GUI looks for it:

   ```bat
   cd bridge
   dotnet build -c Release -o build
   mkdir "%LOCALAPPDATA%\hermes\slfm\bin\bridge"
   copy build\Bridge.dll "%LOCALAPPDATA%\hermes\slfm\bin\bridge\"
   copy build\*.dll "%LOCALAPPDATA%\hermes\slfm\bin\bridge\"
   ```

2. **Create a credentials file** (the password is prompted, never echoed or written to chat/logs):

   ```bat
   python tools\slfm_creds.py --user "First Last"
   ```

   This writes `%LOCALAPPDATA%\hermes\slfm\default.json` = `{"uri", "user", "pass"}`.
   For an OpenSim grid add `--name opensim --uri http://your-grid:9000/`. The login screen can
   also create this file for you: it prefills from `default.json` (or the last saved account)
   and writes `default.json` on **Connect** (or `session.json` when *Remember this account* is
   unchecked).

3. **Build and run the GUI**:

   ```bat
   cargo build --release
   target\release\slfm-desktop.exe
   ```

   Or grab the prebuilt Windows bundle from [Releases](https://github.com/Alexplay73/slfm-desktop/releases): unzip it, run `install.cmd`, then `python tools\slfm_creds.py --user "First Last"`.

## Command line

```
slfm-desktop.exe                    open the GUI (login screen first)
slfm-desktop.exe --auto             skip the login screen, connect with the saved credentials
slfm-desktop.exe --scan             open the GUI and scan the whole inventory on connect
slfm-desktop.exe --creds <json>     use another credentials file (implies --auto)
slfm-desktop.exe --preset <n>       start with preset n applied (whole-inventory scope)
slfm-desktop.exe --shot <png>       open the GUI, save a screenshot once loaded, exit
slfm-desktop.exe --selftest         headless: connect, scan, run presets/searches, write CSV
slfm-desktop.exe --write-test       headless: mkdir → copy → rename → delete a temp folder, then clean up
slfm-desktop.exe --text-test <id>   headless: download a notecard/script by item UUID, write it, open Notepad
```

## Architecture

```
slfm-desktop.exe (Rust, eframe/egui)
        │  JSON-lines over stdin/stdout: {"op": "list", "folder": "…"} → one reply line
        ▼
dotnet Bridge.dll --creds <default.json>      (C#, LibreMetaverse 3.5.1)
        ▼
Second Life Agni / OpenSim  (login + inventory capabilities)
```

- The bridge owns the protocol and the LibreMetaverse calls; the Rust side only speaks JSON lines.
  Bridge ops used: `list`, `info`, `mkdir`, `rename`, `copy`, `move`, `delete`, `readasset`, `ping`, `quit`.
- `readasset` (notecard text / script source): SL gives scripts **asset UUID zero**, so the bridge
  requests through the inventory-item source (`RequestInventoryAssetAsync` → UDP transfer with the
  100-byte agent/item/asset param block, the same call the official viewer's
  `LLAssetStorage::getInvItemAsset` makes). Offline-scanned items are fetched first with
  `FetchItemAsync`. Notecard payloads are `Linden text version 2` documents, decoded with
  `AssetNotecard.Decode()`; scripts are plain UTF-8 `AssetScriptText`. Script source needs Copy
  **and** Modify permission — without Modify SL refuses and the UI shows the error.
- `src/bridge.rs` spawns the bridge hidden (`CREATE_NO_WINDOW`), one worker thread serialises calls
  and forwards events to the UI thread over an `mpsc` channel.
- `src/filter.rs` holds the filter model, presets, the matching engine and CSV export.

### How the scan works

A scan is a breadth-first walk from the inventory root, one `list` call per folder. Second Life
answers in roughly **0.33 s per folder**, so a 3 200-folder / 22 500-item inventory takes about
**17 minutes** — the protocol, not the client, is the limit. (Parallelising the bridge calls with
`Task.WhenAll` was measured at concurrency 4, 8 and 16 and gave zero speed-up, because
LibreMetaverse serialises inventory requests internally.)

That is why the scan is cached to `%LOCALAPPDATA%\hermes\slfm\cache\scan-<agent-uuid>.json`
(~12 MB, plain JSON): the next launch loads it instantly and whole-inventory filters work
immediately. A partial cache is written every 150 folders; **Stop** keeps the partial state and
**Scan (resume: N folders)** continues where it left off, **restart** starts over. Any mutation
(create/rename/move/copy/delete) marks the cache stale and the UI shows a warning until you rescan.

## Verified behaviour

Measured against a real Second Life inventory (3 179 folders / 22 498 items):

| Check | Result |
|---|---|
| `--selftest` (scan, 14 presets, 4 search modes, CSV, cache) | 3 179 folders / 22 498 items in 1 059 s, 0 errors |
| Full-perms preset (CMT) | 7 713 items |
| No-copy preset | 14 785 items |
| For-sale preset | 216 items |
| Objects / Clothing+Bodyparts / Animations | 7 523 / 3 136 / 3 800 |
| `--write-test` on the live server | 7/7 steps (mkdir → copy → rename → delete), inventory left clean |
| `--text-test` on the live server (notecard `23184c14…`, script `0e8b3508…`) | notecard 2 502 B → 1 653 chars, `radio.lsl` 14 555 B → valid LSL source, Notepad opened on both |

## Limitations

- Copy works on items only — the bridge has no folder-copy call.
- MFA-protected logins are not supported (the bridge has no MFA challenge flow).
- The scan cache is keyed by agent UUID, so it is per-account and per-machine.
- Windows only for now: the bridge is launched from `%LOCALAPPDATA%` and the UI fonts are read from
  `C:\Windows\Fonts` (it falls back to egui's built-in fonts elsewhere).

## Layout

| Path | What |
|---|---|
| `src/main.rs` | CLI, headless self-tests, eframe bootstrap |
| `src/app.rs` | the whole UI: tree, table, filter panel, dialogs, scan state, cache |
| `src/bridge.rs` | bridge process + JSON-lines client + GUI worker thread |
| `src/model.rs` | `Entry` (folder or item) and helpers |
| `src/filter.rs` | `Filter`, `Compiled`, presets, `apply`, CSV export |
| `bridge/` | C# bridge (LibreMetaverse) speaking the JSON-lines protocol |
| `tools/slfm_creds.py` | masked credentials-file creator |

## License

MIT — see [LICENSE](LICENSE).

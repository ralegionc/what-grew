# what-grew: technical write-up

For a plain-language introduction, start with the [README](../README.md).

**Your disk lost 14 GB this week. Which folder ate it?**

`whatgrew` is a small, open source disk cleaner for Windows, built for developer and ML machines
but useful on any PC. It answers two questions:

1. **What grew?** It snapshots folder sizes and shows the few folders that explain the change,
   not a list of every parent folder. It is useful from the first run: one snapshot already
   shows which folders gained new files in the past week.
2. **What can I safely remove?** It knows where 41 tools keep their caches: pip, uv, npm,
   Hugging Face, PyTorch, Gradle, Cargo, Playwright, VS Code, JetBrains, the main browsers,
   Discord and Slack, GPU shader caches, and more. It also finds `node_modules`, venvs and Rust
   `target` folders in projects you have not touched for a month, old installers in
   Downloads, and old IDE or SDK versions that a newer one has replaced. Each item says in
   plain words what removing it costs you.

Nothing is deleted straight away. Removed items go to an **Undo box** on the same drive, which
is instant. You can put them back with one click. The box empties itself after 7 days, or you
can empty it right away to get the space back.

## For everyone: the browser app

![The whatgrew browser app](../docs/screenshot.png)

Double-click `whatgrew.exe`. Your web browser opens a page that runs entirely on your own PC:

- **How full your drives are**, as a bar per drive.
- **A drive switch** (*All drives*, *C:*, *D:*) when there is more than one. It limits the big
  button, *Pick for me*, the list and the growth section to that drive, and is remembered. The
  Undo box always shows everything. *Check drive D: too* adds a drive that is not measured yet
  (its folders and its old coding projects). A drive added later shows its new files first and
  is compared once it has two measurements, so adding it never looks like sudden growth.
- **One button**, "Free up 7.8 GB", that removes only the easy calls: leftovers apps rebuild by
  themselves, old versions replaced by newer ones, and packages in coding projects you have not
  opened for a month. A confirm box lists what goes, in plain words, before anything happens.
- **What has been filling your disk**, with readable names ("Ollama › updates_v2", not a
  hash) and a *Show folder* button that opens it in Explorer.
- **Everything it found**, grouped with plain names like "Website leftovers in your browsers"
  and "Old installers in Downloads". Each group has a one-line explanation and a coloured
  label: green *Safe to remove*, yellow *Comes back when needed*, blue *For your information
  only*. Tick exactly what you want.
- **Why your disk is full, in one sentence**: "Most of the space we can explain is AI models
  (18.6 GB), the hibernation file (12.3 GB) and coding tools and packages (9.4 GB)."
- **Repeat downloads** (`setup (1).exe` next to `setup.exe`, only when the contents match) and
  **big files you may have forgotten** (over 1 GB, unchanged for a year). Big files are your
  own, so they are shown with a *Show* button and never removed for you.
- **The Undo box**, with *Put back* and *Empty now*. Emptying tells you the result: "Drive C:
  had 114 GB free, now 121 GB."
- **What whatgrew has done**: a short log of every removal, put-back and emptying, and how much
  space it has given back so far.
- **What whatgrew never touches**: documents, photos, passwords, installed programs, your code,
  and anything it does not recognise.
- A three-point welcome on first start, and an *Add to Start menu* button.

## Keep it around

```powershell
whatgrew install          # copy to your programs folder, add a Start menu shortcut, measure daily
whatgrew install --remove # undo all of that
whatgrew note --sample    # see what the weekly notification looks like
```

After `install`, whatgrew measures your folders every day at 13:00. Once a week, if your disk
grew by 2 GB or more, Windows shows a short note: "Your disk grew 6.1 GB this week, mostly
Ollama › updates_v2 (+1.9 GB)." Turn it off with `"weekly_note": false` in the config.

It opens with your last results at once and checks again in the background, filling in each
area as soon as it is measured. Close the tab and the program stops by itself a couple of
minutes later. Nothing leaves your computer: the page only talks to whatgrew on
`127.0.0.1`, and only the window whatgrew opened can use it, because it needs a secret key
created at each start.

Real output from one machine, comparing two snapshots 14 hours apart (paths shortened):

```
> whatgrew grew --since 1h --min-mb 100
From Thu 10 Dec 22:49 to Fri 11 Dec 13:03 (14 h)
  C:\Users\me                              +1.5 GB  now 121 GB

   +1.9 GB  ~\AppData\Local\Ollama\updates_v2\3039692b... (new)  [ollama-updates]
   -545 MB  ~\AppData\Local\BraveSoftware\Brave-Browser\Application\158.1.100.62 (gone)
```

The same machine, first run, before any second snapshot existed:

```
> whatgrew grew
Only one snapshot, so this shows files created in the 7 days before it.

  C:\Users\me                             +14.2 GB  now 121 GB
   +1.9 GB  ~\AppData\Local\Ollama\updates_v2\3039692b... (new)
   +1.3 GB  ~\AppData\Local\Temp (spread inside)  [temp]
   +1.2 GB  ~\AppData\Local\Programs\Ollama\lib\ollama\cuda_v12 (new)
   +556 MB  ~\AppData\Local\BraveSoftware\Brave-Browser\Application\159.1.101.63\Installer (new)
   +529 MB  ~\AppData\Roaming\Zoom\bin (new)
```

And what it offers to clean there (`whatgrew scan`): 22.9 GB that whatgrew can clean, 7.8 GB of
it suggested. It also lists 30.6 GB of Docker disk and a 12.3 GB hibernation file, which it only
measures and explains.

## Install

Download `whatgrew.exe` from [Releases](https://github.com/ralegionc/what-grew/releases) and
double-click it. It is one ~2 MB file with no installer and no runtime. Windows may say
"Windows protected your PC" because the file is not code-signed yet: click *More info*, then
*Run anyway*. To keep it, click *Add to Start menu* in the app, or run `whatgrew install`.

Or build it:

```powershell
cargo install --git https://github.com/ralegionc/what-grew
```

## Use

```powershell
whatgrew                      # the browser app (the default; also: whatgrew web --port 8123 --no-open)
whatgrew tui                  # the same in the terminal
whatgrew snap                 # measure your folders now (about 20 s for 120 GB)
whatgrew schedule             # let Task Scheduler take a snapshot every day at 13:00
whatgrew grew --since 7d      # what changed over the last week
whatgrew grew --recent        # new files in the week before the newest snapshot
whatgrew scan --items         # what can be cleaned, item by item (changes nothing)
whatgrew clean --suggested    # dry run of everything suggested
whatgrew clean pip npm        # dry run of two caches
whatgrew clean hf:Qwen --yes  # quarantine only the Hugging Face models matching "Qwen"
whatgrew quarantine list
whatgrew quarantine restore <batch>
whatgrew quarantine purge <batch> --yes        # free the space for good
whatgrew snap --purge-older 14d                # snapshot and auto-purge old batches
whatgrew config --add-root D:\ --add-project-root D:\code
whatgrew report               # sizes per category, no file names, to share in an issue
```

Keys in the terminal view (`whatgrew tui`):

| Tab | Keys |
|---|---|
| 1 What grew | `Enter` on a folder jumps to the rule that can clean it, `[` `]` pick the snapshot to compare with, `w` switches between comparison and new files, `s` takes a snapshot |
| 2 Clean | `→` `←` open and close a rule, `Space` selects an item or a whole rule, `a` selects the suggestions, `c` quarantines, `D` deletes immediately (after a confirm), `R` rescans |
| 3 Quarantine | `r` restores a batch, `p` purges it |

## Suggestions

The big button in the browser app, `a` in the terminal view and `clean --suggested` pick only what is easy to justify:

- every item of a **safe** rule (the tool rebuilds it by itself);
- **superseded versions**: within the same folder, `PyCharm2024.3` when `PyCharm2025.2` is
  there, `chromium-1200` when `chromium-1228` is there, Gradle `8.2` caches next to `9.1.0`.
  Versions are compared as numbers, so 10 beats 9;
- build folders in **projects untouched for 30 days** (configurable).

Anything you put back from the Undo box is remembered and not suggested again for a year (it
shows "you put this back on 12 Dec").

**Need a set amount?** Type it next to *Pick for me* ("20 GB") and the app ticks the cheapest
mix: safe items first, suggested ones first, then the longest-unused, and hands back anything
not needed to reach the target. Nothing is removed until you press *Remove selected*.

## Help improve it

Run `whatgrew report` and paste the file into a
[Scan report](https://github.com/ralegionc/what-grew/issues/new?template=scan-report.md) issue.
It lists categories and sizes only, never file or folder names. If it ever suggested something
you need, open a [Wrong suggestion](https://github.com/ralegionc/what-grew/issues/new?template=wrong-suggestion.md)
issue.

Large items you might still use, like Hugging Face models, are never suggested. You select
those yourself.

## How safe is it?

Every rule has one of three safety levels:

| Level | Meaning | Examples |
|---|---|---|
| **safe** | The tool rebuilds it by itself, cheaply | pip, uv, npm, Bun, Go build cache, browser caches, Discord and Slack caches, temp files older than 3 days, crash dumps, error reports |
| **re-download** | Comes back on next use, but may mean a long download or rebuild | Hugging Face models, Gradle, Maven, Playwright browsers, Android system images, GPU shader caches, old installers in Downloads, old project `node_modules` |
| **manual** | Measured only. whatgrew shows the right command and never touches it | Docker and WSL virtual disks, conda and pnpm stores (hard-linked), Ollama models, rustup, Recycle Bin, hiberfil.sys, Windows Update |

Guard rails, all covered by tests:

- Only paths a rule produced can be touched, and each one must sit strictly inside the rule's
  folder. Drive roots, your profile, Windows, Program Files and AppData themselves are refused
  outright.
- Symlinks and junctions are never followed. OneDrive "online only" files are not counted as
  used space.
- The project finder only flags `node_modules` next to a `package.json`, venvs with a
  `pyvenv.cfg`, and `target` folders with a `Cargo.toml` and Cargo's `CACHEDIR.TAG`. It never
  enters hidden folders such as `.vscode` or `.cursor`, whose extensions also have
  `node_modules`, and it never enters build outputs.
- Files in use (an open browser, a running app) are skipped and reported, not forced.
- Restoring never overwrites. If the tool has already recreated its cache, the old copy comes
  back next to it as `<name>.restored-<batch>`.
- Locations follow your settings: `HF_HOME`, `PIP_CACHE_DIR` (and `cache-dir` in `pip.ini`),
  `npm_config_cache`, `CARGO_HOME`, `GRADLE_USER_HOME`, `OLLAMA_MODELS` and others. If you moved
  a cache to another drive, both the old and new locations are shown.

## How "what grew" works

A snapshot records every folder of at least 2 MB, up to 12 levels below each root, in a small
JSON file (about 600 KB for a 120 GB profile). For each folder it also records how many bytes
are in files **created** in the previous 7 days.

To explain a change, whatgrew starts at each root and descends into every subfolder whose own
change is at least the threshold (50 MB in the view). A folder is reported when none of its
subfolders explains its change. When big subfolders explain only part of it, the rest is
reported as *spread inside*. The reported changes add up to the total, so nothing is counted
twice.

With only one snapshot, the same method runs on the bytes in new files. This uses creation
time, not modification time. A three-month-old 30 GB Docker disk that was written to today is
not new data, and an earlier version that used modification time listed it as +30.6 GB.

Limits:

- The new-files view cannot see deletions or files that only grew in place. The comparison
  view sees both.
- A folder below 2 MB in the older snapshot shows as *new*, so its growth is overstated by at
  most 2 MB.
- Hard-linked files are counted once per link.
- Sizes are file sizes, not space allocated on disk.

## Where things live

Snapshots, settings, the last scan (so the app opens instantly) and the Undo box index go in
`%LOCALAPPDATA%\whatgrew`. Set
`WHATGREW_HOME` to put them elsewhere. Items in the Undo box stay on their own drive: in
`whatgrew\quarantine\store` on the data folder's drive, and in `X:\.whatgrew-quarantine` on any
other drive.

## Adding a cache

Rules live in [`src/rules.rs`](../src/rules.rs) as plain data:

- an id;
- default paths, with `%VAR%`, `~`, one `*` per path component, and `*:` for every drive;
- the environment variables that move the cache;
- a kind: `Contents`, `Subdirs`, `OlderThan(days)`, `OldFiles { days, exts }`, `Info` or
  `Total`;
- a safety level, a short note and the official clean command.

Tests check that every *manual* rule is information-only and that no text uses an em dash. Pull
requests for more tools are welcome.

## Development

```powershell
cargo test     # 30 tests, including one that runs the real web server and checks its security gates
cargo clippy --all-targets -- -D warnings
```

CI runs both on Windows, Linux and macOS. Pushing a tag such as `v0.2.0` builds `whatgrew.exe`
and attaches it, with a SHA-256 checksum, to a GitHub release.

## Speed

A check of 39 kinds of leftovers takes about 7 seconds on a warm disk and about 20 seconds
right after a restart. Almost all of that is the disk listing hundreds of thousands of tiny
files in package caches. More threads did not help (measured: 7.4 to 8.4 s from 16 to 64
threads). Reading faster would need direct access to the drive's file table, which needs admin
rights. So the app hides the wait instead: it shows the previous results immediately, refreshes
each area as soon as it is measured, and runs the daily folder measurement after the check
rather than at the same time. Set `WHATGREW_TIMING=1` to see how long each area takes.

## Status

Windows first. The code is meant to build on Linux and macOS, and the XDG and
`~/Library/Caches` paths are included, but Task Scheduler and most rules are Windows-only.
`install` and `install --remove` were tested end to end in a throwaway folder (copy, Start menu shortcut, removal). Not tested yet: the daily Task Scheduler entry they create. The exe is not code-signed yet, so Windows SmartScreen warns on first run.

## License

MIT

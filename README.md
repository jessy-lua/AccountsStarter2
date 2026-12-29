# AccountsStarter

Windows GUI launcher (Rust + egui) for running several Steam accounts — each
together with CS2 — at the same time. Every account runs as its own Windows
user (`b_<login>`) and logs in automatically using Steam's refresh token.

## Features

* Accounts are read from Steam's `config\loginusers.vdf` (account name,
  nickname, avatar from Steam's avatar cache). Each card shows the SteamID64
  and the **CS2 friend code** (click a chip to copy it).
* **Multi-instance**: several Steam clients and several CS2 instances run at
  the same time on one desktop. Each account uses a separate IPC name
  (`-master_ipc_name_override t<login>`), and the CS2 singleton mutex
  (`csgo_singleton_mutex`) is closed so Steam lets another CS2 start.
* **Automatic login** without a password on the command line: the account's
  newest refresh token is found on the machine, protected with DPAPI *as that
  account's Windows user*, and written into its Steam `local.vdf`
  (`ConnectCache`). After a sign-in, the rotated token is harvested back.
* **Per-account Windows user** (`b_<login>`, created automatically on first
  launch, password `123`) keeps every Steam session's settings and registry
  separate.
* **Running accounts panel**: live list of running accounts with **Stop** and
  **Restart**; progress bar while launching.
* **Window arrangement**: each new CS2 window is placed into a free spot computed
  from the CS2 windows actually on screen right now and their real sizes
  (`SetWindowPos` once its window appears and its size settles, wrapping to the
  next row when the screen width is full). Windows taking up the full screen
  (e.g. CS2 in borderless fullscreen) are ignored completely. If the screen is
  packed with no free space, new windows cascade on top with a 20px offset
  (never off-screen, always with a 20px strip left clickable). There is no
  running slot counter, so stopping and relaunching an account reuses the
  freed position instead of moving further right every time.
* **Low video settings**: writes a low-spec `cs2_video.txt` (CS2 `Version` `17`,
  640×480 windowed) into the account's `Steam\userdata\<SteamID32>\730\local\cfg\`
  (read by CS2 at its next start, original kept as `cs2_video.txt.bak`).
  `VendorID` and `DeviceID` (decimal) are filled in from the machine's active
  physical graphics card (the working PCI adapter driving the display with
  dedicated VRAM, chosen via SetupAPI + DXGI + DisplayConfig), ignoring
  integrated GPUs, virtual monitors/adapters (`ROOT\...`, USB display links) and
  software rasterizers — so CS2 does not auto-reset the settings on launch.
* **Open user data**: opens the account's folder in `Steam\userdata` in
  Explorer.
* **Opt-in logging**: silent by default. `-log` appends to
  `accounts_starter.log` next to the exe; `-console` logs to a console only
  (combine both for file + console). Arguments survive the UAC restart.
* All system work is done in-process with Win32 APIs (no `.bat`/`cmd`/`reg`
  helpers). The program only re-runs **itself** in two internal helper modes
  (`--protect` / `--harvest`) to use DPAPI inside the account's own user
  session.

## What the program does (and which ACLs it touches)

Requirements: Windows 10/11, the accounts must already be present in Steam's
`config\loginusers.vdf` (logged into Steam on this PC at least once), and the
program must run elevated (it asks for UAC at startup via `runas`; there is
no requireAdministrator manifest).

When you click **Start** on account `<login>`:

1. **Windows user and groups** (no ACLs involved):
   * Creates local user **`b_<login>`** with password **`123`** if it does not
     exist yet.
   * Adds `b_<login>` to the **`Administrators`** group.
2. **ACL (DACL) changes — only on these items, nothing else:**
   * `<Steam>\config\loginusers.vdf` and `<Steam>\config\config.vdf`:
     checks the DACL and, if needed, adds/replaces an **Everyone: Full
     Control** (`FILE_ALL_ACCESS`, inheritable) entry. Other principals keep
     their entries. Reason: Steam running as `b_<login>` must be able to read
     and write the shared config; a restrictive ACL drops Steam to the login
     window.
   * `C:\ProgramData\AccountsStarter\` (created if missing) and the helper exe
     copies inside it (`accounts_starter_helper_*.exe`):
     **Everyone: Read + Execute**. Reason: the launcher itself may sit on the
     admin's Desktop, whose ACL blocks other users — so the token helpers are
     started from a world-readable copy here.
   * No other folder or file ACLs are modified.
3. **Steam config files** (backed up once as `<name>.vdf.bak` next to them):
   * `loginusers.vdf`: the chosen account gets `RememberPassword=1`,
     `AutoLogin=1`, `AllowAutoLogin=1`, `MostRecent=1` and a fresh `timestamp`;
     the other accounts get `AutoLogin=0` / `AllowAutoLogin=0` (only the one
     being launched may auto-login).
   * `config.vdf`: writes the account's `SteamID` under `Accounts\<login>` and
     sets `WebStorage\Auth\AlwaysShowUserChooser = 0` so Steam does not show
     the account chooser.
4. **Registry (only the `b_<login>` user's own hive)**:
   * Enables `SeRestorePrivilege` and `SeBackupPrivilege` on its own process
     token, mounts `C:\Users\b_<login>\NTUSER.DAT` with `RegLoadKeyW` (or edits
     the live hive if that user is logged on) and writes under
     `Software\Valve\Steam`:
     `AutoLoginUser = "<login>"` (REG_SZ), `RememberPassword = 1` (REG_DWORD).
     Also deletes a stale `pid`/`ActiveUser` in `ActiveProcess` if the
     recorded process is dead.
   * Does not write machine-wide `HKLM` keys.
5. **Token files** (inside the `b_<login>` profile):
   * Searches user profiles' `local.vdf` `ConnectCache` entries and token `.bin`
     files for the newest valid refresh token of `<login>`.
   * Writes the plain token to
     `C:\Users\b_<login>\AppData\Local\Steam\accounts_starter_token_<login>.bin`
     and runs the `--protect` helper as `b_<login>`, which writes the
     DPAPI-protected `ConnectCache` entry into
     `C:\Users\b_<login>\AppData\Local\Steam\local.vdf`.
   * After launch, the `--harvest` helper (or an in-process fallback) reads
     back the rotated token to keep it fresh for the next start.
6. **Processes**:
   * Terminates this user's previous `steam.exe` / `steamwebhelper.exe` (used by
     **Start** on an already running account and by **Stop** / **Restart**).
   * Starts `Steam.exe` as `b_<login>` via `CreateProcessWithLogonW` with
     `-master_ipc_name_override t<login>`, `-applaunch 730` and low-load /
     window flags (no `-login`), plus `-noborder -x <x> -y <y>` computed from
     currently open CS2 windows; once CS2's window appears it is moved into a
     free spot for its measured size via `SetWindowPos` (no resize, no focus
     change).
   * Watches for CS2 and closes `csgo_singleton_mutex` handles in running CS2
     processes (needs `SeDebugPrivilege` to touch CS2 processes of other
     Windows users).

## How to build

### Locally

Prerequisites (Windows):

* [Rust](https://rustup.rs/) with the **MSVC** toolchain
  (`x86_64-pc-windows-msvc`, stable).
* **Visual Studio Build Tools** (C++ workload) including the **Windows SDK**
  (`rc.exe`, the resource compiler, is used to embed `app_icon.ico` via
  `app.rc`). No CMake or C++ libraries are needed for this crate.

Commands (from the repository root):

```powershell
cargo build --release
# -> target\release\accounts_starter.exe
```

Run tests with `cargo test --release`.

Notes:

* The release profile is size-optimized (`opt-level = "z"`, fat LTO,
  `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`). MSVC still
  writes an external `target\release\accounts_starter.pdb` — the `.exe` runs
  without it; do not distribute the `.pdb`.
* Keep `app.rc` and `app_icon.ico` next to `Cargo.toml` — they are embedded
  into the exe.

### GitHub Actions

`.github/workflows/build-windows.yml` builds the release exe on a
`windows-latest` runner (no extra setup needed) and uploads it as the
**`accounts_starter-windows-x86_64`** artifact. It runs on every push to
`main`/`master`, on pull requests and can be started manually (**Actions →
Build Windows → Run workflow**).

A second workflow, **Publish Release** (`.github/workflows/release.yml`), is
started manually (**Actions → Publish Release → Run workflow**, repository
admins only). It downloads `accounts_starter.exe` from the latest successful
**Build Windows** run, creates a GitHub Release with tag `v<version>` and
attaches `accounts_starter-<version>.exe`. Versions auto-increment as
`2.0.1 → … → 2.0.9 → 2.1.1 → … → 2.1.9 → 2.2.1`.

## Running

Run `accounts_starter.exe` and accept the UAC prompt. Optional switches:

* `accounts_starter.exe -log` — log to `accounts_starter.log` next to the exe.
* `accounts_starter.exe -console` — log to console only (no file).

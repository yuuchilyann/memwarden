# memwarden

Windows memory dashboard in Rust (egui 0.37). Read [docs/HANDOFF.md](docs/HANDOFF.md)
before changing code and update [docs/PLAN.md](docs/PLAN.md) progress when a task is done.

Key rules (details in HANDOFF.md):
- Only `priority.rs` and `trim.rs` may change other processes, only on user action, leaving no state that cannot be undone.
  `bridge.rs` only forwards user-triggered tab discard requests to the browser extension.
  `close.rs` only posts `WM_CLOSE` to an app's top-level windows after the user confirms that one app; never terminate processes.
  Only `integration.rs` writes the registry (two HKCU Native Messaging keys), only when the user toggles it.
  Only `pfnmap.rs` may enable a privilege (SeProfileSingleProcessPrivilege, on memwarden's own token, restored afterwards)
  and use the undocumented Superfetch queries, read-only, only when the user presses Scan; results stay in memory.
  Only `elevate.rs` may start a program: memwarden's own executable with `runas`, only after the user confirms
  in the restart dialog, passing only `--after <pid>:<start>`; it starts nothing else. At startup it waits (with a
  timeout) only for that previous memwarden instance, opened with `SYNCHRONIZE` through `process::open_instance`.
  `pooltag.rs` (pool tag totals via `NtQuerySystemInformation`) and `driverscan.rs` (reads `System32\drivers\*.sys` and their
  version resources, only when the user presses the button, on a background thread) are read-only: they never load, unload or
  change a driver or service, open no process, need no administrator rights, and keep results in memory only.
  Only `journal.rs` writes the memory journal (`%LOCALAPPDATA%\memwarden\journal\YYYY-MM-DD.jsonl`), only while the user has
  "Keep a journal" on (off by default); it deletes only its own `.jsonl` files (older than 30 days, or all after the user confirms).
  A record holds only numbers, program executable names with category, and pool tags: never command lines, PIDs, window titles,
  tab URLs or titles, user names or paths.
  Only `tray.rs` calls `Shell_NotifyIconW` (its own hidden window and icon, only after the user turned on "Close to tray" and pressed X);
  it touches no other process and writes no registry value or file.
  Open processes through `process::open_instance` (checks PID + start time); elsewhere use `PROCESS_QUERY_LIMITED_INFORMATION` only.
- Every user-visible string goes into all four `locales/*.yml` files.
- Never display, log or persist process command lines.
- Tab URLs and titles never leave the browser extension.
- egui 0.37 API differs from most online examples (see HANDOFF.md §6).
- `cargo build` must finish with no warnings.

# untraceable — Project Context

## Mission (Research Framing)
Cybersecurity research tool for studying telemetry surfaces, capture exclusion, process visibility, and local-only AI pipelines.
**Not** a production “undetectable cheating” product. Document residual detection surfaces honestly in `docs/detection-notes.md` and `docs/threat-model.md`.

Goals:
- Zero external network by default (in-process / localhost / loopback only).
- Memory-efficient Rust core.
- Screen-region → local OCR → local LLM → answer, with minimal residual telemetry.
- Stealth experimentation harness (Windows focus first): non-activating + capture-exclusion flags.
- Clean, movable “Dynamic Island” style floating notch UI.

## Core Architecture (Current State)
- Language / runtime: Rust (`rustc 1.100.1`, MSVC toolchain + Windows 11 SDK `10.0.26100.0`).
- Release profile: `lto = true`, `codegen-units = 1`, `strip = true`, `panic = "abort"`, `opt-level = "s"`.
- Shell: Tauri v2 + lean vanilla HTML/CSS/JS UI (`ui/`).
- Modules:
  - `src/capture/`       — Win32 GDI (`BitBlt` + `GetDIBits`) region capture + local WinRT `OcrEngine` (in-memory only, `InMemoryFrame` zeroes pixels on `Drop`).
  - `src/overlay/`       — Dynamic Island notch (`260x44` compact / `480x360` expanded), multi-monitor clamping & per-monitor position memory, triple-click home snap, copy/paste, click-through toggle (`WS_EX_TRANSPARENT`), `WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`, and `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` with `WDA_MONITOR` fallback.
  - `src/inference/`     — Embedded in-process **Gemma 4** (`google/gemma-4-E2B-it` with 4-bit ISQ via `mistralrs 0.8.1`, `with_force_cpu()`, `DeviceMapSetting::dummy()`, `snapshot_has_weights()` check, `HF_HUB_OFFLINE=1` when cached) + loopback-only Ollama / OpenAI-compatible HTTP client (`local_only = true`), ephemeral RAM-only session buffers, and idle/panic model unload.
  - `src/telemetry_lab/` — RSS/private memory (`GetProcessMemoryInfo`), stage latency timers, and IPv4/IPv6 OS socket-table audit (`GetExtendedTcpTable` / `GetExtendedUdpTable`) asserting zero external sockets during local inference.
- Hotkey-driven, event-based (no polling loops):
  - `Ctrl+Shift+Space`: Capture region → local OCR → stream local LLM answer
  - `Ctrl+Shift+T`: Toggle click-through
  - `Ctrl+Shift+H`: Hide / show Dynamic Island
  - `Ctrl+Shift+Home`: Snap island to primary top-center (or triple-click bar)
  - `Ctrl+Shift+X`: Panic wipe (hide, wipe volatile RAM, unload model)
- Installed binary location: `%LOCALAPPDATA%\untraceable\bin\untraceable.exe` (with Desktop and Start Menu shortcuts).

## Verification Status
- `cargo test` (with `embedded-gemma4` enabled): **19/19 tests passed** (15 unit + 4 integration), 0 warnings.
- Release build (`26.18 MB`) compiled with `DeviceMapSetting::dummy()` + `snapshot_has_weights()`, installed to `%LOCALAPPDATA%\untraceable\bin\untraceable.exe` with Desktop & Start Menu shortcuts.
- `untraceable.exe --fetch-gemma4` exited `0` (`google/gemma-4-E2B-it` cached locally).
- The installed release opened a responsive window on Windows. An idle process check found zero TCP and UDP endpoints.

- Windows OCR correctly read a synthetic in-memory test frame. The debug Gemma streaming probe was stopped under heavy paging before it produced a response.

## Verification Still Needed
- Test capture, OCR, and embedded Gemma 4 streaming together on the desktop.
- Check drag across physical monitors, triple-click home snap, clipboard actions, click-through, telemetry display, and Panic Wipe in the running UI.

## Non-Goals / Hard Constraints
- Do not claim “undetectable” or “untraceable in all environments”.
- Do not implement or document methods whose primary purpose is academic-integrity violation.
- Prefer honest measurement and documentation of what remains visible in `docs/threat-model.md` and `docs/detection-notes.md`.
- Keep resident memory low; unload models when idle.

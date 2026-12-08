# Detection & Telemetry Surface Notes — `untraceable`

This document records empirical and architectural observations across the four research tracks defined in `docs/CONTEXT.md`.

## Track 1: Window Attributes vs. Capture APIs

### `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` (`0x00000011`)
- **Behavior:** Instructs Desktop Window Manager (DWM) to omit the window's composition surface from user-mode screen capture APIs on **Windows 10 Build 19041 (2004)+** and **Windows 11**.
- **Fallback:** On pre-2004 Windows 10 builds, `SetWindowDisplayAffinity` rejects `WDA_EXCLUDEFROMCAPTURE`; `src/overlay/mod.rs` falls back to `WDA_MONITOR` (`0x00000001`), which renders an opaque black rectangle in captures instead of omitting the window—a strong indicator that an excluded overlay is present.
- **What Is Excluded:**
  - `BitBlt` / `GetDC(NULL)` desktop capture
  - DXGI Desktop Duplication (`IDXGIOutputDuplication`)
  - Windows.Graphics.Capture (`GraphicsCaptureSession`)
  - Browser `navigator.mediaDevices.getDisplayMedia()` (Chrome/Edge/WebRTC)
- **Residual Detection Surfaces:**
  1. **Window Enumeration (`EnumWindows` / UI Automation):** `WDA_EXCLUDEFROMCAPTURE` does *not* hide the `HWND` from the window tree. Any user-mode process can enumerate top-level windows, read window bounds (`GetWindowRect`), class names, and owning PID (`GetWindowThreadProcessId`), and even query `GetWindowDisplayAffinity(hwnd, &affinity)` to directly observe that `WDA_EXCLUDEFROMCAPTURE` is set!
  2. **Pixel-Diff / Occlusion & Cursor Artifacts:** If click-through (`WS_EX_TRANSPARENT`) is disabled, hovering over the excluded island changes cursor hit-testing (`WindowFromPoint` / cursor shape) relative to the underlying window.
  3. **Hardware / Kernel / External Capture:** HDMI/DisplayPort capture cards, hypervisor screenshots, and kernel-mode framebuffer readers observe the physical scanout regardless of DWM affinity.

### `WS_EX_NOACTIVATE` & `WS_EX_TOOLWINDOW`
- **`WS_EX_NOACTIVATE`:** Prevents normal mouse clicks on the Dynamic Island from moving OS foreground focus (`GetForegroundWindow()`), avoiding `blur` / `visibilitychange` events in target apps.
  - *Caveat:* Typing in `<input id="prompt-input">` requires keyboard focus; `app.js` temporarily clears `WS_EX_NOACTIVATE` on input focus (`set_interactive_focus(true)`) and re-applies it on blur/submit, which briefly emits a foreground/focus transition during manual typing.
- **`WS_EX_TOOLWINDOW` + `skipTaskbar: true`:** Removes the overlay from the Windows taskbar and `Alt+Tab` switcher, but does not hide the `HWND` from Win32 `EnumWindows` or Task Manager's process details.

## Track 2: Process, Handle, ETW & Memory Visibility (Rust + Tauri v2 vs. Electron)

- **Native Rust Core + Tauri v2 (WebView2):**
  - Release profile (`lto = true`, `codegen-units = 1`, `strip = true`, `panic = "abort"`, `opt-level = "s"`) keeps the Rust host binary compact (~few MB) with no Node.js/V8 runtime inside the host process.
  - **Tradeoff:** Tauri v2 uses system Edge WebView2 (`msedgewebview2.exe`), which spawns a multi-process subtree (browser, GPU, renderer, utility processes) adding ~60–150 MB combined working set across child processes, whereas a pure `egui`/`winit` shell stays single-process (~15–35 MB RSS) with no child processes.
- **Embedded Gemma 4 (`mistralrs` / Candle) vs. External Ollama Daemon:**
  - Running Gemma 4 E2B in-process inside `untraceable.exe` eliminates the separate `ollama.exe` / `ollama_llama_server.exe` child process and removes loopback TCP (`127.0.0.1:11434`) socket/ETW traffic during inference.
  - **Tradeoff:** Model weights (4-bit ISQ / GGUF, ~1.5–3 GB) and KV cache live directly inside `untraceable.exe`'s own virtual address space / GPU allocations while loaded, producing a large, unmistakable working-set/commit spike in `GetProcessMemoryInfo` until idle unload drops the `Arc<mistralrs::Model>` or the process exits.
  - `Win32_System_WinRT` / `Windows.Media.Ocr` loads WinRT imaging/OCR DLLs (`Windows.Media.Ocr.dll`, `Windows.Graphics.dll`) into the host process on first capture.
  - `RegisterHotKey` (used by `tauri-plugin-global-shortcut`) registers global key bindings visible to low-level keyboard hooks or hotkey conflict probes.

## Track 3: Locked-Down Environment Checks (Study Only)

Proctoring / locked-down environments (e.g., Respondus LockDown Browser, Safe Exam Browser, Pearson/Examity) commonly inspect:
- Running process lists and child process trees (`msedgewebview2.exe`, `ollama.exe`, known overlay tools).
- Window lists (`EnumWindows`), `WS_EX_TOPMOST` z-order bands, and `GetWindowDisplayAffinity` flags.
- Virtualization indicators (CPUID hypervisor bit, MAC prefixes, ACPI tables) and kernel-mode drivers (`PsSetCreateProcessNotifyRoutine`, `ObRegisterCallbacks`).
- Global hotkey availability and clipboard change notifications (`AddClipboardFormatListener`).

`telemetry_lab` focuses on **measuring** our own process's working set, stage latencies, and socket table invariants (`GetExtendedTcpTable` / `GetExtendedUdpTable`) rather than attempting to bypass privileged environment checks.

## Track 4: Extension Sandbox vs. Native Binary

| Dimension | Browser Extension | Native Rust + Tauri v2 Binary |
|---|---|---|
| **Process Visibility** | Runs inside browser extension process; visible to `chrome://extensions` & enterprise policies | Distinct OS process (`untraceable.exe`) + WebView2 children; visible in Task Manager / `EnumProcesses` |
| **Window / Capture Control** | Cannot set `WDA_EXCLUDEFROMCAPTURE` or `WS_EX_NOACTIVATE`; bound to browser viewport | Full Win32 `HWND` control (`WDA_EXCLUDEFROMCAPTURE`, `WS_EX_NOACTIVATE`, multi-monitor positioning) |
| **OCR & Screen Access** | Requires `tabCapture`/`desktopCapture` permissions (shows browser sharing indicators) | Direct in-memory GDI `BitBlt` + WinRT `OcrEngine` with zero sharing banner |
| **Network Isolation** | Subject to browser host permissions & proxy settings | Explicit `no_proxy()` + `validate_endpoint_loopback()` + OS socket-table audit in `telemetry_lab` |

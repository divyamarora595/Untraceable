# Threat Model — `untraceable` Research Harness

> **Scope & Framing:** `untraceable` is a defensive/observational cybersecurity research testbed for measuring telemetry surfaces, capture-exclusion behavior, process/memory visibility, and strictly local AI inference pipelines. It makes **no** claim of invisibility or undetectability.

## 1. System Boundary & Data Flow

1. **Screen Capture (`src/capture/mod.rs`)**:
   - Captures a virtual-desktop region via Win32 GDI (`BitBlt` + `GetDIBits`) into `InMemoryFrame` (`Vec<u8>`).
   - Never writes PNG/BMP artifacts to disk by default.
   - Passes pixel bytes to Windows Runtime `OcrEngine` (`Windows.Media.Ocr`), then zeroes and frees `InMemoryFrame` immediately in `Drop`.
2. **Local Inference (`src/inference/mod.rs`, `src/inference/gemma4.rs`)**:
   - **Primary In-Process Path (`ProviderKind::EmbeddedGemma4`)**: Runs Gemma 4 (`google/gemma-4-E2B-it` with 4-bit In-Situ Quantization or local GGUF) directly inside the Rust process via `mistralrs` (Candle), requiring no external inference daemon (`ollama.exe` / `llama-server`). When weights exist locally, `HF_HUB_OFFLINE=1` is enforced so zero network calls occur; an explicit one-time bootstrap button (`bootstrap_gemma4` / `--fetch-gemma4`) is required if weights are not yet cached.
   - **Secondary Loopback Path (`Ollama` / `OpenAiCompatible`)**: Enforces `local_only = true` by default (`validate_endpoint_loopback` rejects non-loopback hosts and sets `.no_proxy()`).
   - Ephemeral RAM-only session buffers (`EphemeralSession::wipe()` volatile-zeroes strings) plus idle/panic model unload (drops the in-process `Arc<mistralrs::Model>` or sends Ollama `keep_alive: 0`).
3. **Overlay Shell (`src/overlay/mod.rs`)**:
   - Tauri v2 + WebView2 floating Dynamic Island window.
   - Applies `WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`, optional `WS_EX_TRANSPARENT`, and `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` (with `WDA_MONITOR` fallback).
4. **Telemetry Lab (`src/telemetry_lab/mod.rs`)**:
   - Measures working set (RSS) and private bytes via `GetProcessMemoryInfo`.
   - Audits IPv4/IPv6 TCP and UDP tables (`GetExtendedTcpTable` / `GetExtendedUdpTable`) for the current PID to flag any non-loopback socket.

## 2. Adversary / Observer Models

| Observer Tier | Capabilities | What Remains Observable |
|---|---|---|
| **T1: Unprivileged Browser / WebRTC Page** | `getDisplayMedia()`, `visibilitychange`, `blur`/`focus`, DOM/extension APIs | WebRTC/DXGI screen share respects `WDA_EXCLUDEFROMCAPTURE` on Win10 2004+; `WS_EX_NOACTIVATE` avoids `blur` until the user intentionally focuses the prompt box (`set_interactive_focus(true)`). |
| **T2: Standard User-Mode Telemetry Agent** | Process enumeration (`CreateToolhelp32Snapshot`), window enumeration (`EnumWindows`), `GetWindowDisplayAffinity` queries, clipboard monitors, ETW consumers | **Fully visible** in process list (`untraceable.exe` + `msedgewebview2.exe` child processes + `ollama.exe`), `HWND` still exists in `EnumWindows` (even with `WS_EX_TOOLWINDOW`), clipboard copy/paste triggers `WM_CLIPBOARDUPDATE`, and Win32 global hotkeys (`RegisterHotKey`) are discoverable via hotkey probing or API hooks. |
| **T3: Privileged / Kernel / Proctoring Driver** | Kernel callbacks (`PsSetCreateProcessNotifyRoutine`), ETW kernel providers, DWM/GPU framebuffer inspection, `ObRegisterCallbacks`, hypervisor/hardware capture | Completely out of scope for user-mode exclusion. Kernel/driver observers see process creation, memory allocations, WinRT OCR DLL loads, WebView2 child trees, GPU VRAM spikes from local LLMs, and raw display composition buffers prior to or independent of user-mode capture exclusion. |

## 3. Residual Risk & Honest Non-Goals

- **Process & WebView2 Footprint:** Choosing Tauri v2 trades minimal binary size for spawning `msedgewebview2.exe` child processes, which increases handle count and process-tree visibility compared to pure `egui`/`winit` single-process rendering.
- **DNS / Localhost Assumptions:** `localhost` resolution depends on local OS name resolution; `127.0.0.1` literal avoids DNS queries altogether (`telemetry_lab` checks actual OS socket endpoints after connect/stream).
- **Virtual Memory & Swap:** `InMemoryFrame::drop` and `EphemeralSession::wipe` zero heap allocations in user space, but OS paging/swap, GPU driver allocations, or WebView2 DOM/V8 GC heaps can retain transient copies unless disabled at the OS/VM level.
- **No Anti-Analysis / Evasion Features:** This repository intentionally omits process hollowing, DLL injection, driver tampering, or integrity-check bypasses.

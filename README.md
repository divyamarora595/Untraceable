# Island Assistant

Cybersecurity research harness for studying Windows telemetry surfaces, capture exclusion, process visibility, and local-only AI pipelines (in-memory capture -> local OCR -> embedded Rust Gemma 4 -> floating Dynamic Island UI).

> **Research Framing:** `untraceable` is **not** a production "undetectable" tool. Residual detection surfaces and architectural tradeoffs are documented honestly in [`docs/threat-model.md`](docs/threat-model.md) and [`docs/detection-notes.md`](docs/detection-notes.md).

## Architecture

- **`src/capture/`** — Win32 GDI (`BitBlt` + `GetDIBits`) region capture + local WinRT `Windows.Media.Ocr` (`OcrEngine`), zero disk writes, pixel buffers scrubbed on `Drop`.
- **`src/inference/`** — Embedded in-process **Gemma 4** (`google/gemma-4-E2B-it` with 4-bit In-Situ Quantization via `mistralrs` / Candle) plus loopback-only Ollama / OpenAI-compatible HTTP client (`local_only = true` enforced by default).
- **`src/overlay/`** — Multi-monitor Dynamic Island floating pill/notch UI (Tauri v2), draggable across displays, triple-click home snap, copy/paste, click-through toggle (`WS_EX_TRANSPARENT`), `WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`, and `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` with `WDA_MONITOR` fallback.
- **`src/telemetry_lab/`** — Process RSS/private memory sampling (`GetProcessMemoryInfo`), stage latency timers, and IPv4/IPv6 OS socket-table auditing (`GetExtendedTcpTable` / `GetExtendedUdpTable`) asserting zero external sockets during local inference.

The compact island shows a status dot, a star, and a Quit button. Select the star to open or close the assistant, drag the bar to move it, or tap the bar three times to snap it to the primary display. The compact layout takes inspiration from [islet](https://github.com/devsrijit/islet).

## Hotkeys

| Shortcut | Action |
|---|---|
| `Ctrl+Shift+Space` | Capture region -> local OCR -> stream local LLM answer |
| `Ctrl+Shift+T` | Toggle click-through mode |
| `Ctrl+Shift+H` | Hide / show Dynamic Island |
| `Ctrl+Shift+Home` | Snap island to primary top-center (or triple-click bar) |
| `Ctrl+Shift+X` | Emergency quit and stop local inference |

## Build & Run

```powershell
cargo test --locked --features embedded-gemma4
cargo build --release --locked
```

To pre-fetch Gemma 4 weights once into `%LOCALAPPDATA%\untraceable\models`:

```powershell
.\target\release\untraceable.exe --fetch-gemma4
```

Or click **Fetch Gemma 4 (Once)** inside the expanded Dynamic Island. Once cached, `HF_HUB_OFFLINE=1` is enforced so all inference runs offline in-process.

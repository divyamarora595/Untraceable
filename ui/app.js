const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { getCurrentWindow } = window.__TAURI__.window;

const appWindow = getCurrentWindow();

const elIsland = document.getElementById("island");
const elDragBar = document.getElementById("drag-bar");
const elExpandedBody = document.getElementById("expanded-body");
const elStatusDot = document.getElementById("status-dot");
const elIslandStatus = document.getElementById("island-status");
const elCtIndicator = document.getElementById("ct-indicator");

const elBtnCapture = document.getElementById("btn-capture");
const elBtnToggleExpand = document.getElementById("btn-toggle-expand");
const elBtnCopy = document.getElementById("btn-copy");
const elBtnPaste = document.getElementById("btn-paste");
const elBtnClickThrough = document.getElementById("btn-click-through");
const elBtnHome = document.getElementById("btn-home");
const elBtnPanic = document.getElementById("btn-panic");
const elPromptInput = document.getElementById("prompt-input");
const elBtnSend = document.getElementById("btn-send");
const elOcrPreview = document.getElementById("ocr-preview");
const elGemma4Banner = document.getElementById("gemma4-banner");
const elGemma4BannerText = document.getElementById("gemma4-banner-text");
const elBtnFetchGemma4 = document.getElementById("btn-fetch-gemma4");
const elAnswerBox = document.getElementById("answer-box");

const elStatModel = document.getElementById("stat-model");
const elStatRss = document.getElementById("stat-rss");
const elStatLatency = document.getElementById("stat-latency");
const elStatSockets = document.getElementById("stat-sockets");
const elStatStealth = document.getElementById("stat-stealth");
const elMonitorRow = document.getElementById("monitor-row");

let isExpanded = false;
let isClickThrough = false;
let answerBuffer = "";

// Drag & triple-click state (threshold prevents drag from swallowing triple-click)
let pointerDown = null;
let clickTimestamps = [];

function setStatus(mode, labelText) {
  elStatusDot.className = `status-dot ${mode}`;
  const status = mode === "idle" ? "" : labelText || mode;
  elIslandStatus.textContent = status;
  elStatusDot.setAttribute("aria-label", status || "Ready");
}

function applyExpandedUI(expanded) {
  isExpanded = expanded;
  elIsland.classList.toggle("expanded", expanded);
  elIsland.classList.toggle("compact", !expanded);
  elExpandedBody.classList.toggle("hidden", !expanded);
  const label = expanded ? "Close local assistant" : "Open local assistant";
  elBtnToggleExpand.setAttribute("aria-expanded", String(expanded));
  elBtnToggleExpand.setAttribute("aria-label", label);
  elBtnToggleExpand.title = label;
}

function applyClickThroughUI(enabled) {
  isClickThrough = enabled;
  elCtIndicator.classList.toggle("hidden", !enabled);
  elBtnClickThrough.classList.toggle("active", enabled);
}

function renderAnswer() {
  if (!answerBuffer) {
    elAnswerBox.innerHTML =
      '<span class="placeholder">Press Ctrl+Shift+Space to capture region → local OCR → local LLM.</span>';
    return;
  }
  elAnswerBox.textContent = answerBuffer;
  elAnswerBox.scrollTop = elAnswerBox.scrollHeight;
}

async function toggleExpand(targetState) {
  const next = typeof targetState === "boolean" ? targetState : !isExpanded;
  try {
    await invoke("set_island_expanded", { expanded: next });
    applyExpandedUI(next);
    if (next) {
      await refreshTelemetry();
      await refreshMonitors();
    }
  } catch (err) {
    console.error("toggleExpand failed:", err);
  }
}

async function snapHome() {
  try {
    await invoke("snap_island_home");
    await refreshMonitors();
  } catch (err) {
    console.error("snapHome failed:", err);
  }
}

async function refreshTelemetry() {
  try {
    const report = await invoke("get_telemetry_report");
    const rss = report.memory.working_set_mb.toFixed(1);
    elStatRss.textContent = `RSS: ${rss} MB`;

    const t = report.last_timings;
    const ttft = t.ttft_ms !== null && t.ttft_ms !== undefined ? `${t.ttft_ms}ms` : "--";
    elStatLatency.textContent = `Cap ${t.capture_ms}ms / OCR ${t.ocr_ms}ms / TTFT ${ttft}`;

    const extCount = report.socket_audit.external_sockets.length;
    if (report.socket_audit.passed) {
      elStatSockets.textContent = `Sockets: 0 ext (${report.socket_audit.loopback_or_local_sockets} local)`;
      elStatSockets.className = "stat-item ok";
    } else {
      elStatSockets.textContent = `ALERT: ${extCount} external sockets`;
      elStatSockets.className = "stat-item alert";
    }

    const stealth = await invoke("get_stealth_report");
    elStatStealth.textContent = `Stealth: ${stealth.affinity_mode}`;

    const g4 = await invoke("get_gemma4_status");
    const cached = g4.local_source && g4.local_source.kind !== "NotCached";
    if (!g4.feature_enabled) {
      elStatModel.textContent = "Gemma4: disabled";
      elGemma4Banner.classList.add("hidden");
    } else if (g4.loaded_in_memory) {
      elStatModel.textContent = "Gemma4: active (RAM)";
      elStatModel.className = "stat-item ok";
      elGemma4Banner.classList.add("hidden");
    } else if (cached) {
      elStatModel.textContent = "Gemma4: cached (offline)";
      elStatModel.className = "stat-item ok";
      elGemma4Banner.classList.add("hidden");
    } else {
      elStatModel.textContent = "Gemma4: not cached";
      elStatModel.className = "stat-item";
      elGemma4BannerText.textContent = `Gemma 4 E2B not cached yet (${g4.cache_dir}).`;
      elGemma4Banner.classList.remove("hidden");
    }
  } catch (err) {
    console.error("refreshTelemetry failed:", err);
  }
}

async function refreshMonitors() {
  try {
    const info = await invoke("get_monitors_state");
    elMonitorRow.innerHTML = "";
    for (const mon of info.monitors) {
      const btn = document.createElement("button");
      btn.className = "monitor-pill" + (mon.id === info.current_monitor_id ? " current" : "");
      const tag = mon.is_primary ? "Primary" : "Display";
      btn.textContent = `${tag} (${mon.width}x${mon.height})`;
      btn.addEventListener("click", async () => {
        await invoke("move_island_to_monitor", { monitorId: mon.id });
        await refreshMonitors();
      });
      elMonitorRow.appendChild(btn);
    }
  } catch (err) {
    console.error("refreshMonitors failed:", err);
  }
}

// Drag & triple-click detection on the top notch bar
elDragBar.addEventListener("pointerdown", (e) => {
  if (e.button !== 0) return;
  if (e.target.closest("button")) return;
  pointerDown = { x: e.clientX, y: e.clientY, dragged: false };
});

window.addEventListener("pointermove", async (e) => {
  if (!pointerDown || pointerDown.dragged) return;
  const dist = Math.hypot(e.clientX - pointerDown.x, e.clientY - pointerDown.y);
  if (dist >= 4) {
    pointerDown.dragged = true;
    clickTimestamps = [];
    try {
      await appWindow.startDragging();
      await invoke("record_island_position");
      await refreshMonitors();
    } catch (err) {
      console.error("startDragging failed:", err);
    } finally {
      pointerDown = null;
    }
  }
});

window.addEventListener("pointerup", () => {
  pointerDown = null;
});

window.addEventListener("pointercancel", () => {
  pointerDown = null;
  clickTimestamps = [];
});

elDragBar.addEventListener("click", async (e) => {
  if (e.target.closest("button")) return;
  const now = performance.now();
  clickTimestamps.push(now);
  clickTimestamps = clickTimestamps.filter((ts) => now - ts <= 650);

  if (clickTimestamps.length === 3) {
    clickTimestamps = [];
    await snapHome();
  }
});

elBtnToggleExpand.addEventListener("click", () => toggleExpand());
elBtnHome.addEventListener("click", () => snapHome());

elBtnCapture.addEventListener("click", async () => {
  await invoke("trigger_capture_pipeline", { customPrompt: elPromptInput.value.trim() || null });
});

elBtnSend.addEventListener("click", async () => {
  const text = elPromptInput.value.trim();
  if (!text) {
    await invoke("trigger_capture_pipeline", { customPrompt: null });
  } else {
    await invoke("ask_local_prompt", { prompt: text });
  }
  await invoke("set_interactive_focus", { enabled: false });
});

elPromptInput.addEventListener("focus", async () => {
  await invoke("set_interactive_focus", { enabled: true });
});

elPromptInput.addEventListener("blur", async () => {
  await invoke("set_interactive_focus", { enabled: false });
});

elPromptInput.addEventListener("keydown", async (e) => {
  if (e.key === "Enter") {
    e.preventDefault();
    elBtnSend.click();
  }
});

elBtnCopy.addEventListener("click", async () => {
  const selected = window.getSelection()?.toString() || "";
  const textToCopy = selected || answerBuffer;
  if (!textToCopy) return;
  try {
    await navigator.clipboard.writeText(textToCopy);
    const prev = elBtnCopy.textContent;
    elBtnCopy.textContent = "Copied";
    setTimeout(() => {
      elBtnCopy.textContent = prev;
    }, 900);
  } catch (err) {
    console.error("Clipboard copy failed:", err);
  }
});

elBtnPaste.addEventListener("click", async () => {
  try {
    const clip = await navigator.clipboard.readText();
    if (clip) {
      const start = elPromptInput.selectionStart ?? elPromptInput.value.length;
      const end = elPromptInput.selectionEnd ?? elPromptInput.value.length;
      elPromptInput.value =
        elPromptInput.value.slice(0, start) + clip + elPromptInput.value.slice(end);
    }
  } catch (err) {
    console.error("Clipboard paste failed:", err);
  }
});

elBtnClickThrough.addEventListener("click", async () => {
  const next = !isClickThrough;
  await invoke("toggle_click_through", { enabled: next });
  applyClickThroughUI(next);
});

elBtnPanic.addEventListener("click", async () => {
  await invoke("panic_wipe");
});

elBtnFetchGemma4.addEventListener("click", async () => {
  elBtnFetchGemma4.disabled = true;
  elBtnFetchGemma4.textContent = "Downloading...";
  try {
    await invoke("bootstrap_gemma4");
    await refreshTelemetry();
  } catch (err) {
    answerBuffer = `Gemma 4 setup error: ${err}`;
    renderAnswer();
  } finally {
    elBtnFetchGemma4.disabled = false;
    elBtnFetchGemma4.textContent = "Fetch Gemma 4 (Once)";
  }
});

listen("island:gemma4-ready", async () => {
  await refreshTelemetry();
});

// Backend event listeners
listen("island:status", (event) => {
  const { mode, label } = event.payload;
  setStatus(mode, label);
});

listen("island:expand", (event) => {
  applyExpandedUI(Boolean(event.payload));
});

listen("island:click-through", (event) => {
  applyClickThroughUI(Boolean(event.payload));
});

listen("island:ocr", (event) => {
  const text = event.payload || "";
  if (text) {
    elOcrPreview.textContent = `OCR: ${text.replace(/\s+/g, " ").trim()}`;
    elOcrPreview.classList.remove("hidden");
  } else {
    elOcrPreview.classList.add("hidden");
    elOcrPreview.textContent = "";
  }
});

listen("island:stream-reset", () => {
  answerBuffer = "";
  renderAnswer();
});

listen("island:token", (event) => {
  answerBuffer += event.payload || "";
  renderAnswer();
});

listen("island:done", async () => {
  setStatus("idle");
  await refreshTelemetry();
});

listen("island:error", (event) => {
  setStatus("error", "error");
  answerBuffer = `Error: ${event.payload}`;
  renderAnswer();
});

listen("island:panic-wipe", () => {
  answerBuffer = "";
  elPromptInput.value = "";
  elOcrPreview.textContent = "";
  elOcrPreview.classList.add("hidden");
  renderAnswer();
  applyExpandedUI(false);
  applyClickThroughUI(false);
  setStatus("idle");
});

// Initial telemetry snapshot on boot
refreshTelemetry();
refreshMonitors();

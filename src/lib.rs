//! untraceable — Cybersecurity research harness for studying telemetry surfaces,
//! capture exclusion, process visibility, and local-only AI pipelines.

pub mod capture;
pub mod inference;
pub mod overlay;
pub mod telemetry_lab;

use serde::Serialize;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_global_shortcut::{Code, Modifiers, ShortcutState};
use tokio::sync::{mpsc, Mutex, Notify};

use crate::capture::{capture_and_ocr, CaptureRegion};
use crate::inference::gemma4::Gemma4Status;
use crate::inference::{EphemeralSession, InferenceConfig, LocalInferenceClient, StreamEvent};
use crate::overlay::{
    apply_stealth_flags, list_monitors, move_to_monitor, set_click_through, set_expanded,
    set_non_activating, snap_to_home, IslandState, MonitorRect, StealthReport,
};
use crate::telemetry_lab::{
    assert_zero_external_sockets, audit_process_sockets, sample_memory, StageTimer, StageTimings,
    TelemetryReport,
};

#[derive(Debug, Clone, Serialize)]
struct StatusPayload {
    mode: &'static str,
    label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MonitorsPayload {
    pub current_monitor_id: Option<String>,
    pub monitors: Vec<MonitorRect>,
}

pub struct AppState {
    pub island: Mutex<IslandState>,
    pub inference_cfg: Mutex<InferenceConfig>,
    pub session: Mutex<EphemeralSession>,
    pub timings: Mutex<StageTimings>,
    pub client: LocalInferenceClient,
    pub activity_notify: Arc<Notify>,
}

impl AppState {
    fn new() -> Result<Self, String> {
        let client = LocalInferenceClient::new().map_err(|e| e.to_string())?;
        Ok(Self {
            island: Mutex::new(IslandState::default()),
            inference_cfg: Mutex::new(InferenceConfig::default()),
            session: Mutex::new(EphemeralSession::default()),
            timings: Mutex::new(StageTimings::default()),
            client,
            activity_notify: Arc::new(Notify::new()),
        })
    }
}

#[tauri::command]
async fn set_island_expanded(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    expanded: bool,
) -> Result<(), String> {
    let window = main_window(&app)?;
    let mut island = state.island.lock().await;
    set_expanded(&window, &mut island, expanded).map_err(|e| e.to_string())
}

#[tauri::command]
async fn snap_island_home(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(i32, i32), String> {
    let window = main_window(&app)?;
    let mut island = state.island.lock().await;
    snap_to_home(&window, &mut island).map_err(|e| e.to_string())
}

#[tauri::command]
async fn record_island_position(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let window = main_window(&app)?;
    let monitors = list_monitors(&window).map_err(|e| e.to_string())?;
    let pos = window.outer_position().map_err(|e| e.to_string())?;
    let size = window.outer_size().map_err(|e| e.to_string())?;
    let mut island = state.island.lock().await;
    island.record_position(
        &monitors,
        pos.x,
        pos.y,
        size.width as i32,
        size.height as i32,
    );
    Ok(())
}

#[tauri::command]
async fn get_monitors_state(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<MonitorsPayload, String> {
    let window = main_window(&app)?;
    let monitors = list_monitors(&window).map_err(|e| e.to_string())?;
    let island = state.island.lock().await;
    Ok(MonitorsPayload {
        current_monitor_id: island.current_monitor_id.clone(),
        monitors,
    })
}

#[tauri::command]
async fn move_island_to_monitor(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    monitor_id: String,
) -> Result<(), String> {
    let window = main_window(&app)?;
    let mut island = state.island.lock().await;
    move_to_monitor(&window, &mut island, &monitor_id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn toggle_click_through(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<(), String> {
    let window = main_window(&app)?;
    let mut island = state.island.lock().await;
    set_click_through(&window, &mut island, enabled).map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_interactive_focus(app: AppHandle, enabled: bool) -> Result<(), String> {
    let window = main_window(&app)?;
    set_non_activating(&window, !enabled).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_stealth_report(state: tauri::State<'_, AppState>) -> Result<StealthReport, String> {
    let island = state.island.lock().await;
    Ok(island.stealth.clone())
}

#[tauri::command]
async fn get_gemma4_status(state: tauri::State<'_, AppState>) -> Result<Gemma4Status, String> {
    let cfg = state.inference_cfg.lock().await.clone();
    Ok(state.client.gemma4_status(&cfg).await)
}

#[tauri::command]
async fn bootstrap_gemma4(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<Gemma4Status, String> {
    let _ = app.emit(
        "island:status",
        StatusPayload {
            mode: "busy",
            label: "fetching gemma4...".into(),
        },
    );
    let cfg = state.inference_cfg.lock().await.clone();
    let res = state
        .client
        .bootstrap_gemma4(&cfg)
        .await
        .map_err(|e| {
            let _ = app.emit("island:error", e.to_string());
            e.to_string()
        })?;
    let _ = app.emit(
        "island:status",
        StatusPayload {
            mode: "idle",
            label: "gemma4 ready".into(),
        },
    );
    let _ = app.emit("island:gemma4-ready", &res);
    Ok(res)
}

#[tauri::command]
async fn get_telemetry_report(state: tauri::State<'_, AppState>) -> Result<TelemetryReport, String> {
    let memory = sample_memory().map_err(|e| e.to_string())?;
    let socket_audit = audit_process_sockets().map_err(|e| e.to_string())?;
    let last_timings = state.timings.lock().await.clone();
    Ok(TelemetryReport {
        memory,
        socket_audit,
        last_timings,
    })
}

#[tauri::command]
async fn trigger_capture_pipeline(
    app: AppHandle,
    custom_prompt: Option<String>,
) -> Result<(), String> {
    run_capture_and_infer(app, None, custom_prompt).await
}

#[tauri::command]
async fn ask_local_prompt(app: AppHandle, prompt: String) -> Result<(), String> {
    let state = app.state::<AppState>();
    let ocr_context = {
        let session = state.session.lock().await;
        session.last_ocr_text.clone()
    };
    let full_prompt = if ocr_context.trim().is_empty() {
        prompt
    } else {
        format!("Context from screen:\n{ocr_context}\n\nQuestion:\n{prompt}")
    };
    stream_prompt_to_island(app, full_prompt, 0, 0).await
}

#[tauri::command]
async fn panic_wipe(app: AppHandle) -> Result<(), String> {
    execute_panic_wipe(app).await
}

fn main_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    app.get_webview_window("main")
        .ok_or_else(|| "main window not found".to_string())
}

async fn execute_panic_wipe(app: AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    if let Ok(window) = main_window(&app) {
        let mut island = state.island.lock().await;
        let _ = set_click_through(&window, &mut island, false);
        let _ = set_expanded(&window, &mut island, false);
        island.hidden = true;
        let _ = window.hide();
    }

    {
        let mut session = state.session.lock().await;
        session.wipe();
    }

    let cfg = state.inference_cfg.lock().await.clone();
    let _ = state.client.unload_model(&cfg).await;
    let _ = app.emit("island:panic-wipe", ());
    Ok(())
}

async fn toggle_island_visibility(app: AppHandle) -> Result<(), String> {
    let window = main_window(&app)?;
    let state = app.state::<AppState>();
    let mut island = state.island.lock().await;
    if island.hidden {
        window.show().map_err(|e| e.to_string())?;
        island.hidden = false;
    } else {
        window.hide().map_err(|e| e.to_string())?;
        island.hidden = true;
    }
    Ok(())
}

async fn run_capture_and_infer(
    app: AppHandle,
    region: Option<CaptureRegion>,
    custom_prompt: Option<String>,
) -> Result<(), String> {
    let pipeline_timer = StageTimer::start();
    let _ = app.emit(
        "island:status",
        StatusPayload {
            mode: "busy",
            label: "capturing...".into(),
        },
    );

    // Ensure island is visible and expanded to stream the response.
    if let Ok(window) = main_window(&app) {
        let state = app.state::<AppState>();
        let mut island = state.island.lock().await;
        if island.hidden {
            let _ = window.show();
            island.hidden = false;
        }
        if !island.expanded {
            let _ = set_expanded(&window, &mut island, true);
            let _ = app.emit("island:expand", true);
        }
    }

    // Run blocking GDI capture + WinRT OCR on Tokio's blocking pool so the UI stays fluid.
    let ocr_res = tokio::task::spawn_blocking(move || capture_and_ocr(region))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| {
            let _ = app.emit("island:error", e.to_string());
            e.to_string()
        })?;

    let state = app.state::<AppState>();
    {
        let mut session = state.session.lock().await;
        session.last_ocr_text = ocr_res.text.clone();
    }
    let _ = app.emit("island:ocr", &ocr_res.text);

    let prompt = match custom_prompt.filter(|s| !s.trim().is_empty()) {
        Some(q) => format!("Screen OCR:\n{}\n\nRequest:\n{}", ocr_res.text, q),
        None => format!(
            "Analyze or answer concisely based on the following captured screen text:\n\n{}",
            ocr_res.text
        ),
    };

    let res = stream_prompt_to_island(app.clone(), prompt, ocr_res.capture_ms, ocr_res.ocr_ms).await;
    let total_pipeline_ms = pipeline_timer.elapsed_ms();
    {
        let state = app.state::<AppState>();
        let mut timings = state.timings.lock().await;
        timings.total_pipeline_ms = total_pipeline_ms;
    }
    res
}

async fn stream_prompt_to_island(
    app: AppHandle,
    prompt: String,
    capture_ms: u64,
    ocr_ms: u64,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    state.activity_notify.notify_one();

    let cfg = state.inference_cfg.lock().await.clone();
    {
        let mut session = state.session.lock().await;
        session.last_prompt = prompt.clone();
        session.last_answer.clear();
    }

    let _ = app.emit("island:stream-reset", ());
    let _ = app.emit(
        "island:status",
        StatusPayload {
            mode: "busy",
            label: "thinking...".into(),
        },
    );

    let (tx, mut rx) = mpsc::unbounded_channel::<StreamEvent>();
    let app_events = app.clone();
    let forwarder = tokio::spawn(async move {
        let mut ttft_ms = None;
        let mut total_inf_ms = 0u64;
        while let Some(ev) = rx.recv().await {
            match ev {
                StreamEvent::Token(tok) => {
                    let _ = app_events.emit("island:token", tok);
                }
                StreamEvent::Done { ttft_ms: t, total_ms } => {
                    ttft_ms = t;
                    total_inf_ms = total_ms;
                }
            }
        }
        (ttft_ms, total_inf_ms)
    });

    let stream_res = state.client.stream_completion(&cfg, &prompt, tx).await;

    // Verify telemetry_lab zero-external-socket invariant during local inference.
    if cfg.local_only {
        if let Err(viol) = assert_zero_external_sockets() {
            let _ = app.emit("island:error", viol.to_string());
            return Err(viol.to_string());
        }
    }

    let (ttft_ms, total_inf_ms) = forwarder.await.unwrap_or((None, 0));

    match stream_res {
        Ok(full_answer) => {
            let mut session = state.session.lock().await;
            if cfg.ephemeral_history {
                session.last_answer = full_answer;
            }
            let mut timings = state.timings.lock().await;
            timings.capture_ms = capture_ms;
            timings.ocr_ms = ocr_ms;
            timings.ttft_ms = ttft_ms;
            timings.total_inference_ms = total_inf_ms;
            drop(timings);
            drop(session);

            let _ = app.emit("island:done", ());
            Ok(())
        }
        Err(e) => {
            let _ = app.emit("island:error", e.to_string());
            Err(e.to_string())
        }
    }
}

fn spawn_idle_unload_watcher(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let (notify, idle_secs) = {
                let state = app.state::<AppState>();
                let cfg = state.inference_cfg.lock().await;
                (state.activity_notify.clone(), cfg.idle_unload_secs.max(15))
            };

            tokio::select! {
                _ = notify.notified() => {
                    // Activity occurred; restart idle timer without polling.
                    continue;
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs(idle_secs)) => {
                    let state = app.state::<AppState>();
                    let cfg = state.inference_cfg.lock().await.clone();
                    let _ = state.client.unload_model(&cfg).await;
                }
            }
        }
    });
}

pub fn run() {
    let app_state = AppState::new().expect("failed to initialize AppState");

    tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            set_island_expanded,
            snap_island_home,
            record_island_position,
            get_monitors_state,
            move_island_to_monitor,
            toggle_click_through,
            set_interactive_focus,
            get_stealth_report,
            get_gemma4_status,
            bootstrap_gemma4,
            get_telemetry_report,
            trigger_capture_pipeline,
            ask_local_prompt,
            panic_wipe,
        ])
        .setup(|app| {
            let handle = app.handle().clone();

            if let Some(window) = app.get_webview_window("main") {
                let stealth = apply_stealth_flags(&window);
                let state = app.state::<AppState>();
                let mut island = state.island.blocking_lock();
                island.stealth = stealth;
                let _ = snap_to_home(&window, &mut island);
            }

            spawn_idle_unload_watcher(handle.clone());

            #[cfg(desktop)]
            {
                app.handle().plugin(
                    tauri_plugin_global_shortcut::Builder::new()
                        .with_shortcuts([
                            "ctrl+shift+space",
                            "ctrl+shift+t",
                            "ctrl+shift+h",
                            "ctrl+shift+x",
                            "ctrl+shift+home",
                        ])?
                        .with_handler(|app, shortcut, event| {
                            if event.state != ShortcutState::Pressed {
                                return;
                            }
                            let app_handle = app.clone();
                            let mods = Modifiers::CONTROL | Modifiers::SHIFT;

                            if shortcut.matches(mods, Code::Space) {
                                tauri::async_runtime::spawn(async move {
                                    let _ = run_capture_and_infer(app_handle, None, None).await;
                                });
                            } else if shortcut.matches(mods, Code::KeyT) {
                                tauri::async_runtime::spawn(async move {
                                    let state = app_handle.state::<AppState>();
                                    let next = {
                                        let island = state.island.lock().await;
                                        !island.click_through
                                    };
                                    if let Ok(win) = main_window(&app_handle) {
                                        let mut island = state.island.lock().await;
                                        if set_click_through(&win, &mut island, next).is_ok() {
                                            let _ = app_handle.emit("island:click-through", next);
                                        }
                                    }
                                });
                            } else if shortcut.matches(mods, Code::KeyH) {
                                tauri::async_runtime::spawn(async move {
                                    let _ = toggle_island_visibility(app_handle).await;
                                });
                            } else if shortcut.matches(mods, Code::KeyX) {
                                tauri::async_runtime::spawn(async move {
                                    let _ = execute_panic_wipe(app_handle).await;
                                });
                            } else if shortcut.matches(mods, Code::Home) {
                                tauri::async_runtime::spawn(async move {
                                    let state = app_handle.state::<AppState>();
                                    if let Ok(win) = main_window(&app_handle) {
                                        let mut island = state.island.lock().await;
                                        let _ = snap_to_home(&win, &mut island);
                                    }
                                });
                            }
                        })
                        .build(),
                )?;
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running untraceable Tauri application");
}

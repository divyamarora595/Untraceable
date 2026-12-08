//! Dynamic Island floating overlay geometry, multi-monitor tracking,
//! Windows stealth window attributes, and click-through control.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tauri::{Monitor, PhysicalPosition, PhysicalSize, Position, Size, WebviewWindow};
use thiserror::Error;

pub const COMPACT_LOGICAL_WIDTH: f64 = 260.0;
pub const COMPACT_LOGICAL_HEIGHT: f64 = 44.0;
pub const EXPANDED_LOGICAL_WIDTH: f64 = 480.0;
pub const EXPANDED_LOGICAL_HEIGHT: f64 = 360.0;
pub const HOME_TOP_INSET_LOGICAL: f64 = 10.0;

/// Physical-pixel rectangle describing a connected monitor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonitorRect {
    pub id: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale_factor: f64,
    pub is_primary: bool,
}

impl MonitorRect {
    pub fn from_tauri(m: &Monitor, is_primary: bool) -> Self {
        let pos = m.position();
        let sz = m.size();
        let id = m
            .name()
            .cloned()
            .unwrap_or_else(|| format!("display_{}_{}", pos.x, pos.y));
        Self {
            id,
            x: pos.x,
            y: pos.y,
            width: sz.width as i32,
            height: sz.height as i32,
            scale_factor: m.scale_factor(),
            is_primary,
        }
    }

    pub fn contains_point(&self, px: i32, py: i32) -> bool {
        px >= self.x
            && px < self.x.saturating_add(self.width)
            && py >= self.y
            && py < self.y.saturating_add(self.height)
    }

    pub fn clamp_top_left(&self, x: i32, y: i32, win_w: i32, win_h: i32) -> (i32, i32) {
        let max_x = self.x.saturating_add((self.width - win_w).max(0));
        let max_y = self.y.saturating_add((self.height - win_h).max(0));
        (x.clamp(self.x, max_x), y.clamp(self.y, max_y))
    }
}

/// Capture-exclusion status returned by Windows `SetWindowDisplayAffinity`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DisplayAffinityMode {
    ExcludeFromCapture,
    MonitorFallback,
    Unsupported,
}

/// Audit report of native window attributes applied to the Dynamic Island.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StealthReport {
    pub affinity_mode: DisplayAffinityMode,
    pub no_activate_applied: bool,
    pub tool_window_applied: bool,
    pub click_through: bool,
    pub notes: Vec<String>,
}

impl Default for StealthReport {
    fn default() -> Self {
        Self {
            affinity_mode: DisplayAffinityMode::Unsupported,
            no_activate_applied: false,
            tool_window_applied: false,
            click_through: false,
            notes: Vec::new(),
        }
    }
}

/// Tracks Dynamic Island layout, expanded state, and per-monitor remembered positions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IslandState {
    pub expanded: bool,
    pub click_through: bool,
    pub hidden: bool,
    pub current_monitor_id: Option<String>,
    pub per_monitor_positions: HashMap<String, (i32, i32)>,
    pub stealth: StealthReport,
}

impl Default for IslandState {
    fn default() -> Self {
        Self {
            expanded: false,
            click_through: false,
            hidden: false,
            current_monitor_id: None,
            per_monitor_positions: HashMap::new(),
            stealth: StealthReport::default(),
        }
    }
}

impl IslandState {
    pub fn logical_dimensions(&self) -> (f64, f64) {
        if self.expanded {
            (EXPANDED_LOGICAL_WIDTH, EXPANDED_LOGICAL_HEIGHT)
        } else {
            (COMPACT_LOGICAL_WIDTH, COMPACT_LOGICAL_HEIGHT)
        }
    }

    pub fn physical_dimensions(&self, scale_factor: f64) -> (i32, i32) {
        let (lw, lh) = self.logical_dimensions();
        (
            (lw * scale_factor).round() as i32,
            (lh * scale_factor).round() as i32,
        )
    }

    /// Computes the natural Dynamic Island home position: top-center of the primary
    /// monitor, slightly inset from the top edge.
    pub fn compute_home_position(&self, primary: &MonitorRect) -> (i32, i32) {
        let (pw, _ph) = self.physical_dimensions(primary.scale_factor);
        let inset = (HOME_TOP_INSET_LOGICAL * primary.scale_factor).round() as i32;
        let x = primary.x + (primary.width - pw) / 2;
        let y = primary.y + inset;
        primary.clamp_top_left(x, y, pw, _ph)
    }

    /// Given the current window position and old physical width, computes a new top-left
    /// position that preserves horizontal centering when toggling compact <-> expanded,
    /// clamped within the containing monitor.
    pub fn compute_resized_position(
        &self,
        current_x: i32,
        current_y: i32,
        old_phys_w: i32,
        monitor: &MonitorRect,
    ) -> (i32, i32) {
        let (new_w, new_h) = self.physical_dimensions(monitor.scale_factor);
        let center_x = current_x + old_phys_w / 2;
        let desired_x = center_x - new_w / 2;
        monitor.clamp_top_left(desired_x, current_y, new_w, new_h)
    }

    /// Finds the monitor containing the center of the window, falling back to primary or first.
    pub fn find_monitor_for_window<'a>(
        monitors: &'a [MonitorRect],
        win_x: i32,
        win_y: i32,
        win_w: i32,
        win_h: i32,
    ) -> Option<&'a MonitorRect> {
        let cx = win_x + win_w / 2;
        let cy = win_y + win_h / 2;
        monitors
            .iter()
            .find(|m| m.contains_point(cx, cy))
            .or_else(|| monitors.iter().find(|m| m.is_primary))
            .or_else(|| monitors.first())
    }

    /// Records the window's latest position for whichever monitor currently holds it.
    pub fn record_position(
        &mut self,
        monitors: &[MonitorRect],
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) {
        if let Some(m) = Self::find_monitor_for_window(monitors, x, y, w, h) {
            self.current_monitor_id = Some(m.id.clone());
            self.per_monitor_positions.insert(m.id.clone(), (x, y));
        }
    }
}

#[derive(Debug, Error)]
pub enum OverlayError {
    #[error("failed to query display monitors: {0}")]
    MonitorQuery(String),
    #[error("failed to update window state: {0}")]
    WindowOp(String),
    #[error("failed to apply native Windows attribute: {0}")]
    NativeFlag(String),
}

/// Collects all connected monitors as `MonitorRect`s, marking the primary display.
pub fn list_monitors(window: &WebviewWindow) -> Result<Vec<MonitorRect>, OverlayError> {
    let primary = window
        .primary_monitor()
        .map_err(|e| OverlayError::MonitorQuery(e.to_string()))?;
    let primary_pos = primary.as_ref().map(|m| *m.position());
    let primary_name = primary.as_ref().and_then(|m| m.name().cloned());

    let available = window
        .available_monitors()
        .map_err(|e| OverlayError::MonitorQuery(e.to_string()))?;

    let rects = available
        .iter()
        .map(|m| {
            let is_primary = match (&primary_name, m.name()) {
                (Some(pn), Some(mn)) => pn == mn,
                _ => primary_pos.map(|p| p == *m.position()).unwrap_or(false),
            };
            MonitorRect::from_tauri(m, is_primary)
        })
        .collect();
    Ok(rects)
}

/// Moves the Dynamic Island back to its natural home position (top-center of primary monitor).
pub fn snap_to_home(
    window: &WebviewWindow,
    state: &mut IslandState,
) -> Result<(i32, i32), OverlayError> {
    let monitors = list_monitors(window)?;
    let primary = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .ok_or_else(|| OverlayError::MonitorQuery("no connected monitors found".into()))?;

    let (pw, ph) = state.physical_dimensions(primary.scale_factor);
    let (hx, hy) = state.compute_home_position(primary);

    window
        .set_size(Size::Physical(PhysicalSize::new(pw as u32, ph as u32)))
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;
    window
        .set_position(Position::Physical(PhysicalPosition::new(hx, hy)))
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;

    state.current_monitor_id = Some(primary.id.clone());
    state.per_monitor_positions.insert(primary.id.clone(), (hx, hy));
    Ok((hx, hy))
}

/// Expands or collapses the Dynamic Island while preserving horizontal center on the active monitor.
pub fn set_expanded(
    window: &WebviewWindow,
    state: &mut IslandState,
    expanded: bool,
) -> Result<(), OverlayError> {
    let monitors = list_monitors(window)?;
    let pos = window
        .outer_position()
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;
    let size = window
        .outer_size()
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;

    let monitor = IslandState::find_monitor_for_window(
        &monitors,
        pos.x,
        pos.y,
        size.width as i32,
        size.height as i32,
    )
    .ok_or_else(|| OverlayError::MonitorQuery("no monitor found".into()))?
    .clone();

    state.expanded = expanded;
    let (new_w, new_h) = state.physical_dimensions(monitor.scale_factor);
    let (new_x, new_y) =
        state.compute_resized_position(pos.x, pos.y, size.width as i32, &monitor);

    window
        .set_size(Size::Physical(PhysicalSize::new(
            new_w as u32,
            new_h as u32,
        )))
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;
    window
        .set_position(Position::Physical(PhysicalPosition::new(new_x, new_y)))
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;

    state.current_monitor_id = Some(monitor.id.clone());
    state
        .per_monitor_positions
        .insert(monitor.id, (new_x, new_y));
    Ok(())
}

/// Moves the Dynamic Island to the remembered position on `monitor_id` (or its top-center).
pub fn move_to_monitor(
    window: &WebviewWindow,
    state: &mut IslandState,
    monitor_id: &str,
) -> Result<(), OverlayError> {
    let monitors = list_monitors(window)?;
    let target = monitors
        .iter()
        .find(|m| m.id == monitor_id)
        .ok_or_else(|| OverlayError::MonitorQuery(format!("unknown monitor '{monitor_id}'")))?;

    let (pw, ph) = state.physical_dimensions(target.scale_factor);
    let (x, y) = state
        .per_monitor_positions
        .get(&target.id)
        .copied()
        .map(|(rx, ry)| target.clamp_top_left(rx, ry, pw, ph))
        .unwrap_or_else(|| state.compute_home_position(target));

    window
        .set_size(Size::Physical(PhysicalSize::new(pw as u32, ph as u32)))
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;
    window
        .set_position(Position::Physical(PhysicalPosition::new(x, y)))
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;

    state.current_monitor_id = Some(target.id.clone());
    state.per_monitor_positions.insert(target.id.clone(), (x, y));
    Ok(())
}

/// Toggles click-through mode (`set_ignore_cursor_events` + `WS_EX_TRANSPARENT` on Windows).
pub fn set_click_through(
    window: &WebviewWindow,
    state: &mut IslandState,
    enabled: bool,
) -> Result<(), OverlayError> {
    window
        .set_ignore_cursor_events(enabled)
        .map_err(|e| OverlayError::WindowOp(e.to_string()))?;

    #[cfg(target_os = "windows")]
    apply_windows_ex_style_flag(window, windows::Win32::UI::WindowsAndMessaging::WS_EX_TRANSPARENT.0, enabled)?;

    state.click_through = enabled;
    state.stealth.click_through = enabled;
    Ok(())
}

/// Temporarily toggles `WS_EX_NOACTIVATE` so users can type in the prompt input when desired,
/// while keeping the island strictly non-activating at all other times.
pub fn set_non_activating(window: &WebviewWindow, non_activating: bool) -> Result<(), OverlayError> {
    #[cfg(target_os = "windows")]
    {
        apply_windows_ex_style_flag(
            window,
            windows::Win32::UI::WindowsAndMessaging::WS_EX_NOACTIVATE.0,
            non_activating,
        )?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, non_activating);
    }
    Ok(())
}

/// Applies Windows stealth attributes:
/// - `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` with `WDA_MONITOR` fallback
/// - `WS_EX_NOACTIVATE` (prevents stealing foreground focus)
/// - `WS_EX_TOOLWINDOW` (omits window from Alt+Tab switcher and taskbar)
pub fn apply_stealth_flags(window: &WebviewWindow) -> StealthReport {
    let mut report = StealthReport::default();

    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowDisplayAffinity, SetWindowLongPtrW, GWL_EXSTYLE,
            WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };

        let hwnd = match window.window_handle() {
            Ok(h) => match h.as_raw() {
                RawWindowHandle::Win32(win32) => HWND(win32.hwnd.get() as *mut core::ffi::c_void),
                other => {
                    report
                        .notes
                        .push(format!("Unsupported raw window handle: {other:?}"));
                    return report;
                }
            },
            Err(e) => {
                report
                    .notes
                    .push(format!("Failed to acquire window handle: {e}"));
                return report;
            }
        };

        unsafe {
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let desired = ex_style
                | (WS_EX_NOACTIVATE.0 as isize)
                | (WS_EX_TOOLWINDOW.0 as isize);
            let prev = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired);
            if prev != 0 || ex_style == 0 {
                report.no_activate_applied = true;
                report.tool_window_applied = true;
            } else {
                let err = windows::core::Error::from_win32();
                report
                    .notes
                    .push(format!("SetWindowLongPtrW warning: {err}"));
            }

            match SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                Ok(()) => {
                    report.affinity_mode = DisplayAffinityMode::ExcludeFromCapture;
                    report.notes.push(
                        "WDA_EXCLUDEFROMCAPTURE applied (requires Win10 2004+ / Win11; see docs/detection-notes.md for residual surfaces)."
                            .to_string(),
                    );
                }
                Err(e1) => {
                    report.notes.push(format!(
                        "WDA_EXCLUDEFROMCAPTURE failed ({e1}); trying WDA_MONITOR fallback."
                    ));
                    match SetWindowDisplayAffinity(hwnd, WDA_MONITOR) {
                        Ok(()) => {
                            report.affinity_mode = DisplayAffinityMode::MonitorFallback;
                            report.notes.push(
                                "WDA_MONITOR fallback applied (renders black rectangle in captures)."
                                    .to_string(),
                            );
                        }
                        Err(e2) => {
                            report.affinity_mode = DisplayAffinityMode::Unsupported;
                            report
                                .notes
                                .push(format!("WDA_MONITOR fallback also failed: {e2}"));
                        }
                    }
                }
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
        report
            .notes
            .push("Capture exclusion via SetWindowDisplayAffinity is Windows-only.".to_string());
    }

    report
}

#[cfg(target_os = "windows")]
fn apply_windows_ex_style_flag(
    window: &WebviewWindow,
    flag_bits: u32,
    enable: bool,
) -> Result<(), OverlayError> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE,
    };

    let handle = window
        .window_handle()
        .map_err(|e| OverlayError::NativeFlag(e.to_string()))?;
    let hwnd = match handle.as_raw() {
        RawWindowHandle::Win32(w) => HWND(w.hwnd.get() as *mut core::ffi::c_void),
        _ => return Err(OverlayError::NativeFlag("non-Win32 handle".into())),
    };

    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let updated = if enable {
            current | (flag_bits as isize)
        } else {
            current & !(flag_bits as isize)
        };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitors() -> Vec<MonitorRect> {
        vec![
            MonitorRect {
                id: "DISPLAY1".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            MonitorRect {
                id: "DISPLAY2".into(),
                x: 1920,
                y: 0,
                width: 2560,
                height: 1440,
                scale_factor: 1.25,
                is_primary: false,
            },
        ]
    }

    #[test]
    fn computes_primary_home_position_top_center() {
        let state = IslandState::default();
        let monitors = sample_monitors();
        let (x, y) = state.compute_home_position(&monitors[0]);
        // (1920 - 260) / 2 = 830, inset = 10
        assert_eq!(x, 830);
        assert_eq!(y, 10);
    }

    #[test]
    fn preserves_center_and_clamps_on_expand_collapse() {
        let state = IslandState {
            expanded: true,
            ..Default::default()
        };
        let monitors = sample_monitors();

        // Expanding from compact position (830, 10) on primary (scale 1.0):
        let (exp_x, exp_y) =
            state.compute_resized_position(830, 10, COMPACT_LOGICAL_WIDTH as i32, &monitors[0]);
        // Center was 830 + 130 = 960. New width 480 -> 960 - 240 = 720.
        assert_eq!(exp_x, 720);
        assert_eq!(exp_y, 10);

        // Near right edge of secondary monitor: must clamp inside DISPLAY2.
        let (clamped_x, _) =
            state.compute_resized_position(4400, 20, 325, &monitors[1]);
        let (new_w, _) = state.physical_dimensions(monitors[1].scale_factor);
        assert!(clamped_x + new_w <= monitors[1].x + monitors[1].width);
    }

    #[test]
    fn tracks_positions_per_monitor() {
        let mut state = IslandState::default();
        let monitors = sample_monitors();

        state.record_position(&monitors, 2500, 120, 260, 44);
        assert_eq!(state.current_monitor_id.as_deref(), Some("DISPLAY2"));
        assert_eq!(
            state.per_monitor_positions.get("DISPLAY2").copied(),
            Some((2500, 120))
        );

        state.record_position(&monitors, 400, 50, 260, 44);
        assert_eq!(state.current_monitor_id.as_deref(), Some("DISPLAY1"));
        assert_eq!(
            state.per_monitor_positions.get("DISPLAY1").copied(),
            Some((400, 50))
        );
    }
}

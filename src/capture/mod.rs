//! In-memory screen-region capture and local Windows OCR pipeline.
//!
//! Design constraints:
//! - Zero disk writes by default: pixels stay strictly in volatile RAM.
//! - `InMemoryFrame` implements `Drop` to overwrite pixel bytes with zeros
//!   before releasing heap memory immediately after OCR completes.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::telemetry_lab::StageTimer;

/// Screen coordinates in virtual desktop pixels.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaptureRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl CaptureRegion {
    /// Clamps `self` to fit inside `bounds` and ensures non-zero dimensions if possible.
    pub fn clamp_to(&self, bounds: CaptureRegion) -> Option<CaptureRegion> {
        let left = self.x.max(bounds.x);
        let top = self.y.max(bounds.y);
        let right = (self.x.saturating_add(self.width as i32))
            .min(bounds.x.saturating_add(bounds.width as i32));
        let bottom = (self.y.saturating_add(self.height as i32))
            .min(bounds.y.saturating_add(bounds.height as i32));

        if right <= left || bottom <= top {
            return None;
        }

        Some(CaptureRegion {
            x: left,
            y: top,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        })
    }
}

/// Raw BGRA8 pixel buffer held strictly in memory and zeroed on drop.
#[derive(Debug)]
pub struct InMemoryFrame {
    pub region: CaptureRegion,
    bgra: Vec<u8>,
}

impl InMemoryFrame {
    /// Constructs a validated `InMemoryFrame` from raw BGRA8 bytes.
    pub fn from_bgra(region: CaptureRegion, bgra: Vec<u8>) -> Result<Self, CaptureError> {
        let expected = (region.width as usize)
            .checked_mul(region.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| CaptureError::InvalidRegion("region dimensions overflow".into()))?;
        if expected == 0 || bgra.len() != expected {
            return Err(CaptureError::InvalidRegion(format!(
                "expected {expected} bytes for {}x{} BGRA, got {}",
                region.width,
                region.height,
                bgra.len()
            )));
        }
        Ok(Self { region, bgra })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bgra
    }

    pub fn byte_len(&self) -> usize {
        self.bgra.len()
    }
}

impl Drop for InMemoryFrame {
    fn drop(&mut self) {
        // Explicitly scrub raw screen pixels before releasing the allocation.
        for byte in &mut self.bgra {
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
        self.bgra.clear();
        self.bgra.shrink_to_fit();
    }
}

/// Output from local OCR along with timing metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OcrResult {
    pub text: String,
    pub line_count: usize,
    pub capture_ms: u64,
    pub ocr_ms: u64,
}

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("invalid capture region: {0}")]
    InvalidRegion(String),
    #[error("screen capture failed: {0}")]
    CaptureFailed(String),
    #[error("local OCR failed: {0}")]
    OcrFailed(String),
    #[error("local OCR is unsupported on this platform")]
    UnsupportedPlatform,
}

/// Captures a screen region (or the active foreground window / cursor neighborhood)
/// completely in memory without touching the filesystem, runs local OCR, and drops
/// the pixel buffer immediately afterwards.
pub fn capture_and_ocr(region: Option<CaptureRegion>) -> Result<OcrResult, CaptureError> {
    let cap_timer = StageTimer::start();
    let frame = capture_region_in_memory(region)?;
    let capture_ms = cap_timer.elapsed_ms();

    let ocr_timer = StageTimer::start();
    // Move `frame` into `run_local_ocr` so its buffer is zeroed & freed before returning.
    let (text, line_count) = run_local_ocr(frame)?;
    let ocr_ms = ocr_timer.elapsed_ms();

    Ok(OcrResult {
        text,
        line_count,
        capture_ms,
        ocr_ms,
    })
}

/// Captures pixels from the requested region, or from the focused foreground window
/// (falling back to a 960x540 neighborhood around the cursor on the primary monitor).
pub fn capture_region_in_memory(
    region: Option<CaptureRegion>,
) -> Result<InMemoryFrame, CaptureError> {
    #[cfg(target_os = "windows")]
    {
        let target = match region {
            Some(r) => r,
            None => default_focus_or_cursor_region()?,
        };
        windows_capture_bgra(target)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = region;
        Err(CaptureError::UnsupportedPlatform)
    }
}

/// Runs local OCR on `frame` and consumes/zeroes `frame` immediately on completion.
pub fn run_local_ocr(frame: InMemoryFrame) -> Result<(String, usize), CaptureError> {
    #[cfg(target_os = "windows")]
    {
        let result = windows_ocr_bgra(
            frame.region.width as i32,
            frame.region.height as i32,
            frame.as_bytes(),
        );
        // Explicitly drop & zero pixels immediately after WinRT SoftwareBitmap copy.
        drop(frame);
        result
    }

    #[cfg(not(target_os = "windows"))]
    {
        drop(frame);
        Err(CaptureError::UnsupportedPlatform)
    }
}

#[cfg(target_os = "windows")]
fn virtual_screen_bounds() -> CaptureRegion {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw > 0 && vh > 0 {
            CaptureRegion {
                x: vx,
                y: vy,
                width: vw as u32,
                height: vh as u32,
            }
        } else {
            CaptureRegion {
                x: 0,
                y: 0,
                width: GetSystemMetrics(SM_CXSCREEN).max(1) as u32,
                height: GetSystemMetrics(SM_CYSCREEN).max(1) as u32,
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn default_focus_or_cursor_region() -> Result<CaptureRegion, CaptureError> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetWindowRect,
    };

    let bounds = virtual_screen_bounds();
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.0.is_null() {
            let mut rect = RECT::default();
            if GetWindowRect(fg, &mut rect).is_ok() {
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                if w >= 64 && h >= 64 {
                    let candidate = CaptureRegion {
                        x: rect.left,
                        y: rect.top,
                        width: w as u32,
                        height: h as u32,
                    };
                    if let Some(clamped) = candidate.clamp_to(bounds) {
                        return Ok(clamped);
                    }
                }
            }
        }

        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let candidate = CaptureRegion {
                x: pt.x - 480,
                y: pt.y - 270,
                width: 960,
                height: 540,
            };
            if let Some(clamped) = candidate.clamp_to(bounds) {
                return Ok(clamped);
            }
        }
    }

    Ok(bounds)
}

#[cfg(target_os = "windows")]
fn windows_capture_bgra(region: CaptureRegion) -> Result<InMemoryFrame, CaptureError> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HGDIOBJ, SRCCOPY,
    };

    if region.width == 0 || region.height == 0 {
        return Err(CaptureError::InvalidRegion(
            "capture width and height must be > 0".into(),
        ));
    }

    unsafe {
        let hdc_screen = GetDC(HWND(std::ptr::null_mut()));
        if hdc_screen.is_invalid() {
            return Err(CaptureError::CaptureFailed("GetDC returned null".into()));
        }

        let hdc_mem = CreateCompatibleDC(hdc_screen);
        if hdc_mem.is_invalid() {
            ReleaseDC(HWND(std::ptr::null_mut()), hdc_screen);
            return Err(CaptureError::CaptureFailed(
                "CreateCompatibleDC failed".into(),
            ));
        }

        let h_bitmap =
            CreateCompatibleBitmap(hdc_screen, region.width as i32, region.height as i32);
        if h_bitmap.is_invalid() {
            let _ = DeleteDC(hdc_mem);
            ReleaseDC(HWND(std::ptr::null_mut()), hdc_screen);
            return Err(CaptureError::CaptureFailed(
                "CreateCompatibleBitmap failed".into(),
            ));
        }

        let old_obj = SelectObject(hdc_mem, HGDIOBJ(h_bitmap.0));
        let blit_res = BitBlt(
            hdc_mem,
            0,
            0,
            region.width as i32,
            region.height as i32,
            hdc_screen,
            region.x,
            region.y,
            SRCCOPY,
        );

        if let Err(e) = blit_res {
            let _ = SelectObject(hdc_mem, old_obj);
            let _ = DeleteObject(HGDIOBJ(h_bitmap.0));
            let _ = DeleteDC(hdc_mem);
            ReleaseDC(HWND(std::ptr::null_mut()), hdc_screen);
            return Err(CaptureError::CaptureFailed(format!("BitBlt failed: {e}")));
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: region.width as i32,
                // Negative height requests top-down scanline order.
                biHeight: -(region.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let byte_len = (region.width as usize) * (region.height as usize) * 4;
        let mut pixels = vec![0u8; byte_len];

        let scanlines = GetDIBits(
            hdc_mem,
            h_bitmap,
            0,
            region.height,
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        let _ = SelectObject(hdc_mem, old_obj);
        let _ = DeleteObject(HGDIOBJ(h_bitmap.0));
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(HWND(std::ptr::null_mut()), hdc_screen);

        if scanlines == 0 {
            return Err(CaptureError::CaptureFailed(
                "GetDIBits returned 0 scanlines".into(),
            ));
        }

        InMemoryFrame::from_bgra(region, pixels)
    }
}

#[cfg(target_os = "windows")]
fn ensure_winrt_initialized() {
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
    // Ignore RPC_E_CHANGED_MODE if the calling thread already initialized COM as STA.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
}

#[cfg(target_os = "windows")]
fn windows_ocr_bgra(
    width: i32,
    height: i32,
    bgra: &[u8],
) -> Result<(String, usize), CaptureError> {
    use windows::core::Interface;
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{Buffer, IBuffer};
    use windows::Win32::System::WinRT::IBufferByteAccess;

    ensure_winrt_initialized();

    let len = u32::try_from(bgra.len())
        .map_err(|_| CaptureError::InvalidRegion("frame exceeds u32 length".into()))?;
    let buffer = Buffer::Create(len).map_err(|e| CaptureError::OcrFailed(e.to_string()))?;
    buffer
        .SetLength(len)
        .map_err(|e| CaptureError::OcrFailed(e.to_string()))?;

    let byte_access: IBufferByteAccess = buffer
        .cast()
        .map_err(|e| CaptureError::OcrFailed(e.to_string()))?;
    unsafe {
        let ptr = byte_access
            .Buffer()
            .map_err(|e| CaptureError::OcrFailed(e.to_string()))?;
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), ptr, bgra.len());
    }

    let ibuf: IBuffer = buffer
        .cast()
        .map_err(|e| CaptureError::OcrFailed(e.to_string()))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        width,
        height,
    )
    .map_err(|e| CaptureError::OcrFailed(e.to_string()))?;

    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| CaptureError::OcrFailed(format!("OcrEngine init failed: {e}")))?;

    let ocr_result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| CaptureError::OcrFailed(e.to_string()))?
        .get()
        .map_err(|e| CaptureError::OcrFailed(e.to_string()))?;

    let lines = ocr_result
        .Lines()
        .map_err(|e| CaptureError::OcrFailed(e.to_string()))?;

    let mut out_lines = Vec::new();
    for line in lines {
        let line_text = line
            .Text()
            .map_err(|e| CaptureError::OcrFailed(e.to_string()))?
            .to_string();
        if !line_text.trim().is_empty() {
            out_lines.push(line_text);
        }
    }

    let count = out_lines.len();
    Ok((out_lines.join("\n"), count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_capture_region_to_virtual_bounds() {
        let bounds = CaptureRegion {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let outside = CaptureRegion {
            x: -100,
            y: -50,
            width: 300,
            height: 200,
        };
        assert_eq!(
            outside.clamp_to(bounds),
            Some(CaptureRegion {
                x: 0,
                y: 0,
                width: 200,
                height: 150,
            })
        );

        let disjoint = CaptureRegion {
            x: 3000,
            y: 0,
            width: 100,
            height: 100,
        };
        assert_eq!(disjoint.clamp_to(bounds), None);
    }

    #[test]
    fn validates_in_memory_frame_dimensions() {
        let reg = CaptureRegion {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        assert!(InMemoryFrame::from_bgra(reg, vec![0u8; 15]).is_err());
        let frame = InMemoryFrame::from_bgra(reg, vec![0xAAu8; 16]).unwrap();
        assert_eq!(frame.byte_len(), 16);
        drop(frame);
    }
}

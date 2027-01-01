//! Windows-only FFI for the crate: a DirectComposition visual for the swapchain
//! to present into, the global cursor query, the room beside the taskbar, where the
//! other viewers are, how much graphics memory is ours, and letting go of the console.
//!
//! # Why this exists
//!
//! A swapchain bound to a plain window handle (HWND) cannot be transparent on
//! Windows through wgpu. wgpu's DX12 backend hard-codes `Opaque` for HWND
//! surfaces, and the Vulkan and GL backends pass the driver's answer through,
//! which on NVIDIA is `Opaque` only. A swapchain created *for composition* and
//! attached to a DirectComposition visual is premultiplied-alpha aware, and
//! the desktop window manager blends it over whatever is behind the window.
//!
//! The window must also be created with `WS_EX_NOREDIRECTIONBITMAP`
//! (`with_no_redirection_bitmap(true)` in winit). Without it the window manager
//! keeps an opaque redirection surface under the visual and the background
//! comes out white.
//!
//! wgpu never calls `IDCompositionDevice::Commit`, so the caller must, after
//! the surface is configured and again after every reconfigure.
//!
//! # Scope of the unsafe code
//!
//! This is the only module in the crate allowed to use `unsafe`. Everything
//! unsafe here is a COM call, the hand-off of a raw visual pointer to wgpu, the
//! one `GetCursorPos` call in [`cursor_position`] (winit has no global pointer
//! query), the one `GetMonitorInfoW` call in [`work_area`] (winit knows only the
//! whole screen), a call in [`other_viewers`] (winit knows only its own windows), the
//! way to wgpu's own adapter in [`graphics_memory`] (wgpu does not pass the share on),
//! or a console call (the standard library has none). No Win32
//! type escapes: callers see [`Composition`] as an opaque guard and the rest as
//! plain numbers.

#![allow(unsafe_code)]

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, RECT};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::DXGI_MEMORY_SEGMENT_GROUP_LOCAL;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::System::Console::{
    FreeConsole, GetConsoleMode, GetConsoleProcessList, GetConsoleWindow, GetStdHandle, SetStdHandle, CONSOLE_MODE,
    STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowRect, GetWindowThreadProcessId};
use winit::window::Window;

/// The DirectComposition objects that keep a visual attached to a window.
///
/// Must outlive the surface made from the visual, so it is stored after the
/// surface and dropped after it.
pub struct Composition {
    device: IDCompositionDevice,
    // Held only to keep the objects alive; releasing the target detaches the
    // visual tree from the window.
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
}

impl Composition {
    /// Publishes pending changes to the window manager.
    ///
    /// Failure is returned rather than ignored so the caller can report it,
    /// but it is not fatal: the next commit will publish everything again.
    pub fn commit(&self) -> Result<(), String> {
        // SAFETY: `device` is a live COM interface owned by `self`, and
        // `Commit` takes no pointers.
        unsafe { self.device.Commit() }.map_err(|e| format!("DirectComposition commit failed: {e}"))
    }
}

/// The pointer's position on the virtual screen in physical pixels, or `None`
/// when Windows will not say (for example on a locked desktop).
///
/// A click-through window receives no `CursorMoved`, so this is how a window
/// that ignores the mouse can still know where it is.
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut point = windows::Win32::Foundation::POINT::default();
    // SAFETY: `point` is a live, writable POINT for the duration of the call,
    // and `GetCursorPos` takes no other pointers.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point) }.ok()?;
    Some((point.x, point.y))
}

/// The part of a screen the taskbar leaves free, as a position and a size.
pub fn work_area(screen: &winit::monitor::MonitorHandle) -> Option<((i32, i32), (u32, u32))> {
    use winit::platform::windows::MonitorHandleExtWindows;
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is live and writable for the duration of the call and states
    // its own size. A handle to a screen that is gone makes the call fail.
    unsafe { GetMonitorInfoW(HMONITOR(screen.hmonitor() as *mut _), &mut info) }.ok().ok()?;
    let area = info.rcWork;
    Some(((area.left, area.top), (area.right.abs_diff(area.left), area.bottom.abs_diff(area.top))))
}

/// How many bytes of graphics memory Windows allots this program at the moment, and
/// how many it holds. `None` for an adapter that is not used through Direct3D 12.
pub fn graphics_memory(adapter: &wgpu::Adapter) -> Option<(u64, u64)> {
    // SAFETY: `adapter` keeps wgpu's own alive, which is only asked something here.
    // Nothing is changed or destroyed.
    let adapter = unsafe { adapter.as_hal::<wgpu::hal::api::Dx12>() }?;
    let memory = adapter.raw_adapter().query_video_memory_info(DXGI_MEMORY_SEGMENT_GROUP_LOCAL).ok()?;
    Some((memory.Budget, memory.CurrentUsage))
}

/// The class of a visible viewer's window, by which others know it.
pub const WINDOW_CLASS: &str = "Animated2D viewer";

/// Where the windows of the other running viewers are, each a position and a size.
pub fn other_viewers() -> Vec<((i32, i32), (u32, u32))> {
    let class = HSTRING::from(WINDOW_CLASS);
    let (mut found, mut window) = (Vec::new(), HWND::default());
    // The search could go round for ever while windows change places.
    for _ in 0..1000 {
        // SAFETY: `class` outlives the call and ends with a zero. A handle to a window
        // that is gone makes the call fail.
        let Ok(next) = (unsafe { FindWindowExW(HWND::default(), window, &class, PCWSTR::null()) }) else { break };
        window = next;
        let (mut process, mut rect) = (0, RECT::default());
        // SAFETY: both targets are live and writable for the duration of the calls,
        // which fail for a window that is gone.
        let known = unsafe {
            GetWindowThreadProcessId(window, Some(&mut process));
            GetWindowRect(window, &mut rect).is_ok()
        };
        if known && process != std::process::id() {
            found.push(((rect.left, rect.top), (rect.right.abs_diff(rect.left), rect.bottom.abs_diff(rect.top))));
        }
    }
    found
}

/// Whether no other program uses this one's console.
fn has_own_console() -> bool {
    // SAFETY: the buffer is live and writable for the duration of the call, and
    // its length goes with it. The answer is a count, also where it is too short.
    unsafe { GetConsoleProcessList(&mut [0]) == 1 }
}

/// Whether this program has a console to itself, and one with a window.
pub fn has_own_console_window() -> bool {
    // SAFETY: takes no arguments.
    has_own_console() && !unsafe { GetConsoleWindow() }.is_invalid()
}

/// Lets go of the console, which closes its window, unless another program uses it.
pub fn leave_own_console() {
    if !has_own_console() {
        return;
    }
    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // A console handle dies with the console, and a file opened later may get
        // the same number: what is printed would then go into that file. Files and
        // pipes stay.
        // SAFETY: `mode` is live and writable for the duration of the call, and the
        // others take no pointers. The standard library asks for the handle anew at
        // every use, and takes none for a closed stream.
        unsafe {
            let mut mode = CONSOLE_MODE::default();
            if GetStdHandle(stream).is_ok_and(|handle| GetConsoleMode(handle, &mut mode).is_ok()) {
                let _ = SetStdHandle(stream, HANDLE::default());
            }
        }
    }
    // SAFETY: takes no arguments.
    let _ = unsafe { FreeConsole() };
}

/// Makes a wgpu surface that presents through a DirectComposition visual
/// attached to `window`.
///
/// The surface is created from `instance`, which must be the instance the
/// device is later requested from.
pub fn create_surface(
    instance: &wgpu::Instance,
    window: &Window,
) -> Result<(wgpu::Surface<'static>, Composition), String> {
    let hwnd = hwnd_of(window)?;

    // SAFETY: each call below is a COM method invoked on an interface this
    // function created and still holds. `hwnd` came from a live winit window
    // that the caller keeps alive for at least as long as the returned
    // `Composition`. `visual.as_raw()` is a valid `IDCompositionVisual`
    // pointer; wgpu takes its own reference to it while creating the
    // swapchain, and `Composition` keeps ours alive for the surface's lifetime.
    unsafe {
        let device: IDCompositionDevice =
            DCompositionCreateDevice2(None).map_err(|e| format!("DCompositionCreateDevice2 failed: {e}"))?;
        let target = device.CreateTargetForHwnd(hwnd, true).map_err(|e| format!("CreateTargetForHwnd failed: {e}"))?;
        let visual = device.CreateVisual().map_err(|e| format!("CreateVisual failed: {e}"))?;
        target.SetRoot(&visual).map_err(|e| format!("SetRoot failed: {e}"))?;
        let surface = instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(visual.as_raw()))
            .map_err(|e| format!("could not create a composition surface: {e}"))?;
        Ok((surface, Composition { device, _target: target, _visual: visual }))
    }
}

fn hwnd_of(window: &Window) -> Result<HWND, String> {
    let handle = window.window_handle().map_err(|e| format!("the window has no native handle: {e}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Ok(HWND(h.hwnd.get() as *mut _)),
        other => Err(format!("expected a Win32 window handle, got {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_tells_the_share_of_the_graphics_memory() {
        let Ok(gpu) = a2d_render::GpuContext::headless() else { return };
        let (share, _) = graphics_memory(&gpu.adapter).expect("drawing goes through Direct3D 12");
        assert!(share > 0);
    }
}

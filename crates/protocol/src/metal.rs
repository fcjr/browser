//! One private Mach endpoint per host. Send the surface before its pipe event
//! so the reader never waits for a frame that failed to publish.
use std::{
    ffi::{CStr, c_char, c_void},
    process::Command,
    ptr::NonNull,
};

unsafe extern "C" {
    fn browser_listen(name: *mut c_char) -> u32;
    fn browser_stop_listening(port: u32);
    fn browser_receive(port: u32, pid: u32, tab: u64) -> *mut c_void;
    fn browser_release(surface: *mut c_void);
    fn browser_connect() -> bool;
    fn browser_publish(tab: u64, source: *mut c_void, width: u32, height: u32, pad: u32) -> bool;
}

pub struct Listener(u32);
impl Listener {
    pub fn attach(command: &mut Command) -> Option<Self> {
        command.env_remove("BROWSER_METAL_PORT");
        if std::env::var("BROWSER_GPU").as_deref() == Ok("0") {
            return None;
        }
        let mut name = [0; 128]; // BOOTSTRAP_MAX_NAME_LEN
        let port = unsafe { browser_listen(name.as_mut_ptr()) };
        if port == 0 {
            eprintln!("Metal IPC unavailable, falling back to software frames");
            return None;
        }
        let name = unsafe { CStr::from_ptr(name.as_ptr()) };
        command.env("BROWSER_METAL_PORT", name.to_str().unwrap());
        Some(Self(port))
    }
    pub fn receive(&self, pid: u32, tab: u64) -> Option<Surface> {
        NonNull::new(unsafe { browser_receive(self.0, pid, tab) }).map(Surface)
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        unsafe { browser_stop_listening(self.0) };
    }
}

pub struct Surface(NonNull<c_void>);
// SAFETY: the receiver holds a global IOSurface use count across threads.
// The producer cannot recycle it until this handle is dropped.
unsafe impl Send for Surface {}
impl Surface {
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { browser_release(self.as_ptr()) };
    }
}

/// # Safety
/// Call once on the Chromium UI thread before creating any pages.
pub unsafe fn connect() -> bool {
    unsafe { browser_connect() }
}

/// # Safety
/// Only call from the Chromium UI thread after connecting, with a live
/// IOSurface valid for the full duration of the accelerated paint callback.
pub unsafe fn publish(tab: u64, source: *mut c_void, width: i32, height: i32) -> bool {
    super::frame_size(width, height).is_ok()
        && unsafe { browser_publish(tab, source, width as u32, height as u32, super::EDGE_PAD) }
}

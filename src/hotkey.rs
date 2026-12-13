//! One live Carbon hotkey. `register` swaps atomically: the old key stays active if the new one is refused.
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::null_mut;

use crate::ffi::*;
use crate::prefs::HotKey;
use crate::util::{log, now};

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn Fn(f64)>>> = const { RefCell::new(None) };
    static REF: Cell<*mut c_void> = const { Cell::new(null_mut()) };
    static CURRENT: Cell<Option<HotKey>> = const { Cell::new(None) };
}

extern "C" fn on_event(_: *mut c_void, event: *mut c_void, _: *mut c_void) -> i32 {
    // time from the key press itself, so BENCH numbers include event delivery
    let t = unsafe { GetEventTime(event) };
    let t0 = if t > 0.0 && t <= now() { t } else { now() };
    // handled synchronously: the shelf is on screen in the same turn of the run loop
    HANDLER.with(|h| if let Some(f) = h.borrow().as_ref() { f(t0) });
    0
}

/// Install the Carbon handler once; `f` gets the timestamp the key arrived.
pub fn install(f: impl Fn(f64) + 'static) {
    HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    let spec = EventTypeSpec { class: u32::from_be_bytes(*b"keyb"), kind: 5 }; // kEventHotKeyPressed
    unsafe { InstallEventHandler(GetApplicationEventTarget(), on_event, 1, &spec, null_mut(), null_mut()) };
}

pub fn current() -> Option<HotKey> { CURRENT.with(|c| c.get()) }

pub fn register(k: HotKey) -> i32 {
    if current() == Some(k) && !REF.with(|r| r.get()).is_null() { return 0; }
    let mut new = null_mut();
    let st = unsafe { RegisterEventHotKey(k.code, k.mods, EventHotKeyID { signature: 0x50535452, id: 1 }, GetApplicationEventTarget(), 0, &mut new) };
    log(format!("hotkey {} register status={st}", k.display()));
    if st == 0 {
        REF.with(|r| { let old = r.replace(new); if !old.is_null() { unsafe { UnregisterEventHotKey(old) }; } });
        CURRENT.with(|c| c.set(Some(k)));
    }
    st
}

thread_local! { static SUSPENDED: Cell<bool> = const { Cell::new(false) }; }
/// Stop listening for the hotkey (while Settings records a new one; Carbon would otherwise swallow the key press).
pub fn suspend() {
    if SUSPENDED.with(|s| s.replace(true)) { return; }
    REF.with(|r| { let old = r.replace(null_mut()); if !old.is_null() { unsafe { UnregisterEventHotKey(old) }; } });
}
/// Undo `suspend`; returns the registration status.
pub fn resume() -> i32 {
    if !SUSPENDED.with(|s| s.replace(false)) { return 0; }
    let Some(k) = CURRENT.with(|c| c.take()) else { return 0 };
    let st = register(k);
    if st != 0 { log(format!("hotkey {} could not be restored (status {st})", k.display())); }
    st
}

pub fn explain(st: i32, k: HotKey) -> String {
    if st == eventHotKeyExistsErr { format!("{} is already used by another app or by macOS.", k.display()) }
    else { format!("{} could not be registered (error {st}).", k.display()) }
}

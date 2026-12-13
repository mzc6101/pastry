//! Pastry: clipboard history manager for macOS. No menu bar item: open the shelf with the hotkey; settings via the
//! shelf's gear, ⌘, or by launching Pastry again.
mod card;
mod clipboard;
mod ffi;
mod glass;
mod hotkey;
mod login;
mod menu;
mod onboarding;
mod prefs;
mod settings;
mod shelf;
mod store;
mod suggest;
mod util;
mod visual;

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, sel, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;

use util::*;

pub struct App {
    pub store: store::Store,
    pub shelf: shelf::Shelf,
}
impl App {
    pub fn open_settings(&self) { self.shelf.close(); settings::show(); }
}
thread_local! { static APP: Cell<Option<&'static App>> = const { Cell::new(None) }; }
/// The app's long-lived state (main thread only).
pub fn app() -> &'static App { APP.with(|a| a.get()).expect("app not started") }

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryAppDelegate"]
    struct Delegate;
    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish(&self, _n: &NSNotification) { launched() }
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _a: &NSApplication, _v: bool) -> bool { app().open_settings(); true }
    }
);

fn launched() {
    let t0 = now();
    let trace = env("PASTRY_TRACE").is_some();
    let mut tp = t0;
    let mut mark = |what: &str| if trace { let t = now(); log(format!("TRACE {what} {:.1}ms", (t - tp) * 1000.0)); tp = t; };
    prefs::register();
    if let Some(a) = env("PASTRY_APPEARANCE") {
        let name = unsafe { if a == "dark" { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
        NSApplication::sharedApplication(mtm()).setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    }
    let path = store::default_path();
    let st = store::Store::open(&path);
    mark("store");
    visual::start_worker(&path);
    mark("worker");
    let a: &'static App = Box::leak(Box::new(App { store: st, shelf: shelf::Shelf::new() }));
    mark("shelf");
    APP.with(|c| c.set(Some(a)));
    a.shelf.install();
    hotkey::install(|t0| app().shelf.toggle(t0));
    clipboard::start(|_id, _new| app().shelf.refresh_after_change());
    mark("clipboard");
    install_menu();
    mark("menu");
    onboarding::show_if_needed();
    mark("onboarding");
    a.store.enforce(store::Retention::current(), store::unix_now());
    mark("enforce");
    let hourly = block2::RcBlock::new(|_t: std::ptr::NonNull<NSTimer>| { app().store.enforce(store::Retention::current(), store::unix_now()); });
    let t = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(3600.0, true, &hourly) };
    t.setTolerance(60.0);
    keep(t);
    let ax = ffi::ax_trusted();
    if !ax && !prefs::ax_prompted() && env("PASTRY_NO_AX_PROMPT").is_none() { // ask once; the shelf banner covers the rest
        prefs::set_ax_prompted(true);
        ffi::ax_prompt();
    }
    let k = prefs::hot_key();
    let st = hotkey::register(k);
    mark("hotkey");
    if st != 0 { app().open_settings(); settings::report_hotkey_failure(st, k); }
    // Warm model suggestions for the app that becomes frontmost (no-op while suggestions are off).
    let ws = NSWorkspace::sharedWorkspace().notificationCenter();
    let gen = std::rc::Rc::new(Cell::new(0u64));
    keep(observe(&ws, unsafe { NSWorkspaceDidActivateApplicationNotification }, None, move |n| {
        if !prefs::smart_suggestions() { return; }
        let Some(app_) = n.userInfo().and_then(|u| u.objectForKey(unsafe { NSWorkspaceApplicationKey })).and_then(|a| a.downcast::<NSRunningApplication>().ok()) else { return };
        if app_.processIdentifier() == std::process::id() as i32 { return; }
        let g = gen.get() + 1; gen.set(g);
        let gen2 = gen.clone();
        later(1.2, move || if gen2.get() == g { suggest::warm(&app_) });
    }));
    debug_switches();
    later(0.3, || app().shelf.prewarm()); // the first open is as quick as any other
    log(format!("running v{} db={} items={} ax={ax} launch={:.0}ms", app_version(), path, a.store.count(), (now() - t0) * 1000.0));
}

fn debug_switches() {
    if let Some(t) = env("PASTRY_AUTOSETTINGS") { app().open_settings(); settings::show_tab(t.parse().unwrap_or(0)); }
    if let Some(w) = env("PASTRY_AUTOMENU") { later(1.0, || app().shelf.show(now())); later(2.5, move || menu::debug(&w)); }
    if env("PASTRY_AUTOSHOW").is_some() { later(1.0, || app().shelf.show(now())); }
    if env("PASTRY_BENCH").is_some() {
        // open / close the shelf every second and time search keystrokes, then quit
        let n = std::rc::Rc::new(Cell::new(0u32));
        let block = block2::RcBlock::new(move |_t: std::ptr::NonNull<NSTimer>| {
            n.set(n.get() + 1);
            let s = &app().shelf;
            if n.get() > 12 { NSApplication::sharedApplication(mtm()).terminate(None); return; }
            if n.get() % 2 == 1 { s.show(now()) } else {
                if n.get() == 4 {
                    for q in ["a", "ab", "abc"] { let t = now(); s.search.setStringValue(&ns(q)); s.search_changed(); log(format!("BENCH keystroke reload={:.2}ms", (now() - t) * 1000.0)); }
                }
                s.close()
            }
        });
        keep(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, true, &block) });
    }
}

/// Accessory apps show no menu bar, but this menu still provides ⌘, ⌘Q ⌘W and the editing shortcuts to whichever window is key.
fn install_menu() {
    let m = mtm();
    let main = NSMenu::new(m);
    let add = |title: &str, items: Vec<Retained<NSMenuItem>>| {
        let sub = NSMenu::initWithTitle(NSMenu::alloc(m), &ns(title));
        for i in items { sub.addItem(&i); }
        let top = NSMenuItem::new(m);
        top.setTitle(&ns(title));
        top.setSubmenu(Some(&sub));
        main.addItem(&top);
    };
    let std_item = |t: &str, a: objc2::runtime::Sel, k: &str| unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(m), &ns(t), Some(a), &ns(k)) };
    let settings = menu::item("Settings…", "gearshape", ",", NSEventModifierFlags::Command, || app().open_settings());
    add("Pastry", vec![settings, NSMenuItem::separatorItem(m), std_item("Quit Pastry", sel!(terminate:), "q")]);
    add("Edit", vec![std_item("Undo", sel!(undo:), "z"), std_item("Redo", sel!(redo:), "Z"), NSMenuItem::separatorItem(m), std_item("Cut", sel!(cut:), "x"),
                     std_item("Copy", sel!(copy:), "c"), std_item("Paste", sel!(paste:), "v"), std_item("Select All", sel!(selectAll:), "a")]);
    add("Window", vec![std_item("Close", sel!(performClose:), "w")]);
    NSApplication::sharedApplication(m).setMainMenu(Some(&main));
}

fn others() -> Vec<Retained<NSRunningApplication>> {
    let Some(id) = NSBundle::mainBundle().bundleIdentifier() else { return vec![] };
    let me = std::process::id() as i32;
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&id).iter().filter(|a| a.processIdentifier() != me).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // used by the AX monitor to see whether a grant exists for a fresh process
    if args.iter().any(|a| a == "--ax-check") { std::process::exit(if ffi::ax_trusted() { 0 } else { 1 }); }
    if args.iter().any(|a| a == "--dump") { // headless: list stored items (titles only)
        let s = store::Store::open(&store::default_path());
        for r in s.search("", false) { println!("{}\t{}\t{}\t{}\t{}", r.id, r.kind, r.app, r.pin.as_deref().unwrap_or("-"), r.title); }
        return;
    }
    let mtm = mtm();
    // Single instance: a second launch re-opens the running copy (→ settings) and exits. A relaunch waits for the old copy to quit first.
    if args.iter().any(|a| a == "--relaunch") { for _ in 0..50 { if others().is_empty() { break; } std::thread::sleep(std::time::Duration::from_millis(100)); } }
    if let Some(running) = others().into_iter().next() {
        if let Some(url) = running.bundleURL() { NSWorkspace::sharedWorkspace().openURL(&url); } // triggers applicationShouldHandleReopen in the running copy
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let d: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(mtm), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*d)));
    app.run();
}

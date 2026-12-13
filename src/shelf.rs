//! The shelf: a bottom-of-screen glass panel with a horizontal card row.
//! Built once at launch and never activates Pastry, so the app you were in stays frontmost: the shelf is key from the
//! first frame, and pasting needs no re-activation. Only the visible cards have views (recycled while scrolling);
//! show / hide, the selection ring, hover and tile motion all run on Core Animation.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, AllocAnyThread, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_quartz_core::*;

use crate::card::{self, CardView, RingView, Slot};
use crate::glass::{self, Banner, Pill};
use crate::store::Row;
use crate::suggest;
use crate::util::*;

pub const HEIGHT: f64 = 372.0;
pub const X0: f64 = 17.0;
pub const SIDE_W: f64 = 1.0 + 12.0 + 3.0 * card::STEP + 12.0; // divider, gap, 3 tiles, margin

// ---- AppKit subclasses ----
define_class!(
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryShelfPanel"]
    pub struct ShelfPanel;
    impl ShelfPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { true }
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, e: &NSEvent) -> bool {
            key_equivalent(e) || unsafe { msg_send![super(self), performKeyEquivalent: e] }
        }
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, e: &NSEvent) {
            if !intercept(e) { unsafe { let _: () = msg_send![super(self), sendEvent: e]; } }
        }
    }
);

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryStrip"]
    struct Strip;
    impl Strip {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }
    }
);

// Horizontal scroller that also scrolls with a vertical wheel / swipe.
define_class!(
    #[unsafe(super(NSScrollView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryHScroll"]
    struct HScroll;
    impl HScroll {
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, e: &NSEvent) {
            let (dx, dy) = (e.scrollingDeltaX(), e.scrollingDeltaY());
            if dy.abs() > dx.abs() {
                let k = if e.hasPreciseScrollingDeltas() { 1.0 } else { 24.0 };
                let clip = self.contentView();
                let mut o = clip.bounds().origin;
                let max = (self.documentView().map(|d| d.frame().size.width).unwrap_or(0.0) - clip.bounds().size.width).max(0.0);
                o.x = (o.x - dy * k).clamp(0.0, max);
                clip.setBoundsOrigin(o);
                self.reflectScrolledClipView(&clip);
            } else {
                unsafe { let _: () = msg_send![super(self), scrollWheel: e]; }
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastrySearchDelegate"]
    struct SearchDelegate;
    unsafe impl NSObjectProtocol for SearchDelegate {}
    unsafe impl NSControlTextEditingDelegate for SearchDelegate {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, _c: &NSControl, tv: &NSTextView, cmd: Sel) -> bool { crate::app().shelf.command(cmd, tv) }
        #[unsafe(method(controlTextDidChange:))]
        fn text_did_change(&self, _n: &NSNotification) { crate::app().shelf.search_changed() }
    }
    unsafe impl NSTextFieldDelegate for SearchDelegate {}
);

#[derive(Default)]
struct State {
    rows: Vec<Row>,
    sel: usize,
    pin_only: bool,
    picked: Vec<i64>,
    target: Option<Retained<NSRunningApplication>>,
    cards: HashMap<usize, Retained<CardView>>, // visible, by row index
    pool: Vec<Retained<CardView>>,
    sugg: Vec<Row>,
    sug_cards: Vec<Retained<CardView>>,
    ssel: usize,
    in_side: bool,
    hold_open: u32,
    closing: bool,
    prewarming: bool,
    /// Pastry activated itself from the shelf (editor, Quick Look): give focus back on close
    activated: bool,
    token: u64,
    watchers: Vec<Retained<AnyObject>>,
    observers: Vec<(Retained<NSNotificationCenter>, Retained<ProtocolObject<dyn NSObjectProtocol>>)>,
    holding_ax: bool,
    width: f64,
    t_show: f64,
}

pub struct Shelf {
    pub panel: Retained<ShelfPanel>,
    root: Retained<NSView>,
    body: Retained<NSView>,
    pub search: Retained<NSTextField>,
    seg: std::rc::Rc<Pill>,
    sparkle: Retained<NSButton>,
    hint: Retained<NSTextField>,
    banner: std::rc::Rc<Banner>,
    scroll: Retained<HScroll>,
    strip: Retained<Strip>,
    ring: Retained<RingView>,
    side: Retained<NSView>,
    side_ring: Retained<RingView>,
    divider: Retained<NSBox>,
    side_title: Retained<NSTextField>,
    fade: Retained<CAGradientLayer>,
    _del: Retained<SearchDelegate>,
    st: RefCell<State>,
    shown_once: Cell<bool>,
}

fn mask(m: &[NSAutoresizingMaskOptions]) -> NSAutoresizingMaskOptions { m.iter().fold(NSAutoresizingMaskOptions::empty(), |a, b| a | *b) }
use NSAutoresizingMaskOptions as M;

impl Shelf {
    pub fn new() -> Shelf {
        let m = mtm();
        let (w, h) = (1200.0, HEIGHT);
        let top = h - 14.0 - 34.0;
        let panel: Retained<ShelfPanel> = unsafe { msg_send![ShelfPanel::alloc(m), initWithContentRect: rect(0.0, 0.0, w, h), styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel, backing: NSBackingStoreType::Buffered, defer: false] };
        panel.setLevel(NSFloatingWindowLevel);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setHidesOnDeactivate(false);
        panel.setBecomesKeyOnlyIfNeeded(false);
        panel.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::IgnoresCycle);
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);

        let root = NSView::initWithFrame(NSView::alloc(m), rect(0.0, 0.0, w, h));
        root.setWantsLayer(true);
        // edge-to-edge frosted glass along the bottom of the screen (the tint keeps whatever is behind from reading through)
        let frost = dyn_color(white(0.55), black(0.45));
        let (glass, body) = glass::surface(rect(0.0, 0.0, w, h), 22.0, Some(&frost), Some(NSVisualEffectMaterial::HUDWindow));
        glass.setAutoresizingMask(mask(&[M::ViewWidthSizable, M::ViewHeightSizable]));
        root.addSubview(&glass);
        panel.setContentView(Some(&root));

        // search: glass capsule with a magnifier
        let (sbox, sin) = glass::surface(rect(22.0, top, 250.0, 34.0), 17.0, None, None);
        sbox.setAutoresizingMask(M::ViewMinYMargin);
        if let Some(img) = symbol("magnifyingglass", 13.0, w::medium(), Some(&NSColor::secondaryLabelColor())) {
            let mag = NSImageView::imageViewWithImage(&img, m); mag.setFrame(rect(12.0, 8.0, 18.0, 18.0)); sin.addSubview(&mag);
        }
        let search = NSTextField::initWithFrame(NSTextField::alloc(m), rect(36.0, 8.0, 204.0, 18.0));
        search.setPlaceholderString(Some(&ns("Search")));
        search.setBezeled(false); search.setBordered(false); search.setDrawsBackground(false); search.setFocusRingType(NSFocusRingType::None);
        search.setFont(Some(&font(14.0, w::regular())));
        if let Some(cell) = search.cell() { cell.setScrollable(true); cell.setUsesSingleLineMode(true); }
        let del: Retained<SearchDelegate> = unsafe { msg_send![SearchDelegate::alloc(m), init] };
        unsafe { search.setDelegate(Some(ProtocolObject::from_ref(&*del))) };
        sin.addSubview(&search);
        body.addSubview(&sbox);

        let seg = Pill::new(&[("Clipboard", "doc.on.clipboard"), ("Pinned", "pin.fill")], rect(288.0, top, 232.0, 34.0));
        seg.view.setAutoresizingMask(M::ViewMinYMargin);
        seg.on_change(|i| { let s = &crate::app().shelf; s.st.borrow_mut().pin_only = i == 1; s.reload(); });
        body.addSubview(&seg.view);

        let gear = glass::icon_button("gearshape", "Settings (⌘,)", || crate::app().open_settings());
        gear.setFrame(rect(w - 22.0 - 34.0, top, 34.0, 34.0)); gear.setAutoresizingMask(M::ViewMinXMargin | M::ViewMinYMargin);
        body.addSubview(&gear);
        let sparkle = glass::icon_button("sparkles", "Smart suggestions", || crate::app().shelf.toggle_suggestions());
        sparkle.setFrame(rect(w - 22.0 - 34.0 - 8.0 - 34.0, top, 34.0, 34.0)); sparkle.setAutoresizingMask(M::ViewMinXMargin | M::ViewMinYMargin);
        body.addSubview(&sparkle);
        let hint = label("↩ Paste   ⇧↩ Plain   ⌘-click Multi   ⌘P Pin   ⇥ Filter   ␣ Preview   ⇧→ Suggested   esc Close", 11.0, w::medium(), &NSColor::tertiaryLabelColor());
        hint.setAlignment(NSTextAlignment::Right);
        hint.setFrame(rect(w - 22.0 - 76.0 - 14.0 - 620.0, top + 9.0, 620.0, 16.0)); hint.setAutoresizingMask(M::ViewMinXMargin | M::ViewMinYMargin);
        body.addSubview(&hint);
        let banner = Banner::new();
        banner.view.setAutoresizingMask(M::ViewMinXMargin | M::ViewMinYMargin);
        body.addSubview(&banner.view);

        let scroll: Retained<HScroll> = unsafe { msg_send![HScroll::alloc(m), initWithFrame: rect(0.0, 6.0, w, h - 64.0)] };
        scroll.setDrawsBackground(false); scroll.setHasHorizontalScroller(true); scroll.setHasVerticalScroller(false); scroll.setAutohidesScrollers(true);
        scroll.setHorizontalScrollElasticity(NSScrollElasticity::Allowed); scroll.setVerticalScrollElasticity(NSScrollElasticity::None);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setWantsLayer(true);
        let strip: Retained<Strip> = unsafe { msg_send![Strip::alloc(m), initWithFrame: rect(0.0, 0.0, w, h - 64.0)] };
        strip.setWantsLayer(true);
        scroll.setDocumentView(Some(&strip));
        scroll.contentView().setPostsBoundsChangedNotifications(true);
        body.addSubview(&scroll);
        let ring = RingView::new(); ring.setHidden(true); strip.addSubview(&ring);

        let divider = NSBox::initWithFrame(NSBox::alloc(m), rect(0.0, 0.0, 1.0, 10.0));
        divider.setBoxType(NSBoxType::Separator);
        let side = NSView::initWithFrame(NSView::alloc(m), rect(0.0, 6.0, SIDE_W, h - 64.0));
        side.setWantsLayer(true);
        let side_title = label("", 12.0, w::semibold(), &NSColor::secondaryLabelColor());
        side_title.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        side.addSubview(&side_title);
        let side_ring = RingView::new(); side_ring.setHidden(true); side.addSubview(&side_ring);
        body.addSubview(&divider); body.addSubview(&side);
        let fade = CAGradientLayer::new();
        unsafe {
            let c = NSArray::from_retained_slice(&[Retained::cast_unchecked::<AnyObject>(NSColor::blackColor().CGColor()), Retained::cast_unchecked::<AnyObject>(NSColor::blackColor().CGColor()), Retained::cast_unchecked::<AnyObject>(NSColor::clearColor().CGColor())]);
            fade.setColors(Some(&c));
        }
        fade.setStartPoint(objc2_core_foundation::CGPoint::new(0.0, 0.5)); fade.setEndPoint(objc2_core_foundation::CGPoint::new(1.0, 0.5));

        let shelf = Shelf { panel, root, body, search, seg, sparkle, hint, banner, scroll, strip, ring, side, side_ring, divider, side_title, fade, _del: del,
                            st: RefCell::new(State::default()), shown_once: Cell::new(false) };
        shelf.sync_sparkle();
        shelf
    }

    /// Wire notifications that need `&'static self` (call once after the App is built).
    pub fn install(&'static self) {
        let nc = NSNotificationCenter::defaultCenter();
        keep(observe(&nc, unsafe { NSViewBoundsDidChangeNotification }, Some(&self.scroll.contentView()), move |_| self.layout_cards()));
        self.banner.on_layout(move || self.layout_banner());
        crate::visual::on_thumb(move |id| {
            let st = self.st.borrow();
            for c in st.cards.values().chain(st.sug_cards.iter()) { if c.id() == id { c.thumb_arrived(); } }
        });
    }

    pub fn is_visible(&self) -> bool { let st = self.st.borrow(); self.panel.isVisible() && !st.closing && !st.prewarming }
    pub fn toggle(&self, t0: f64) { if self.is_visible() { self.close() } else { self.show(t0) } }

    pub fn show(&self, t0: f64) {
        let front = NSWorkspace::sharedWorkspace().frontmostApplication();
        let me = std::process::id() as i32;
        let prewarmed = std::mem::replace(&mut self.st.borrow_mut().prewarming, false);
        if prewarmed { self.panel.setIgnoresMouseEvents(false); }
        {
            let mut st = self.st.borrow_mut();
            st.token += 1; st.closing = false; st.t_show = t0;
            if front.as_ref().is_some_and(|a| a.processIdentifier() != me) || st.target.is_none() { st.target = front; }
            st.pin_only = false; st.picked.clear(); st.in_side = false; st.activated = false;
        }
        if !self.st.borrow().holding_ax { self.st.borrow_mut().holding_ax = true; glass::ax::hold(); }
        let scr = self.screen();
        let (f, vf) = (scr.frame(), scr.visibleFrame());
        let end = rect(f.origin.x, vf.origin.y, f.size.width, HEIGHT);
        let was_visible = self.panel.isVisible() && !prewarmed;
        if !was_visible || self.panel.frame() != end { self.panel.setFrame_display(end, false); }
        self.search.setStringValue(&ns(""));
        self.seg.set_index(0);
        if (self.st.borrow().width - end.size.width).abs() > 0.5 { self.st.borrow_mut().width = end.size.width; self.layout_regions(end.size.width, false); }
        self.reload();
        self.refresh_suggestions();
        self.banner.update();
        let t1 = now();
        if prewarmed { self.panel.setAlphaValue(1.0); } // after the content is in place; the fade-in starts at 0 in this frame
        let passive = passive(); // debug: on screen, but never key (benchmarks while the Mac is in use)
        if passive { self.panel.orderFrontRegardless(); } else {
            self.panel.makeKeyAndOrderFront(None);
            self.panel.makeFirstResponder(Some(&self.search));
        }
        self.animate_in(was_visible);
        if !passive { self.arm_auto_close(); }
        let first = !self.shown_once.replace(true);
        if trace() { let f = self.panel.frame(); log(format!("TRACE shelf frame x={} y={} w={} h={} screen_h={}", f.origin.x, f.origin.y, f.size.width, f.size.height, scr.frame().size.height)); }
        later(0.0, move || log(format!("BENCH show sync={:.1}ms firstframe={:.1}ms{}", (t1 - t0) * 1000.0, (now() - t0) * 1000.0, if first { " (first)" } else { "" })));
    }
    /// Lay the shelf out and render it once, invisibly (alpha 0, click-through, never key), so the next open finds
    /// fonts, icons, the glass and every visible card already drawn: the first open after launch or after a new copy
    /// is as quick as any other.
    pub fn prewarm(&self) {
        if self.panel.isVisible() || crate::util::env("PASTRY_NO_PREWARM").is_some() { return; }
        let t0 = now();
        let me = std::process::id() as i32;
        let token = {
            let mut st = self.st.borrow_mut();
            st.token += 1; st.prewarming = true;
            if let Some(f) = NSWorkspace::sharedWorkspace().frontmostApplication() { if f.processIdentifier() != me { st.target = Some(f); } }
            st.pin_only = false; st.picked.clear(); st.in_side = false;
            st.token
        };
        let scr = self.screen();
        let (f, vf) = (scr.frame(), scr.visibleFrame());
        let end = rect(f.origin.x, vf.origin.y, f.size.width, HEIGHT);
        if self.panel.frame() != end { self.panel.setFrame_display(end, false); }
        if (self.st.borrow().width - end.size.width).abs() > 0.5 { self.st.borrow_mut().width = end.size.width; self.layout_regions(end.size.width, false); }
        self.search.setStringValue(&ns(""));
        self.seg.set_index(0);
        self.reload();
        self.refresh_suggestions();
        self.panel.setAlphaValue(0.0);
        self.panel.setIgnoresMouseEvents(true);
        self.panel.orderFrontRegardless();
        // long enough for thumbnails decoding in the background to land and be drawn too
        later(0.6, move || {
            let s = &crate::app().shelf;
            let live = { let st = s.st.borrow(); st.token == token && st.prewarming };
            if !live { return; }
            s.end_prewarm();
            if trace() { log(format!("TRACE prewarm {:.1}ms", (now() - t0) * 1000.0)); }
        });
    }
    fn end_prewarm(&self) {
        self.st.borrow_mut().prewarming = false;
        self.panel.orderOut(None);
        self.panel.setAlphaValue(1.0);
        self.panel.setIgnoresMouseEvents(false);
    }
    fn screen(&self) -> Retained<NSScreen> {
        // the screen with the mouse pointer: where the user is looking
        let p = NSEvent::mouseLocation();
        let screens = NSScreen::screens(mtm());
        screens.iter().find(|s| { let f = s.frame(); p.x >= f.origin.x && p.x <= f.origin.x + f.size.width && p.y >= f.origin.y && p.y <= f.origin.y + f.size.height })
            .or_else(|| NSScreen::mainScreen(mtm())).unwrap_or_else(|| screens.objectAtIndex(0))
    }

    fn animate_in(&self, was_visible: bool) {
        let Some(l) = self.root.layer() else { return };
        let pres = unsafe { l.presentationLayer() };
        let (from_y, from_o) = if was_visible {
            (pres.as_ref().and_then(|p| p.valueForKeyPath(&ns("transform.translation.y"))).and_then(|v| v.downcast::<NSNumber>().ok()).map(|n| n.as_f64()).unwrap_or(0.0),
             pres.as_ref().map(|p| p.opacity() as f64).unwrap_or(1.0))
        } else { (-26.0, 0.0) };
        l.removeAllAnimations();
        let t0 = self.st.borrow().t_show;
        CATransaction::begin();
        let block = block2::RcBlock::new(move || log(format!("BENCH show settled={:.0}ms", (now() - t0) * 1000.0)));
        unsafe { CATransaction::setCompletionBlock(Some(&block)) };
        let speed = 1.0 / slowmo() as f32;
        if !reduce_motion() {
            let sp = CASpringAnimation::animationWithKeyPath(Some(&ns("transform.translation.y")));
            unsafe { sp.setFromValue(Some(&NSNumber::new_f64(from_y))); sp.setToValue(Some(&NSNumber::new_f64(0.0))); }
            sp.setMass(1.0); sp.setStiffness(640.0); sp.setDamping(42.0); sp.setInitialVelocity(0.0);
            sp.setDuration(sp.settlingDuration()); sp.setSpeed(speed);
            l.addAnimation_forKey(&sp, Some(&ns("in.y")));
        }
        let fade = CABasicAnimation::animationWithKeyPath(Some(&ns("opacity")));
        unsafe { fade.setFromValue(Some(&NSNumber::new_f64(from_o))); fade.setToValue(Some(&NSNumber::new_f64(1.0))); }
        fade.setDuration(0.11); fade.setSpeed(speed);
        fade.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseOut })));
        l.addAnimation_forKey(&fade, Some(&ns("in.o")));
        CATransaction::commit();
    }

    // ---- auto-close: the panel never owns activation, so watch every way focus can leave it ----
    fn arm_auto_close(&self) {
        self.disarm();
        let clicks = NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;
        let global = block2::RcBlock::new(|_e: std::ptr::NonNull<NSEvent>| crate::app().shelf.dismiss("click outside"));
        let local = block2::RcBlock::new(|e: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
            let ev = unsafe { e.as_ref() };
            let s = &crate::app().shelf;
            if let Some(w) = ev.window(mtm()) { let pw: &NSWindow = &s.panel; if !std::ptr::eq(&*w, pw) { s.dismiss("click in another Pastry window") } }
            e.as_ptr()
        });
        let mut st = self.st.borrow_mut();
        if let Some(m) = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(clicks, &global) { st.watchers.push(m); }
        if let Some(m) = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(clicks, &local) } { st.watchers.push(m); }
        let ws = NSWorkspace::sharedWorkspace().notificationCenter();
        let me = std::process::id() as i32;
        let t = observe(&ws, unsafe { NSWorkspaceDidActivateApplicationNotification }, None, move |n| {
            let pid = n.userInfo().and_then(|u| u.objectForKey(unsafe { NSWorkspaceApplicationKey })).and_then(|a| a.downcast::<NSRunningApplication>().ok()).map(|a| a.processIdentifier());
            if pid != Some(me) { crate::app().shelf.dismiss("another app activated") }
        });
        st.observers.push((ws, t));
        let nc = NSNotificationCenter::defaultCenter();
        let t = observe(&nc, unsafe { NSWindowDidResignKeyNotification }, Some(&self.panel), |_| crate::app().shelf.dismiss("shelf lost key"));
        st.observers.push((nc, t));
    }
    fn disarm(&self) {
        let (w, o) = { let mut st = self.st.borrow_mut(); (std::mem::take(&mut st.watchers), std::mem::take(&mut st.observers)) };
        for m in w { unsafe { NSEvent::removeMonitor(&m) } }
        for (c, t) in o { unobserve(&c, &t) }
    }
    pub fn hold(&self, delta: i32) {
        let mut st = self.st.borrow_mut();
        st.hold_open = (st.hold_open as i32 + delta).max(0) as u32;
        if trace() { log(format!("TRACE hold_open={}", st.hold_open)); }
    }
    pub fn dismiss(&self, why: &str) {
        let Ok(st) = self.st.try_borrow() else { return };
        if !self.panel.isVisible() || st.closing || st.hold_open > 0 { return; }
        drop(st);
        log(format!("shelf closed: {why}"));
        self.close();
    }
    fn teardown(&self) {
        self.disarm();
        let held = std::mem::replace(&mut self.st.borrow_mut().holding_ax, false);
        if held { glass::ax::release(); }
    }
    /// Edit Text / Quick Look / Share activate Pastry; give focus back to the app the shelf was opened from.
    pub fn note_activated(&self) { self.st.borrow_mut().activated = true; }
    fn return_focus(&self) {
        if !std::mem::replace(&mut self.st.borrow_mut().activated, false) { return; }
        let me = std::process::id() as i32;
        let front = NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier());
        if front != Some(me) { return; }
        match self.target() {
            Some(t) if t.processIdentifier() != me && !t.isTerminated() => { t.activateWithOptions(NSApplicationActivationOptions::empty()); }
            _ => {} // opened over Settings / onboarding: stay there
        }
    }
    /// Animated close (esc, hotkey, click away).
    pub fn close(&self) {
        if self.st.borrow().prewarming { self.end_prewarm(); return; }
        self.teardown();
        if !self.panel.isVisible() || self.st.borrow().closing { return; }
        self.return_focus();
        let token = { let mut st = self.st.borrow_mut(); st.closing = true; st.token += 1; st.token };
        let Some(l) = self.root.layer() else { self.panel.orderOut(None); return };
        let pres = unsafe { l.presentationLayer() };
        let from_o = pres.as_ref().map(|p| p.opacity() as f64).unwrap_or(1.0);
        l.removeAllAnimations();
        CATransaction::begin();
        let block = block2::RcBlock::new(move || {
            let s = &crate::app().shelf;
            if s.st.borrow().token != token { return; }
            s.st.borrow_mut().closing = false;
            s.panel.orderOut(None);
            if let Some(l) = s.root.layer() { l.removeAllAnimations(); }
        });
        unsafe { CATransaction::setCompletionBlock(Some(&block)) };
        let speed = 1.0 / slowmo() as f32;
        let ease = CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseIn });
        let fade = CABasicAnimation::animationWithKeyPath(Some(&ns("opacity")));
        unsafe { fade.setFromValue(Some(&NSNumber::new_f64(from_o))); fade.setToValue(Some(&NSNumber::new_f64(0.0))); }
        let slide = CABasicAnimation::animationWithKeyPath(Some(&ns("transform.translation.y")));
        unsafe { slide.setToValue(Some(&NSNumber::new_f64(if reduce_motion() { 0.0 } else { -18.0 }))); }
        for a in [&*fade, &*slide] {
            a.setDuration(0.13); a.setSpeed(speed); a.setTimingFunction(Some(&ease));
            a.setRemovedOnCompletion(false); a.setFillMode(unsafe { kCAFillModeForwards });
        }
        l.addAnimation_forKey(&fade, Some(&ns("out.o")));
        l.addAnimation_forKey(&slide, Some(&ns("out.y")));
        CATransaction::commit();
    }
    /// Instant close (paste): focus must be back in the target app before ⌘V goes out.
    pub fn hide_now(&self) {
        self.teardown();
        { let mut st = self.st.borrow_mut(); st.token += 1; st.closing = false; }
        self.panel.orderOut(None);
        if let Some(l) = self.root.layer() { l.removeAllAnimations(); }
    }

    // ---- data ----
    pub fn reload(&self) {
        let q = self.search.stringValue().to_string();
        let pin_only = self.st.borrow().pin_only;
        let rows = crate::app().store.search(&q, pin_only);
        self.seg.set_index(if pin_only { 1 } else { 0 });
        self.st.borrow_mut().rows = rows;
        self.size_strip();
        self.layout_cards();
        self.select(0, false);
        self.prewarm_thumbs();
    }
    fn size_strip(&self) {
        let n = self.st.borrow().rows.len();
        let (sw, sh) = (self.scroll.frame().size.width, self.scroll.frame().size.height);
        self.strip.setFrameSize(NSSize::new(sw.max(2.0 * X0 + n as f64 * card::STEP), sh));
    }
    fn card_y(&self) -> f64 { ((self.scroll.frame().size.height - card::H) / 2.0).max(0.0) }
    fn card_frame(&self, i: usize) -> NSRect { rect(X0 + i as f64 * card::STEP, self.card_y(), card::W, card::H) }
    /// Ensure views exist for the visible cards only; recycle the rest. A card that still shows the same item keeps its
    /// view (it just moves), so a new copy shifting every index costs no redraws.
    pub fn layout_cards(&self) {
        let vis = self.scroll.contentView().bounds();
        let mut st = self.st.borrow_mut();
        let n = st.rows.len();
        let range = if n == 0 { 0..0 } else {
            let lo = (((vis.origin.x - X0) / card::STEP).floor() as isize - 1).max(0) as usize;
            let hi = ((((vis.origin.x + vis.size.width - X0) / card::STEP).ceil() as isize) + 1).clamp(0, n as isize - 1) as usize;
            lo.min(hi)..hi + 1
        };
        // every existing view, visible or pooled, by the item it last showed
        let mut by_id: HashMap<i64, Retained<CardView>> = HashMap::new();
        let mut spare: Vec<Retained<CardView>> = vec![];
        let st = &mut *st;
        let old: Vec<Retained<CardView>> = st.cards.drain().map(|(_, c)| c).chain(st.pool.drain(..)).collect();
        for c in old { let id = c.id(); if let Some(dup) = by_id.insert(id, c) { spare.push(dup); } }
        let mut placed: HashMap<usize, Retained<CardView>> = HashMap::new();
        for i in range.clone() { if let Some(c) = by_id.remove(&st.rows[i].id) { placed.insert(i, c); } }
        spare.extend(by_id.into_values());
        let picked = st.picked.clone();
        for i in range {
            let row = &st.rows[i];
            let pick = picked.iter().position(|p| *p == row.id).map(|k| k + 1);
            let c = match placed.remove(&i) {
                Some(c) => { c.configure(row, Slot::History(i), pick); c }
                None => match spare.pop() {
                    Some(c) => { c.configure(row, Slot::History(i), pick); c }
                    None => {
                        let c = CardView::new(row.clone(), Slot::History(i));
                        c.set_pick(pick);
                        self.strip.addSubview_positioned_relativeTo(&c, NSWindowOrderingMode::Below, Some(&self.ring));
                        c
                    }
                },
            };
            let frame = self.card_frame(i);
            if c.frame() != frame { c.setFrame(frame); }
            if c.isHidden() { c.setHidden(false); }
            st.cards.insert(i, c);
        }
        for c in spare { if !c.isHidden() { c.setHidden(true); } st.pool.push(c); }
    }
    /// Decode thumbnails for the first few image cards ahead of time.
    fn prewarm_thumbs(&self) {
        let st = self.st.borrow();
        for r in st.rows.iter().take(16) { crate::visual::request_thumb(r); }
    }
    pub fn search_changed(&self) { self.reload(); }

    /// History changed elsewhere (capture, edit, delete): re-run the query, keeping the selection where it was.
    pub fn refresh_after_change(&self) {
        if !self.panel.isVisible() { return; }
        let (i, j, side) = { let st = self.st.borrow(); (st.sel, st.ssel, st.in_side) };
        suggest::invalidate();
        self.reload();
        self.refresh_suggestions();
        if side && !self.st.borrow().sugg.is_empty() { self.select_side(j) } else { let n = self.st.borrow().rows.len(); self.select(i.min(n.saturating_sub(1)), false) }
    }

    // ---- selection ----
    pub fn select(&self, i: usize, animated: bool) {
        let n = self.st.borrow().rows.len();
        { let mut st = self.st.borrow_mut(); st.in_side = false; st.sel = if n == 0 { 0 } else { i.min(n - 1) }; }
        self.side_ring.setHidden(true);
        if n == 0 { self.ring.setHidden(true); return; }
        let f = self.card_frame(self.st.borrow().sel);
        self.ring.move_to(f, animated && self.ring_visible());
        self.ring.set_scale(self.hover_scale_at(Slot::History(self.st.borrow().sel)));
        self.scroll_to(f, animated);
    }
    fn ring_visible(&self) -> bool { !self.ring.isHidden() && self.panel.isVisible() }
    fn hover_scale_at(&self, slot: Slot) -> f64 {
        let st = self.st.borrow();
        let c = match slot { Slot::History(i) => st.cards.get(&i).cloned(), Slot::Side(i) => st.sug_cards.get(i).cloned(), Slot::Demo => None };
        c.map(|c| c.hover_scale()).unwrap_or(1.0)
    }
    pub fn select_side(&self, i: usize) {
        let n = self.st.borrow().sugg.len();
        if n == 0 { return; }
        { let mut st = self.st.borrow_mut(); st.in_side = true; st.ssel = i.min(n - 1); }
        self.ring.setHidden(true);
        let c = self.st.borrow().sug_cards.get(self.st.borrow().ssel).cloned();
        if let Some(c) = c { self.side_ring.move_to(c.frame(), !self.side_ring.isHidden()); self.side_ring.set_scale(c.hover_scale()); }
    }
    fn scroll_to(&self, f: NSRect, animated: bool) {
        let clip = self.scroll.contentView();
        let b = clip.bounds();
        let mut o = b.origin;
        let (l, r) = (f.origin.x - 14.0, f.origin.x + f.size.width + 14.0);
        if l < o.x { o.x = if f.origin.x <= X0 + 0.5 { 0.0 } else { l } } else if r > o.x + b.size.width { o.x = r - b.size.width }
        let max = (self.strip.frame().size.width - b.size.width).max(0.0);
        o.x = o.x.clamp(0.0, max);
        if (o.x - b.origin.x).abs() < 0.5 { return; }
        if animated && !reduce_motion() {
            let clip2 = clip.clone();
            let block = block2::RcBlock::new(move |ctx: std::ptr::NonNull<NSAnimationContext>| {
                let ctx = unsafe { ctx.as_ref() };
                ctx.setDuration(0.2 * slowmo());
                ctx.setTimingFunction(Some(&CAMediaTimingFunction::functionWithControlPoints(0.2, 0.9, 0.25, 1.0)));
                ctx.setAllowsImplicitAnimation(true);
                let a: Retained<NSClipView> = unsafe { msg_send![&*clip2, animator] };
                a.setBoundsOrigin(o);
            });
            NSAnimationContext::runAnimationGroup(&block);
        } else {
            clip.setBoundsOrigin(o);
        }
        self.scroll.reflectScrolledClipView(&clip);
    }
    fn sync_picks(&self) {
        let st = self.st.borrow();
        for c in st.cards.values() { c.set_pick(st.picked.iter().position(|p| *p == c.id()).map(|k| k + 1)); }
    }
    pub fn selected_row(&self) -> Option<Row> {
        let st = self.st.borrow();
        if st.in_side { st.sugg.get(st.ssel).cloned() } else { st.rows.get(st.sel).cloned() }
    }
    pub fn target(&self) -> Option<Retained<NSRunningApplication>> { self.st.borrow().target.clone() }

    /// Plain click selects (double-click pastes); ⌘-click toggles a card in the multi-selection; ⇧-click adds the range from the current card.
    fn click(&self, slot: Slot, clicks: isize, mods: NSEventModifierFlags) {
        match slot {
            Slot::Side(i) => { self.select_side(i); if clicks >= 2 { self.choose(false) } }
            Slot::History(i) => {
                let cmd = mods.contains(NSEventModifierFlags::Command);
                let shift = mods.contains(NSEventModifierFlags::Shift);
                if cmd || shift {
                    {
                        let mut st = self.st.borrow_mut();
                        if i >= st.rows.len() { return; }
                        let from = if st.in_side { i } else { st.sel };
                        if cmd {
                            if st.picked.is_empty() && !st.in_side && st.sel != i && st.sel < st.rows.len() { let id = st.rows[st.sel].id; st.picked.push(id); } // the card you started on counts as #1
                            let id = st.rows[i].id;
                            if let Some(k) = st.picked.iter().position(|p| *p == id) { st.picked.remove(k); } else { st.picked.push(id); }
                        } else {
                            if st.picked.is_empty() && from < st.rows.len() { let id = st.rows[from].id; st.picked.push(id); }
                            let range: Vec<usize> = if from < i { (from..=i).collect() } else { (i..=from).rev().collect() };
                            for j in range { let id = st.rows[j].id; if !st.picked.contains(&id) { st.picked.push(id); } }
                        }
                    }
                    self.sync_picks();
                    self.select(i, true);
                } else {
                    if !self.st.borrow().picked.is_empty() { self.st.borrow_mut().picked.clear(); self.sync_picks(); }
                    self.select(i, true);
                    if clicks >= 2 { self.choose(false) }
                }
            }
            Slot::Demo => {}
        }
    }

    // ---- keyboard: AppKit's own key bindings arrive as selectors, so key repeat, IME and custom bindings all behave natively ----
    fn command(&self, cmd: Sel, tv: &NSTextView) -> bool {
        let name = cmd.name().to_str().unwrap_or("");
        let text_len = self.search.stringValue().length();
        let empty = text_len == 0;
        let r = NSText::selectedRange(tv);
        let caret_end = r.length == 0 && r.location == text_len;
        let caret_start = r.length == 0 && r.location == 0;
        let (in_side, sel, ssel, n, nsug) = { let st = self.st.borrow(); (st.in_side, st.sel, st.ssel, st.rows.len(), st.sugg.len()) };
        let shift = NSApplication::sharedApplication(mtm()).currentEvent().is_some_and(|e| e.modifierFlags().contains(NSEventModifierFlags::Shift));
        let page = ((self.scroll.contentView().bounds().size.width / card::STEP).floor() as usize).max(1);
        match name {
            "insertNewline:" | "insertNewlineIgnoringFieldEditor:" | "insertLineBreak:" => { self.choose(shift); true }
            "cancelOperation:" => {
                if self.st.borrow().picked.is_empty() { self.close() } else { self.st.borrow_mut().picked.clear(); self.sync_picks(); }
                true
            }
            "insertTab:" | "insertBacktab:" => { let p = !self.st.borrow().pin_only; self.st.borrow_mut().pin_only = p; self.reload(); true }
            // ⇧→ / ⌘→: first suggestion tile, unless the caret is mid-text
            "moveRightAndModifySelection:" | "moveToEndOfLine:" | "moveToRightEndOfLine:" | "moveToEndOfLineAndModifySelection:" => {
                if !(empty || caret_end) { return false; }
                if name != "moveRightAndModifySelection:" && !crate::prefs::smart_suggestions() { self.toggle_suggestions(); }
                if self.st.borrow().sugg.is_empty() { return false; }
                self.select_side(0); true
            }
            "moveLeftAndModifySelection:" | "moveToBeginningOfLine:" | "moveToLeftEndOfLine:" | "moveToBeginningOfLineAndModifySelection:" if in_side => { self.select(sel, true); true }
            "moveRight:" | "moveDown:" if name == "moveDown:" || empty || caret_end => {
                if in_side { self.select_side(ssel + 1) } else if sel + 1 >= n && nsug > 0 { self.select_side(0) } else { self.select(sel + 1, true) }
                true
            }
            "moveLeft:" | "moveUp:" if name == "moveUp:" || empty || caret_start => {
                if in_side { if ssel == 0 { self.select(sel, true) } else { self.select_side(ssel - 1) } } else { self.select(sel.saturating_sub(1), true) }
                true
            }
            "moveToBeginningOfDocument:" | "scrollToBeginningOfDocument:" => { self.select(0, true); true }
            "moveToEndOfDocument:" | "scrollToEndOfDocument:" => { self.select(n.saturating_sub(1), true); true }
            "scrollPageDown:" | "pageDown:" => { self.select(sel + page, true); true }
            "scrollPageUp:" | "pageUp:" => { self.select(sel.saturating_sub(page), true); true }
            // holding ⌫ to clear a query must not run on into deleting history: only a fresh press deletes
            "deleteBackward:" | "deleteForward:" if empty => {
                let repeat = NSApplication::sharedApplication(mtm()).currentEvent().is_some_and(|e| e.r#type() == NSEventType::KeyDown && e.isARepeat());
                if !repeat { if let Some(r) = self.selected_row() { crate::menu::delete_item(r.id) } }
                true
            }
            _ => false,
        }
    }
    fn editor_has_selection(&self) -> bool {
        unsafe { self.panel.fieldEditor_forObject(false, Some(&self.search)) }.is_some_and(|fe| NSText::selectedRange(&fe).length > 0)
    }
    fn choose(&self, invert_plain: bool) {
        let plain = crate::prefs::plain_paste() != invert_plain;
        let (picked, in_side) = { let st = self.st.borrow(); (st.picked.clone(), st.in_side) };
        if !in_side && !picked.is_empty() { self.paste(picked, plain); return; }
        if let Some(r) = self.selected_row() { self.paste(vec![r.id], plain) }
    }
    pub fn paste(&self, ids: Vec<i64>, plain: bool) {
        // NSEvent timestamps share CACurrentMediaTime's clock (seconds since boot): time from the actual key press / click
        let t0 = NSApplication::sharedApplication(mtm()).currentEvent().map(|e| e.timestamp()).filter(|t| *t > 0.0 && *t <= now()).unwrap_or_else(now);
        let store = &crate::app().store;
        if trace() { log(format!("TRACE paste ids={ids:?} plain={plain}")); }
        let items: Vec<_> = ids.iter().map(|id| store.flavors(*id)).filter(|f| !f.is_empty()).collect();
        let target = self.target();
        self.st.borrow_mut().picked.clear();
        self.hide_now();
        crate::clipboard::paste_many(items, target, plain, t0);
    }

    // ---- suggestions: the right-most 3 tiles behind a divider; ignored by search / pin filter ----
    fn sync_sparkle(&self) {
        let on = crate::prefs::smart_suggestions();
        let (white_, accent) = (NSColor::whiteColor(), NSColor::controlAccentColor());
        self.sparkle.setImage(symbol("sparkles", 14.0, w::medium(), if on { Some(&*white_) } else { None }).as_deref());
        self.sparkle.setBezelColor(if on { Some(&*accent) } else { None });
        self.sparkle.setToolTip(Some(&ns(if on { "Smart suggestions on" } else { "Smart suggestions off" })));
    }
    pub fn toggle_suggestions(&self) {
        crate::prefs::set_smart_suggestions(!crate::prefs::smart_suggestions());
        self.sync_suggestions_pref(true);
    }
    /// The preference changed (here or in Settings).
    pub fn sync_suggestions_pref(&self, animated: bool) {
        self.sync_sparkle();
        let on = crate::prefs::smart_suggestions();
        if on { self.refresh_suggestions(); }
        let w = self.st.borrow().width.max(self.panel.frame().size.width);
        self.layout_regions(w, animated && self.panel.isVisible());
        if !on { suggest::cancel(); }
    }
    /// History fills the left; the 3 suggestion tiles (when enabled) sit in a fixed region on the right behind a divider.
    fn layout_regions(&self, w: f64, animated: bool) {
        let on = crate::prefs::smart_suggestions();
        let h = HEIGHT - 64.0;
        let sx = w - SIDE_W;
        let scroll_f = rect(0.0, 6.0, if on { sx - 16.0 } else { w }, h);
        self.side.setFrame(rect(sx, 6.0, SIDE_W, h));
        self.divider.setFrame(rect(sx, 22.0, 1.0, h - 32.0));
        self.side_title.setFrame(rect(17.0, h - 20.0, SIDE_W - 30.0, 16.0));
        let set_fade = |width: f64| {
            CATransaction::begin(); CATransaction::setDisableActions(true);
            self.fade.setFrame(objc2_core_foundation::CGRect::new(objc2_core_foundation::CGPoint::new(0.0, 0.0), objc2_core_foundation::CGSize::new(width, h)));
            let f = ((width - 32.0) / width.max(1.0)).max(0.0);
            self.fade.setLocations(Some(&NSArray::from_retained_slice(&[NSNumber::new_f64(0.0), NSNumber::new_f64(f), NSNumber::new_f64(1.0)])));
            CATransaction::commit();
        };
        let cards: Vec<Retained<CardView>> = self.st.borrow().sug_cards.clone();
        if on { self.side.setHidden(false); self.divider.setHidden(false); }
        if !animated {
            self.scroll.setFrame(scroll_f);
            self.side.setHidden(!on); self.divider.setHidden(!on);
            if on { set_fade(scroll_f.size.width); if let Some(l) = self.scroll.layer() { unsafe { l.setMask(Some(&self.fade)) }; } } else if let Some(l) = self.scroll.layer() { unsafe { l.setMask(None) }; }
            self.size_strip(); self.layout_cards();
            return;
        }
        if on { set_fade(self.scroll.frame().size.width); if let Some(l) = self.scroll.layer() { unsafe { l.setMask(Some(&self.fade)) }; } }
        for (i, c) in cards.iter().enumerate() { c.animate(on, if reduce_motion() { 0.0 } else { i as f64 * 0.045 }); }
        let fade = self.divider.clone(); let title = self.side_title.clone();
        let scroll = self.scroll.clone();
        let block = block2::RcBlock::new(move |ctx: std::ptr::NonNull<NSAnimationContext>| {
            let ctx = unsafe { ctx.as_ref() };
            ctx.setDuration(0.3 * slowmo());
            ctx.setTimingFunction(Some(&CAMediaTimingFunction::functionWithControlPoints(0.22, 1.0, 0.3, 1.0)));
            ctx.setAllowsImplicitAnimation(true);
            let sa: Retained<NSScrollView> = unsafe { msg_send![&*scroll, animator] };
            sa.setFrame(scroll_f);
            let da: Retained<NSView> = unsafe { msg_send![&*fade, animator] }; da.setAlphaValue(if on { 1.0 } else { 0.0 });
            let ta: Retained<NSView> = unsafe { msg_send![&*title, animator] }; ta.setAlphaValue(if on { 1.0 } else { 0.0 });
        });
        let done = block2::RcBlock::new(move || {
            let s = &crate::app().shelf;
            if !on { s.side.setHidden(true); s.divider.setHidden(true); if let Some(l) = s.scroll.layer() { unsafe { l.setMask(None) }; } }
            else { set_fade_static(s, s.scroll.frame().size.width); }
            s.size_strip(); s.layout_cards();
        });
        NSAnimationContext::runAnimationGroup_completionHandler(&block, Some(&done));
        if on { set_fade(scroll_f.size.width); }
    }
    pub fn refresh_suggestions(&self) {
        if !crate::prefs::smart_suggestions() {
            suggest::cancel();
            let cards = std::mem::take(&mut self.st.borrow_mut().sug_cards);
            for c in cards { c.removeFromSuperview(); }
            self.st.borrow_mut().sugg.clear();
            return;
        }
        let unfiltered = self.search.stringValue().length() == 0 && !self.st.borrow().pin_only;
        let (target, rows) = {
            let st = self.st.borrow();
            // suggestions ignore the search and pin filter; reuse the shelf's rows when they're the unfiltered list
            (st.target.clone(), if unfiltered { st.rows.iter().take(40).cloned().collect() } else { crate::app().store.search("", false) })
        };
        let name = target.as_ref().and_then(|a| a.localizedName()).map(|s| s.to_string()).unwrap_or_else(|| "this app".into());
        let (picks, src) = suggest::pick(target.as_deref(), &rows);
        self.show_suggestions(picks, src, &name);
    }
    fn show_suggestions(&self, picks: Vec<Row>, src: suggest::Source, app_name: &str) {
        let same = { let st = self.st.borrow(); st.sugg.iter().map(|r| r.id).eq(picks.iter().map(|r| r.id)) && st.sug_cards.len() == picks.len() };
        let y = ((self.side.frame().size.height - card::H) / 2.0).max(0.0);
        if !same {
            let old = std::mem::take(&mut self.st.borrow_mut().sug_cards);
            let mut cards = vec![];
            for (i, r) in picks.iter().enumerate() {
                let c = old.get(i).cloned().unwrap_or_else(|| { let c = CardView::new(r.clone(), Slot::Side(i)); self.side.addSubview_positioned_relativeTo(&c, NSWindowOrderingMode::Below, Some(&self.side_ring)); c });
                c.configure(r, Slot::Side(i), None);
                c.setFrame(rect(12.0 + i as f64 * card::STEP, y, card::W, card::H));
                cards.push(c);
            }
            for c in old.iter().skip(picks.len()) { c.removeFromSuperview(); }
            let mut st = self.st.borrow_mut();
            st.sug_cards = cards; st.sugg = picks;
        }
        let title = NSMutableAttributedString::new();
        if let Some(img) = symbol("sparkles", 11.0, w::semibold(), Some(&NSColor::controlAccentColor())) {
            let att = NSTextAttachment::new(); att.setImage(Some(&img));
            att.setBounds(rect(0.0, -2.0, img.size().width, img.size().height));
            title.appendAttributedString(&NSAttributedString::attributedStringWithAttachment(&att));
            title.appendAttributedString(&NSAttributedString::from_nsstring(&ns(" ")));
        }
        let a1 = attrs(&font(12.0, w::semibold()), &NSColor::secondaryLabelColor(), NSTextAlignment::Left, NSLineBreakMode::ByTruncatingTail);
        let a2 = attrs(&font(11.0, w::regular()), &NSColor::tertiaryLabelColor(), NSTextAlignment::Left, NSLineBreakMode::ByTruncatingTail);
        unsafe {
            title.appendAttributedString(&NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &ns(&format!("Suggested for {app_name}")), Some(&a1)));
            title.appendAttributedString(&NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &ns(&format!("   {}", src.label())), Some(&a2)));
        }
        self.side_title.setAttributedStringValue(&title);
        let (in_side, n) = { let st = self.st.borrow(); (st.in_side, st.sugg.len()) };
        if in_side { if n == 0 { let s = self.st.borrow().sel; self.select(s, false) } else { let j = self.st.borrow().ssel.min(n - 1); self.select_side(j) } }
    }
    /// The on-device model turned out to be available (checked once per launch): refine what's showing.
    pub fn model_ready(&self) { if self.is_visible() && crate::prefs::smart_suggestions() { self.refresh_suggestions(); } }
    /// A late, better pick for the app the shelf was opened in.
    pub fn suggestions_refined(&self, bundle: &str) {
        if !self.is_visible() { return; }
        let t = self.target();
        if t.as_ref().and_then(|a| a.bundleIdentifier()).map(|s| s.to_string()).as_deref() != Some(bundle) { return; }
        // only swap while the user is not looking at the tiles
        if self.st.borrow().in_side { return; }
        if let Some(l) = self.side.layer() { let tr = CATransition::animation(); tr.setDuration(0.2); l.addAnimation_forKey(&tr, Some(&ns("swap"))); }
        self.refresh_suggestions();
    }

    fn layout_banner(&self) {
        let w = self.body.bounds().size.width;
        let bf = self.banner.view.frame();
        self.banner.view.setFrameOrigin(NSPoint::new(w - 22.0 - 76.0 - 14.0 - bf.size.width, HEIGHT - 14.0 - 34.0));
        self.hint.setHidden(!self.banner.view.isHidden());
    }

    pub fn card_for_selected(&self) -> Option<Retained<CardView>> {
        let st = self.st.borrow();
        if st.in_side { st.sug_cards.get(st.ssel).cloned() } else { st.cards.get(&st.sel).cloned() }
    }
    pub fn first_card(&self) -> Option<Retained<CardView>> { self.st.borrow().cards.get(&0).cloned() }
    pub fn select_card(&self, c: &CardView) { match c.slot() { Slot::Side(i) => self.select_side(i), Slot::History(i) => self.select(i, true), Slot::Demo => {} } }
    pub fn refocus(&self) { self.panel.makeKeyAndOrderFront(None); self.panel.makeFirstResponder(Some(&self.search)); }
}

fn set_fade_static(s: &Shelf, width: f64) {
    let h = HEIGHT - 64.0;
    CATransaction::begin(); CATransaction::setDisableActions(true);
    s.fade.setFrame(objc2_core_foundation::CGRect::new(objc2_core_foundation::CGPoint::new(0.0, 0.0), objc2_core_foundation::CGSize::new(width, h)));
    let f = ((width - 32.0) / width.max(1.0)).max(0.0);
    s.fade.setLocations(Some(&NSArray::from_retained_slice(&[NSNumber::new_f64(0.0), NSNumber::new_f64(f), NSNumber::new_f64(1.0)])));
    CATransaction::commit();
}

// ---- entry points from the AppKit subclasses ----
pub fn card_click(c: &CardView, clicks: isize, mods: NSEventModifierFlags) { crate::app().shelf.click(c.slot(), clicks, mods) }
pub fn card_hovered(c: &CardView, scale: f64) {
    let s = &crate::app().shelf;
    let Ok(st) = s.st.try_borrow() else { return };
    let selected = match c.slot() { Slot::History(i) => !st.in_side && st.sel == i, Slot::Side(i) => st.in_side && st.ssel == i, Slot::Demo => false };
    let in_side = st.in_side;
    drop(st);
    if selected { if in_side { s.side_ring.set_scale(scale) } else { s.ring.set_scale(scale) } }
}

/// ⌘-shortcuts while the shelf is key (before the main menu sees them).
fn key_equivalent(e: &NSEvent) -> bool {
    let s = &crate::app().shelf;
    let f = e.modifierFlags();
    if !f.contains(NSEventModifierFlags::Command) || e.r#type() != NSEventType::KeyDown { return false; }
    let k = e.charactersIgnoringModifiers().map(|s| s.to_string().to_lowercase()).unwrap_or_default();
    let others = f.intersects(NSEventModifierFlags::Control | NSEventModifierFlags::Option);
    if others { return false; }
    match k.as_str() {
        "p" => { if let Some(r) = s.selected_row() { crate::menu::toggle_pin(r.id) } true }
        "," => { crate::app().open_settings(); true }
        "o" => { if let Some(r) = s.selected_row() { crate::menu::open_item(&r) } true }
        "c" if !s.editor_has_selection() => {
            if let Some(r) = s.selected_row() { crate::clipboard::copy(&crate::app().store.flavors(r.id)); s.close(); }
            true
        }
        "\u{7f}" | "\u{8}" => { if let Some(r) = s.selected_row() { crate::menu::delete_item(r.id) } true } // ⌘⌫
        "y" => { if let Some(c) = s.card_for_selected() { crate::menu::quick_look(&c) } true }
        _ => {
            if let Ok(n) = k.parse::<usize>() {
                let rows = s.st.borrow().rows.len();
                if (1..=9.min(rows)).contains(&n) { s.select(n - 1, false); s.choose(f.contains(NSEventModifierFlags::Shift)); return true; }
            }
            false
        }
    }
}
/// Space with an empty search previews the selected image / file (Finder-style).
fn intercept(e: &NSEvent) -> bool {
    if e.r#type() != NSEventType::KeyDown || e.keyCode() != 49 { return false; }
    if e.modifierFlags().intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control | NSEventModifierFlags::Option | NSEventModifierFlags::Shift) { return false; }
    let s = &crate::app().shelf;
    if s.search.stringValue().length() > 0 { return false; }
    let Some(r) = s.selected_row() else { return false };
    if r.kind != "image" && r.kind != "file" && r.kind != "link" && r.kind != "text" { return false; }
    if let Some(c) = s.card_for_selected() { crate::menu::quick_look(&c) }
    true
}

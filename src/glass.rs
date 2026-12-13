//! Shared look: Liquid Glass (macOS 26+) with a material fallback, glass buttons, the sliding pill segmented control,
//! and the Accessibility banner + live trust monitor.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_quartz_core::*;

use crate::util::*;

pub fn native() -> bool {
    thread_local! { static N: bool = AnyClass::get(c"NSGlassEffectView").is_some() && env("PASTRY_NO_GLASS").is_none(); }
    N.with(|n| *n)
}

// ---- Tile: flat rounded fill + hairline that follows light/dark ----
pub struct TileIvars { pub radius: Cell<f64>, pub fill: RefCell<Retained<NSColor>>, pub border: RefCell<Option<Retained<NSColor>>>, pub lifted: bool }
define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryTile"]
    #[ivars = TileIvars]
    pub struct Tile;
    impl Tile {
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool { true }
        #[unsafe(method(updateLayer))]
        fn update_layer(&self) { self.apply() }
    }
);
impl Tile {
    pub fn new(radius: f64, fill: Retained<NSColor>, border: Option<Retained<NSColor>>, lifted: bool) -> Retained<Self> {
        let this = Self::alloc(mtm()).set_ivars(TileIvars { radius: Cell::new(radius), fill: RefCell::new(fill), border: RefCell::new(border), lifted });
        let v: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        v.setWantsLayer(true);
        v
    }
    fn apply(&self) {
        let Some(l) = self.layer() else { return };
        let iv = self.ivars();
        l.setBackgroundColor(Some(&cg_for(self, &iv.fill.borrow())));
        match iv.border.borrow().as_ref() {
            Some(b) => { l.setBorderColor(Some(&cg_for(self, b))); l.setBorderWidth(0.5); }
            None => l.setBorderWidth(0.0),
        }
        l.setCornerRadius(iv.radius.get());
        unsafe { l.setCornerCurve(kCACornerCurveContinuous) };
        if iv.lifted {
            l.setShadowOpacity(0.22); l.setShadowRadius(4.0);
            l.setShadowOffset(objc2_core_foundation::CGSize::new(0.0, -1.5));
            l.setShadowColor(Some(&NSColor::blackColor().CGColor()));
        }
    }
    pub fn set_radius(&self, r: f64) { self.ivars().radius.set(r); self.setNeedsDisplay(true); self.apply(); }
}

/// A glass surface (NSGlassEffectView on macOS 26+, a blurred material or flat translucent tile before that) with a plain content view inside.
pub fn surface(frame: NSRect, radius: f64, tint: Option<&NSColor>, material: Option<NSVisualEffectMaterial>) -> (Retained<NSView>, Retained<NSView>) {
    let m = mtm();
    let content = NSView::initWithFrame(NSView::alloc(m), rect(0.0, 0.0, frame.size.width, frame.size.height));
    content.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    if native() {
        let g = NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(m), frame);
        g.setCornerRadius(radius);
        if let Some(t) = tint { g.setTintColor(Some(t)); }
        g.setContentView(Some(&content));
        return (Retained::into_super(g), content);
    }
    let v: Retained<NSView> = if let Some(mat) = material {
        let fx = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(m), frame);
        fx.setMaterial(mat); fx.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow); fx.setState(NSVisualEffectState::Active);
        fx.setWantsLayer(true);
        if let Some(l) = fx.layer() {
            l.setCornerRadius(radius); unsafe { l.setCornerCurve(kCACornerCurveContinuous) }; l.setMasksToBounds(true);
            l.setBorderWidth(0.5); l.setBorderColor(Some(&white(0.28).CGColor()));
        }
        if let Some(t) = tint {
            let wash = Tile::new(radius, t.retain(), None, false);
            wash.setFrame(rect(0.0, 0.0, frame.size.width, frame.size.height));
            wash.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
            fx.addSubview(&wash);
        }
        Retained::into_super(fx)
    } else {
        let t = Tile::new(radius, tint.map(|t| t.retain()).unwrap_or_else(|| dyn_color(black(0.06), white(0.12))), Some(dyn_color(black(0.08), white(0.16))), false);
        t.setFrame(frame);
        Retained::into_super(t)
    };
    v.addSubview(&content);
    (v, content)
}

pub fn style(b: &NSButton, prominent: bool, circle: bool) {
    if native() {
        b.setBezelStyle(NSBezelStyle::Glass);
        b.setBorderShape(if circle { NSControlBorderShape::Circle } else { NSControlBorderShape::Capsule });
    } else {
        b.setBezelStyle(if circle { NSBezelStyle::Circular } else { NSBezelStyle::Push });
    }
    if prominent { b.setBezelColor(Some(&NSColor::controlAccentColor())); }
    b.setFont(Some(&font(12.0, w::medium())));
}
/// Capsule glass push button.
pub fn button(title: &str, prominent: bool, f: impl Fn() + 'static) -> Retained<NSButton> {
    let b = unsafe { NSButton::buttonWithTitle_target_action(&ns(title), None, None, mtm()) };
    style(&b, prominent, false);
    button_action(&b, f);
    b
}
/// Circular glass icon button.
pub fn icon_button(symbol_name: &str, tip: &str, f: impl Fn() + 'static) -> Retained<NSButton> {
    let img = symbol(symbol_name, 14.0, w::medium(), None).unwrap_or_else(NSImage::new);
    let b = unsafe { NSButton::buttonWithImage_target_action(&img, None, None, mtm()) };
    style(&b, false, true);
    b.setImagePosition(NSCellImagePosition::ImageOnly);
    b.setToolTip(Some(&ns(tip)));
    button_action(&b, f);
    b
}

/// Spring-move a layer from its current on-screen position to where its model is now.
pub fn spring_from(l: &CALayer, key: &str, from: &objc2::runtime::AnyObject, stiffness: f64, damping: f64) {
    let a = CASpringAnimation::animationWithKeyPath(Some(&ns(key)));
    unsafe { a.setFromValue(Some(from)); }
    a.setMass(1.0); a.setStiffness(stiffness); a.setDamping(damping);
    a.setDuration(a.settlingDuration());
    a.setSpeed(1.0 / slowmo() as f32);
    l.addAnimation_forKey(&a, Some(&ns(key)));
}
pub fn point_value(p: objc2_core_foundation::CGPoint) -> Retained<NSValue> { unsafe { NSValue::valueWithPoint(p) } }

// ---- Pill segmented control ----
pub struct PillIvars { items: Vec<(String, String)>, index: Rc<Cell<usize>>, on_click: RefCell<Option<Box<dyn Fn(usize)>>> }
define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryPillLabels"]
    #[ivars = PillIvars]
    struct PillLabels;
    impl PillLabels {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _r: NSRect) {
            let iv = self.ivars(); let b = self.bounds(); let n = iv.items.len().max(1); let w = b.size.width / n as f64;
            for (i, (title, sym)) in iv.items.iter().enumerate() {
                let col = if i == iv.index.get() { NSColor::labelColor() } else { NSColor::secondaryLabelColor() };
                let f = font(13.0, w::medium());
                let tw = text_width(title, &f);
                let img = symbol(sym, 12.0, w::semibold(), Some(&col));
                let iw = img.as_ref().map(|i| i.size().width + 6.0).unwrap_or(0.0);
                let mut x = i as f64 * w + (w - iw - tw) / 2.0;
                if let Some(img) = img { let s = img.size(); draw_image(&img, rect(x, (b.size.height - s.height) / 2.0, s.width, s.height), 1.0); x += iw; }
                draw_text(title, rect(x, (b.size.height - 17.0) / 2.0, tw + 2.0, 18.0), &f, &col, NSTextAlignment::Left);
            }
        }
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool { true }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            let n = self.ivars().items.len();
            let i = ((p.x / (self.bounds().size.width / n as f64)) as usize).min(n - 1);
            if let Some(f) = self.ivars().on_click.borrow().as_ref() { f(i) }
        }
    }
);

pub struct Pill { pub view: Retained<NSView>, labels: Retained<PillLabels>, thumb: Retained<Tile>, index: Rc<Cell<usize>> }
impl Pill {
    pub fn new(items: &[(&str, &str)], frame: NSRect) -> Rc<Pill> {
        let m = mtm();
        let (g, c) = surface(rect(0.0, 0.0, frame.size.width, frame.size.height), frame.size.height / 2.0, None, None);
        let view = NSView::initWithFrame(NSView::alloc(m), frame);
        view.addSubview(&g);
        let index = Rc::new(Cell::new(0));
        let thumb = Tile::new(14.0, dyn_color(white(0.92), white(0.2)), Some(dyn_color(black(0.06), white(0.2))), true);
        c.addSubview(&thumb);
        let labels = PillLabels::alloc(m).set_ivars(PillIvars { items: items.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), index: index.clone(), on_click: RefCell::new(None) });
        let labels: Retained<PillLabels> = unsafe { msg_send![super(labels), initWithFrame: rect(0.0, 0.0, frame.size.width, frame.size.height)] };
        c.addSubview(&labels);
        let p = Rc::new(Pill { view, labels, thumb, index });
        p.move_thumb(false);
        p
    }
    pub fn on_change(self: &Rc<Self>, f: impl Fn(usize) + 'static) {
        let me = Rc::downgrade(self);
        *self.labels.ivars().on_click.borrow_mut() = Some(Box::new(move |i| {
            if let Some(p) = me.upgrade() { if i != p.index.get() { p.set_index(i); f(i); } }
        }));
    }
    pub fn set_index(&self, i: usize) {
        if i == self.index.get() { return; }
        self.index.set(i);
        self.labels.setNeedsDisplay(true);
        self.move_thumb(true);
    }
    fn move_thumb(&self, animated: bool) {
        let b = self.view.frame().size; let n = self.labels.ivars().items.len() as f64; let w = b.width / n;
        let f = rect(self.index.get() as f64 * w + 3.0, 3.0, w - 6.0, b.height - 6.0);
        let Some(l) = self.thumb.layer() else { self.thumb.setFrame(f); return };
        let from = unsafe { l.presentationLayer() }.map(|p| p.position()).unwrap_or(l.position());
        l.removeAnimationForKey(&ns("position"));
        self.thumb.setFrame(f);
        self.thumb.set_radius(f.size.height / 2.0);
        if animated && !reduce_motion() { spring_from(&l, "position", &point_value(from), 380.0, 30.0); }
    }
}

// ---- Accessibility trust ----
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ax { Trusted, Missing, Stale }
struct AxState { state: Cell<Ax>, holds: Cell<u32>, timer: RefCell<Option<Retained<NSTimer>>>, checking: Cell<bool>, subs: RefCell<Vec<(u64, Rc<dyn Fn()>)>>, next: Cell<u64> }
thread_local! {
    static AX: AxState = AxState { state: Cell::new(if crate::ffi::ax_trusted() { Ax::Trusted } else { Ax::Missing }), holds: Cell::new(0), timer: RefCell::new(None),
                                   checking: Cell::new(false), subs: RefCell::new(vec![]), next: Cell::new(1) };
}
/// Tracks Accessibility trust live. A process started before the grant keeps AXIsProcessTrusted()==false until relaunch, so while
/// untrusted we ask a fresh copy of this binary (`--ax-check`) whether the grant exists now; yes means "granted, relaunch needed".
pub mod ax {
    use super::*;
    pub fn state() -> Ax { AX.with(|a| a.state.get()) }
    pub fn subscribe(f: impl Fn() + 'static) -> u64 {
        AX.with(|a| { let id = a.next.get(); a.next.set(id + 1); a.subs.borrow_mut().push((id, Rc::new(f))); id })
    }
    pub fn unsubscribe(id: u64) { AX.with(|a| a.subs.borrow_mut().retain(|(i, _)| *i != id)) }
    pub fn hold() {
        AX.with(|a| a.holds.set(a.holds.get() + 1));
        refresh();
        let need = AX.with(|a| a.timer.borrow().is_none());
        if need {
            let block = block2::RcBlock::new(|_t: std::ptr::NonNull<NSTimer>| refresh());
            let t = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, true, &block) };
            t.setTolerance(0.2);
            AX.with(|a| *a.timer.borrow_mut() = Some(t));
        }
    }
    pub fn release() {
        AX.with(|a| {
            a.holds.set(a.holds.get().saturating_sub(1));
            if a.holds.get() == 0 { if let Some(t) = a.timer.borrow_mut().take() { t.invalidate(); } }
        })
    }
    pub fn refresh() {
        if let Some(f) = env("PASTRY_AX_FORCE") { set(match f.as_str() { "stale" => Ax::Stale, "trusted" => Ax::Trusted, _ => Ax::Missing }); return; }
        if crate::ffi::ax_trusted() { set(Ax::Trusted); return; }
        if AX.with(|a| a.checking.replace(true)) { return; }
        let exe = std::env::current_exe().ok();
        std::thread::spawn(move || {
            let ok = exe.and_then(|e| std::process::Command::new(e).arg("--ax-check").status().ok()).is_some_and(|s| s.success());
            on_main(move || { AX.with(|a| a.checking.set(false)); set(if ok { Ax::Stale } else { Ax::Missing }); });
        });
    }
    fn set(s: Ax) {
        if AX.with(|a| a.state.replace(s)) == s { return; }
        log(format!("accessibility state -> {s:?}"));
        let subs: Vec<Rc<dyn Fn()>> = AX.with(|a| a.subs.borrow().iter().map(|(_, f)| f.clone()).collect());
        for f in subs { f() }
    }
    pub fn open_settings() {
        if let Some(u) = NSURL::URLWithString(&ns("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")) { NSWorkspace::sharedWorkspace().openURL(&u); }
    }
    pub fn relaunch() {
        let bundle = NSBundle::mainBundle().bundlePath().to_string();
        let _ = std::process::Command::new("/bin/sh").args(["-c", "sleep 0.7; /usr/bin/open -n \"$0\" --args --relaunch", &bundle]).spawn();
        NSApplication::sharedApplication(mtm()).terminate(None);
    }
}

/// Glass capsule shown while Accessibility is missing (or granted but not yet effective). Hidden once trusted.
pub struct Banner { pub view: Retained<NSView>, label: Retained<NSTextField>, button: Retained<NSButton>, icon: Retained<NSImageView>, on_layout: RefCell<Option<Box<dyn Fn()>>>, sub: Cell<u64> }
impl Banner {
    pub fn new() -> Rc<Banner> {
        let m = mtm();
        let view = NSView::initWithFrame(NSView::alloc(m), rect(0.0, 0.0, 400.0, 34.0));
        let (g, c) = surface(rect(0.0, 0.0, 400.0, 34.0), 17.0, Some(&NSColor::systemYellowColor().colorWithAlphaComponent(0.12)), None);
        g.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        view.addSubview(&g);
        let icon = NSImageView::imageViewWithImage(&symbol("exclamationmark.triangle.fill", 13.0, w::semibold(), Some(&NSColor::systemYellowColor())).unwrap_or_else(NSImage::new), m);
        let label = label("", 12.0, w::medium(), &NSColor::labelColor());
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        let button = button("", true, || { if ax::state() == Ax::Stale { ax::relaunch() } else { ax::open_settings() } });
        c.addSubview(&icon); c.addSubview(&label); c.addSubview(&button);
        let b = Rc::new(Banner { view, label, button, icon, on_layout: RefCell::new(None), sub: Cell::new(0) });
        let me = Rc::downgrade(&b);
        b.sub.set(ax::subscribe(move || if let Some(b) = me.upgrade() { b.update() }));
        b.update();
        b
    }
    pub fn on_layout(&self, f: impl Fn() + 'static) { *self.on_layout.borrow_mut() = Some(Box::new(f)) }
    /// Re-read the state, hide when trusted, and resize to fit the text.
    pub fn update(&self) {
        let s = ax::state();
        self.view.setHidden(s == Ax::Trusted);
        self.label.setStringValue(&ns(if s == Ax::Stale { "Accessibility is granted, but Pastry must relaunch to use it." } else { "Accessibility is off, so Pastry can't paste for you." }));
        self.button.setTitle(&ns(if s == Ax::Stale { "Relaunch Pastry" } else { "Open Accessibility Settings" }));
        self.button.sizeToFit(); self.label.sizeToFit();
        let (lw, bw, bh) = (self.label.frame().size.width, self.button.frame().size.width, self.button.frame().size.height);
        self.icon.setFrame(rect(14.0, 8.0, 18.0, 18.0));
        self.label.setFrame(rect(38.0, (34.0 - self.label.frame().size.height) / 2.0, lw, self.label.frame().size.height));
        self.button.setFrame(rect(38.0 + lw + 8.0, (34.0 - bh) / 2.0, bw, bh));
        let mut f = self.view.frame(); f.size.width = 38.0 + lw + 8.0 + bw + 8.0; self.view.setFrame(f);
        if let Some(cb) = self.on_layout.borrow().as_ref() { cb() }
    }
}
impl Drop for Banner { fn drop(&mut self) { ax::unsubscribe(self.sub.get()) } }

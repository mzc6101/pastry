//! Small shared helpers: logging, main-thread scheduling, closure targets, colors, symbols, text drawing.
use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::*;
use objc2_foundation::*;

pub fn log(s: impl AsRef<str>) {
    use std::io::Write;
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "Pastry: {}", s.as_ref());
    let _ = o.flush();
}
pub fn now() -> f64 { objc2_quartz_core::CACurrentMediaTime() }
pub fn mtm() -> MainThreadMarker { MainThreadMarker::new().expect("must run on the main thread") }
pub fn ns(s: &str) -> Retained<NSString> { NSString::from_str(s) }
pub fn env(k: &str) -> Option<String> { std::env::var(k).ok() }
/// PASTRY_BENCH_PASSIVE: windows go on screen without activating Pastry or taking focus (checks while the Mac is in use).
pub fn passive() -> bool { env("PASTRY_BENCH_PASSIVE").is_some() }
/// Activate and bring a window forward; in passive mode put it behind everything instead (capture it with
/// `screencapture -l <id>`; the id is logged).
pub fn bring_front(w: &NSWindow) {
    if passive() {
        w.orderBack(None);
        log(format!("TRACE window \"{}\" id={}", w.title(), w.windowNumber()));
        return;
    }
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm()).activateIgnoringOtherApps(true);
    w.makeKeyAndOrderFront(None);
}
/// PASTRY_TRACE: log launch phases and per-card draw times.
pub fn trace() -> bool { thread_local! { static T: bool = std::env::var_os("PASTRY_TRACE").is_some(); } T.with(|t| *t) }
pub fn reduce_motion() -> bool { NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion() || env("PASTRY_REDUCE_MOTION").is_some() }
/// Debug: PASTRY_SLOWMO=10 stretches every animation 10x.
pub fn slowmo() -> f64 { env("PASTRY_SLOWMO").and_then(|s| s.parse().ok()).unwrap_or(1.0) }

/// Run `f` on the main thread after `secs` (0 = next turn of the run loop). Main thread only.
pub fn later(secs: f64, f: impl FnOnce() + 'static) {
    let b = dispatch2::MainThreadBound::new(f, mtm());
    let when = dispatch2::DispatchTime::NOW.time((secs.max(0.0) * 1e9) as i64);
    let _ = dispatch2::DispatchQueue::main().after(when, move || (b.into_inner(mtm()))());
}
/// From any thread: run `f` on the main thread.
pub fn on_main(f: impl FnOnce() + Send + 'static) { dispatch2::DispatchQueue::main().exec_async(f) }

// ---- closure targets ----
pub struct TargetIvars { f: Box<dyn Fn(&AnyObject)> }
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryTarget"]
    #[ivars = TargetIvars]
    pub struct Target;
    impl Target {
        #[unsafe(method(fire:))]
        fn fire(&self, sender: &AnyObject) { (self.ivars().f)(sender) }
    }
);
impl Target {
    pub fn new(f: impl Fn(&AnyObject) + 'static) -> Retained<Self> {
        let this = Self::alloc(mtm()).set_ivars(TargetIvars { f: Box::new(f) });
        unsafe { msg_send![super(this), init] }
    }
}
thread_local! { static KEEP: RefCell<Vec<Retained<AnyObject>>> = const { RefCell::new(Vec::new()) }; }
/// Keep an object alive for the life of the app (targets and observers of long-lived UI).
pub fn keep<T: objc2::Message>(o: Retained<T>) { KEEP.with(|k| k.borrow_mut().push(unsafe { Retained::cast_unchecked(o) })) }
/// Retain `o` for as long as `owner` lives (an associated object), e.g. a control's closure target.
pub fn attach<T: objc2::Message>(owner: &AnyObject, o: &T) {
    static KEY: u8 = 0;
    unsafe {
        objc2::ffi::objc_setAssociatedObject(owner as *const AnyObject as *mut AnyObject, &KEY as *const u8 as *const std::ffi::c_void,
                                             o as *const T as *mut AnyObject, objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
}
/// Point a control at a Rust closure. The target lives as long as the control (controls of windows that come and go don't leak).
pub fn on_action(c: &NSControl, f: impl Fn() + 'static) {
    let t = Target::new(move |_| f());
    unsafe { c.setTarget(Some(&t)); c.setAction(Some(sel!(fire:))); }
    attach(c, &*t);
}
pub fn button_action(b: &NSButton, f: impl Fn() + 'static) { on_action(b, f) }

/// NotificationCenter observer with a closure; returns the token for removal.
pub fn observe(center: &NSNotificationCenter, name: &NSNotificationName, object: Option<&AnyObject>, f: impl Fn(&NSNotification) + 'static) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |n: NonNull<NSNotification>| f(unsafe { n.as_ref() }));
    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), object, Some(&NSOperationQueue::mainQueue()), &block) }
}
pub fn unobserve(center: &NSNotificationCenter, token: &ProtocolObject<dyn NSObjectProtocol>) {
    unsafe { center.removeObserver(token.as_ref()) }
}

// ---- colors ----
pub fn rgba(r: f64, g: f64, b: f64, a: f64) -> Retained<NSColor> { NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a) }
pub fn white(a: f64) -> Retained<NSColor> { NSColor::colorWithWhite_alpha(1.0, a) }
pub fn black(a: f64) -> Retained<NSColor> { NSColor::colorWithWhite_alpha(0.0, a) }
pub fn is_dark(ap: &NSAppearance) -> bool {
    let names = unsafe { NSArray::from_slice(&[NSAppearanceNameDarkAqua, NSAppearanceNameAqua]) };
    ap.bestMatchFromAppearancesWithNames(&names).map(|n| &*n == unsafe { NSAppearanceNameDarkAqua }).unwrap_or(false)
}
pub fn drawing_dark() -> bool { is_dark(&NSAppearance::currentDrawingAppearance()) }
/// A color that follows light/dark appearance.
pub fn dyn_color(light: Retained<NSColor>, dark: Retained<NSColor>) -> Retained<NSColor> {
    let block = RcBlock::new(move |ap: NonNull<NSAppearance>| -> NonNull<NSColor> {
        if is_dark(unsafe { ap.as_ref() }) { NonNull::from(&*dark) } else { NonNull::from(&*light) }
    });
    unsafe { NSColor::colorWithName_dynamicProvider(None, &block) }
}
/// CGColor of a (possibly dynamic) color as it resolves for `view`'s appearance.
pub fn cg_for(view: &NSView, c: &NSColor) -> objc2_core_foundation::CFRetained<objc2_core_graphics::CGColor> {
    let out: RefCell<Option<objc2_core_foundation::CFRetained<objc2_core_graphics::CGColor>>> = RefCell::new(None);
    let block = RcBlock::new(|| { *out.borrow_mut() = Some(c.CGColor().into()); });
    view.effectiveAppearance().performAsCurrentDrawingAppearance(&block);
    drop(block);
    out.into_inner().unwrap_or_else(|| c.CGColor().into())
}

// ---- fonts / symbols / text ----
pub fn font(size: f64, weight: f64) -> Retained<NSFont> { NSFont::systemFontOfSize_weight(size, weight) }
pub fn mono(size: f64, weight: f64) -> Retained<NSFont> { NSFont::monospacedSystemFontOfSize_weight(size, weight) }
pub mod w {
    pub fn regular() -> f64 { unsafe { objc2_app_kit::NSFontWeightRegular } }
    pub fn medium() -> f64 { unsafe { objc2_app_kit::NSFontWeightMedium } }
    pub fn semibold() -> f64 { unsafe { objc2_app_kit::NSFontWeightSemibold } }
    pub fn bold() -> f64 { unsafe { objc2_app_kit::NSFontWeightBold } }
    pub fn heavy() -> f64 { unsafe { objc2_app_kit::NSFontWeightHeavy } }
}

thread_local! { static SYMBOLS: RefCell<HashMap<(String, u32, i32), Option<Retained<NSImage>>>> = RefCell::new(HashMap::new()); }
/// SF Symbol at a point size / weight, optionally tinted. Base images are cached.
pub fn symbol(name: &str, size: f64, weight: f64, color: Option<&NSColor>) -> Option<Retained<NSImage>> {
    let key = (name.to_string(), (size * 10.0) as u32, (weight * 100.0) as i32);
    let sized = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, weight);
    let Some(col) = color else {
        return SYMBOLS.with(|c| c.borrow_mut().entry(key).or_insert_with(|| {
            NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)?.imageWithSymbolConfiguration(&sized)
        }).clone());
    };
    // one combined configuration: applying a second one to a configured symbol replaces the first (size would be lost)
    thread_local! { static TINTED: RefCell<HashMap<(String, u32, i32, usize), Option<Retained<NSImage>>>> = RefCell::new(HashMap::new()); }
    let tkey = (key.0, key.1, key.2, col.hash());
    TINTED.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() > 256 { c.clear(); } // dynamic colors are new objects each time; keep the cache bounded
        c.entry(tkey).or_insert_with(|| {
            let cfg = sized.configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(&[col])));
            NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)?.imageWithSymbolConfiguration(&cfg)
        }).clone()
    })
}

pub fn attrs(font: &NSFont, color: &NSColor, align: NSTextAlignment, wrap: NSLineBreakMode) -> Retained<NSDictionary<NSAttributedStringKey, AnyObject>> {
    let p = NSMutableParagraphStyle::new();
    p.setAlignment(align);
    p.setLineBreakMode(wrap);
    unsafe {
        NSDictionary::from_retained_objects(
            &[NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName],
            &[Retained::cast_unchecked(font.retain()), Retained::cast_unchecked(color.retain()), Retained::cast_unchecked(p)],
        )
    }
}
/// Wrapped, last-line-truncated text inside a rect (current graphics context).
pub fn draw_text(s: &str, r: NSRect, font: &NSFont, color: &NSColor, align: NSTextAlignment) {
    let a = attrs(font, color, align, NSLineBreakMode::ByWordWrapping);
    unsafe {
        ns(s).drawWithRect_options_attributes_context(r, NSStringDrawingOptions::UsesLineFragmentOrigin | NSStringDrawingOptions::TruncatesLastVisibleLine, Some(&a), None);
    }
}
pub fn text_width(s: &str, font: &NSFont) -> f64 {
    let a = attrs(font, &NSColor::labelColor(), NSTextAlignment::Left, NSLineBreakMode::ByClipping);
    unsafe { ns(s).sizeWithAttributes(Some(&a)).width }
}
pub fn draw_image(img: &NSImage, r: NSRect, alpha: f64) {
    unsafe { img.drawInRect_fromRect_operation_fraction_respectFlipped_hints(r, NSRect::ZERO, NSCompositingOperation::SourceOver, alpha, true, None) }
}
/// Draw an image centered in `r` at its natural size.
pub fn draw_symbol_centered(img: &NSImage, r: NSRect) {
    let s = img.size();
    draw_image(img, NSRect::new(NSPoint::new(r.origin.x + (r.size.width - s.width) / 2.0, r.origin.y + (r.size.height - s.height) / 2.0), s), 1.0);
}

// ---- geometry ----
pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect { NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)) }
pub fn inset(r: NSRect, dx: f64, dy: f64) -> NSRect { rect(r.origin.x + dx, r.origin.y + dy, r.size.width - 2.0 * dx, r.size.height - 2.0 * dy) }
pub fn rounded(r: NSRect, radius: f64) -> Retained<NSBezierPath> { NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius) }

// ---- labels ----
pub fn label(text: &str, size: f64, weight: f64, color: &NSColor) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&ns(text), mtm());
    l.setFont(Some(&font(size, weight)));
    l.setTextColor(Some(color));
    l
}
pub fn bundle_id() -> String {
    NSBundle::mainBundle().bundleIdentifier().map(|s| s.to_string()).unwrap_or_else(|| "com.manavchordia.pastry".into())
}
pub fn app_version() -> String {
    NSBundle::mainBundle().objectForInfoDictionaryKey(&ns("CFBundleShortVersionString"))
        .and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_else(|| "dev".into())
}
#[allow(unused)]
pub fn any_thread_string(s: &str) -> Retained<NSString> { NSString::initWithString(NSString::alloc(), &ns(s)) }

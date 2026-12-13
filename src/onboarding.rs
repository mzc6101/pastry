//! First-launch onboarding: six short steps in one glass window (welcome, copy, shelf, suggestions, access, finish).
//! AppKit views + Core Animation only. Idle motion (keycaps, pulse rings, drifting glows, orbits) is made of repeating CA
//! animations the render server runs; nothing ticks on the main thread except the pasteboard poll on the copy step.
//! Timers, observers, the key monitor, the AX hold and the whole view tree are released when the window closes.
use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::*;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::CGPath;
use objc2_foundation::*;
use objc2_quartz_core::*;

use crate::card::{self, CardView, Slot};
use crate::glass::{self, Ax};
use crate::prefs;
use crate::store::{self, Row};
use crate::util::*;

const W: f64 = 760.0;
const H: f64 = 520.0;
const SAMPLE_TEXT: &str = "The quick brown fox jumps over the lazy dog.";
const SAMPLE_LINK: &str = "https://www.apple.com/macos";
const GOT_IT: &str = "That's the shelf: every copy, newest first. Return pastes, Tab flips to Pinned, Esc closes it.";
// copy step: mini shelf of captured cards
const AREA_W: f64 = 282.0;
const COPY_CARD_H: f64 = 144.0;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Step { Welcome, Copy, Shelf, Suggest, Access, Finish }
const STEPS: [Step; 6] = [Step::Welcome, Step::Copy, Step::Shelf, Step::Suggest, Step::Access, Step::Finish];
impl Step {
    fn at(i: i64) -> Option<Step> { usize::try_from(i).ok().and_then(|i| STEPS.get(i).copied()) }
    fn i(self) -> usize { self as usize }
    fn text(self) -> (&'static str, &'static str) {
        match self {
            Step::Welcome => ("Your clipboard, remembered", "Everything you copy, one shortcut away. Pastry keeps the history so you never lose a link again."),
            Step::Copy => ("Copy something now", "Select the highlighted sentence and press ⌘C. Pastry catches it the moment it lands."),
            Step::Shelf => ("Press ", "That's the shelf. Return pastes, Tab flips to Pinned, and Esc gets you out."),
            Step::Suggest => ("Pastry anticipates your paste", "Open the shelf in any app. Three suggestions appear on the right, picked for where you are."),
            Step::Access => ("One permission, then paste", "Pastry needs Accessibility to paste into other apps for you. Grant it once; you can revoke it anytime."),
            Step::Finish => ("Start using Pastry", "Pastry lives quietly in the background. Turn on launch at login so it's ready after every restart."),
        }
    }
}

#[derive(Clone)]
struct Front { name: String, bundle: String, icon: Option<Retained<NSImage>> }
#[derive(Clone)]
struct Clip { row: Row, image: Option<Retained<NSImage>> }

struct St {
    step: Step,
    forward: bool,
    token: u64,
    closing: bool,
    finishing: bool,
    clips: Vec<Clip>,
    next_id: i64,
    shelf_opened: bool,
    ax: Ax,
    ax_granted: bool, // granted while the user watched (drives the celebration)
    jumped: bool,     // suggestions step: the ring is on the first suggestion
    demoed: bool,
    tiles_on: bool,
    tiles_gen: u64,
    front: Front,
    poll: Option<Retained<NSTimer>>,
    baseline: isize,
    holding_ax: bool,
}

enum Ui {
    Plain,
    Copy { area: Retained<NSView>, placeholder: Retained<NSView>, cards: RefCell<Vec<Retained<NSView>>>, badge_label: Retained<NSTextField>, badge_ring: Retained<CAShapeLayer>, badge_check: Retained<NSImageView> },
    Shelf { glass: Retained<NSView>, caps: Retained<NSView>, cards: Vec<Retained<NSView>>, hint: Retained<NSButton> },
    Suggest { ring: Retained<Hook>, hist0: NSRect, tiles: Vec<Retained<NSView>>, tile_views: Vec<Retained<SugTile>>, sparkle: Retained<NSButton>, picked: RefCell<Retained<NSView>> },
    Access { ring_host: Retained<Hook>, glow: Retained<Hook>, lock: Retained<NSImageView>, lock_open: Cell<bool>, check: Retained<Hook>, actions: RefCell<Retained<NSView>>, kind: Cell<(Ax, bool)> },
}
struct Screen { root: Retained<NSView>, title: Retained<NSTextField>, subtitle: Retained<NSTextField>, sub_top: f64, extra_y: f64, ui: Ui }

struct Backdrop { view: Retained<Hook>, holder: Retained<CALayer> }

struct Onb {
    window: Retained<OnbWindow>,
    screens: Retained<NSView>,
    fx: Retained<Hook>,
    backdrop: Backdrop,
    back: Retained<NSButton>,
    primary: Retained<NSButton>,
    skip: Retained<NSButton>,
    dot_view: Retained<Hook>,
    dots: Vec<Retained<CALayer>>,
    dot_step: Rc<Cell<usize>>,
    screen: RefCell<Option<Screen>>,
    st: RefCell<St>,
    monitor: RefCell<Option<Retained<AnyObject>>>,
    observers: RefCell<Vec<(Retained<NSNotificationCenter>, Retained<ProtocolObject<dyn NSObjectProtocol>>)>>,
    ax_sub: Cell<u64>,
}

thread_local! {
    static ONB: RefCell<Option<Rc<Onb>>> = const { RefCell::new(None) };
    static TARGETS: RefCell<Vec<Retained<Target>>> = const { RefCell::new(Vec::new()) };
}
fn cur() -> Option<Rc<Onb>> { ONB.with(|o| o.borrow().clone()) }
/// The controller, if `token` still names the step that scheduled the callback.
fn alive(token: u64) -> Option<Rc<Onb>> { cur().filter(|o| { let st = o.st.borrow(); st.token == token && !st.closing }) }

// ---- public API ----

/// First launch, a relaunch mid-tour (Accessibility step), or PASTRY_ONBOARDING=1.
pub fn show_if_needed() {
    if env("PASTRY_ONBOARDING").is_some() || !prefs::onboarding_done() || prefs::onboarding_resume().is_some() {
        let step = debug_step().or_else(|| prefs::onboarding_resume().and_then(Step::at)).unwrap_or(Step::Welcome);
        show_at(step);
    }
}
/// Show the tour from the start (or bring it forward if it is already open).
#[allow(dead_code)]
pub fn show() { show_at(debug_step().unwrap_or(Step::Welcome)) }
fn debug_step() -> Option<Step> { env("PASTRY_ONB_STEP").and_then(|s| s.parse().ok()).and_then(Step::at) }

fn show_at(step: Step) {
    if let Some(o) = cur() {
        if !o.st.borrow().closing { bring_front(&o.window); return; }
        destroy(o);
    }
    log("onboarding: show");
    prefs::set_onboarding_resume(None);
    let o = Rc::new(build(step));
    ONB.with(|x| *x.borrow_mut() = Some(o.clone()));
    prepare(&o, step);
    let scr = build_screen(&o, step);
    o.screens.addSubview(&scr.root);
    *o.screen.borrow_mut() = Some(scr);
    refresh_bar(&o, false);
    present(&o);
    arm(&o);
    enter(&o);
    log(format!("onboarding: presented {:?}", o.window.frame()));
    if let Some(secs) = env("PASTRY_ONB_TOUR").and_then(|s| s.parse::<f64>().ok()) { tour(secs) } // debug: walk every step
}
fn tour(secs: f64) {
    later(secs, move || if let Some(o) = cur() { if !o.st.borrow().closing { go_next(&o); tour(secs) } });
}

// ---- AppKit subclasses ----

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryOnbWindow"]
    struct OnbWindow;
    impl OnbWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { true }
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool { true }
        /// ⌘W on a borderless window.
        #[unsafe(method(performClose:))]
        fn perform_close(&self, _sender: Option<&AnyObject>) { dismiss() }
    }
);

/// A layer-backed view whose layer is styled by a closure on every `updateLayer` (so colors follow light / dark).
struct HookIvars { update: Box<dyn Fn(&NSView)>, passthrough: bool }
define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryOnbView"]
    #[ivars = HookIvars]
    struct Hook;
    impl Hook {
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool { true }
        #[unsafe(method(updateLayer))]
        fn update_layer(&self) { (self.ivars().update)(self) }
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, p: NSPoint) -> Option<Retained<NSView>> {
            if self.ivars().passthrough { None } else { unsafe { msg_send![super(self), hitTest: p] } }
        }
    }
);
fn hook(f: NSRect, passthrough: bool, update: impl Fn(&NSView) + 'static) -> Retained<Hook> {
    let this = Hook::alloc(mtm()).set_ivars(HookIvars { update: Box::new(update), passthrough });
    let v: Retained<Hook> = unsafe { msg_send![super(this), initWithFrame: f] };
    v.setWantsLayer(true);
    v.setNeedsDisplay(true);
    v
}

/// One "suggested" tile on the suggestions step: icon disc, title, subtitle. Draws once per content change.
struct SugIvars { data: RefCell<(String, String, String)> }
define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryOnbTile"]
    #[ivars = SugIvars]
    struct SugTile;
    impl SugTile {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _r: NSRect) { self.draw() }
    }
);
impl SugTile {
    fn new(f: NSRect, d: (&str, &str, &str)) -> Retained<Self> {
        let this = Self::alloc(mtm()).set_ivars(SugIvars { data: RefCell::new((d.0.into(), d.1.into(), d.2.into())) });
        let v: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: f] };
        v.setWantsLayer(true);
        v.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::OnSetNeedsDisplay);
        v
    }
    fn set(&self, d: (&str, &str, &str)) {
        *self.ivars().data.borrow_mut() = (d.0.into(), d.1.into(), d.2.into());
        self.setNeedsDisplay(true);
    }
    fn draw(&self) {
        let b = self.bounds();
        let (sym, title, sub) = self.ivars().data.borrow().clone();
        let shape = rounded(inset(b, 0.75, 0.75), 18.0);
        NSColor::windowBackgroundColor().colorWithAlphaComponent(0.9).setFill();
        shape.fill();
        NSColor::labelColor().colorWithAlphaComponent(0.2).setStroke();
        shape.setLineWidth(1.5);
        shape.stroke();
        let disc = rect(12.0, 12.0, 32.0, 32.0);
        NSColor::labelColor().colorWithAlphaComponent(0.78).setFill();
        NSBezierPath::bezierPathWithOvalInRect(disc).fill();
        if let Some(img) = symbol(&sym, 15.0, w::semibold(), Some(&NSColor::windowBackgroundColor())) { draw_symbol_centered(&img, disc); }
        let tw = b.size.width - 24.0;
        let sf = font(11.0, w::regular());
        let a = attrs(&sf, &NSColor::secondaryLabelColor(), NSTextAlignment::Left, NSLineBreakMode::ByWordWrapping);
        let sh = unsafe { ns(&sub).boundingRectWithSize_options_attributes_context(NSSize::new(tw, 200.0), NSStringDrawingOptions::UsesLineFragmentOrigin, Some(&a), None) }
            .size.height.ceil().min(28.0);
        draw_text(&sub, rect(12.0, b.size.height - 12.0 - sh, tw, sh), &sf, &NSColor::secondaryLabelColor(), NSTextAlignment::Left);
        draw_text(&title, rect(12.0, b.size.height - 12.0 - sh - 6.0 - 17.0, tw, 17.0), &round_font(13.0, w::bold()), &NSColor::labelColor(), NSTextAlignment::Left);
    }
}

// ---- small helpers ----

fn brand() -> Retained<NSColor> { rgba(0.91, 0.38, 0.56, 1.0) } // the donut-frosting pink from the app icon
fn ink(dark: bool, a: f64) -> Retained<NSColor> { if dark { white(a) } else { black(a) } }
fn dark_of(v: &NSView) -> bool { is_dark(&v.effectiveAppearance()) }
fn speed() -> f32 { (1.0 / slowmo()) as f32 }
fn num(x: f64) -> Retained<NSNumber> { NSNumber::new_f64(x) }
fn tv(t: CATransform3D) -> Retained<NSValue> { unsafe { NSValue::valueWithCATransform3D(t) } }
fn pt_value(p: CGPoint) -> Retained<NSValue> { unsafe { NSValue::valueWithPoint(p) } }
fn rect_value(r: NSRect) -> Retained<NSValue> { unsafe { NSValue::valueWithRect(r) } }
fn ident() -> CATransform3D { unsafe { CATransform3DIdentity } }
/// CF objects are Objective-C objects at runtime (toll-free bridging).
fn cf_obj<T>(r: &T) -> &AnyObject { unsafe { &*(r as *const T as *const AnyObject) } }
fn objs<T: Message>(v: Vec<Retained<T>>) -> Retained<NSArray> {
    let v: Vec<Retained<AnyObject>> = v.into_iter().map(|x| unsafe { Retained::cast_unchecked::<AnyObject>(x) }).collect();
    NSArray::from_retained_slice(&v)
}
fn circle(c: CGPoint, r: f64) -> CFRetained<CGPath> { unsafe { CGPath::with_ellipse_in_rect(rect(c.x - r, c.y - r, 2.0 * r, 2.0 * r), std::ptr::null()) } }
fn round_rect_path(r: NSRect, radius: f64) -> CFRetained<CGPath> { unsafe { CGPath::with_rounded_rect(r, radius, radius, std::ptr::null()) } }
fn round_font(size: f64, weight: f64) -> Retained<NSFont> {
    let f = font(size, weight);
    f.fontDescriptor().fontDescriptorWithDesign(unsafe { NSFontDescriptorSystemDesignRounded })
        .and_then(|d| NSFont::fontWithDescriptor_size(&d, size)).unwrap_or(f)
}
fn unit(i: usize, k: f64) -> f64 { let x = ((i as f64) * 12.9898 + k * 78.233).sin() * 43758.5453; x - x.floor() }
fn plain(f: NSRect) -> Retained<NSView> { let v = NSView::initWithFrame(NSView::alloc(mtm()), f); v.setWantsLayer(true); v }
fn ease_out() -> &'static CAMediaTimingFunctionName { unsafe { kCAMediaTimingFunctionEaseOut } }
fn ease_in() -> &'static CAMediaTimingFunctionName { unsafe { kCAMediaTimingFunctionEaseIn } }
fn ease_in_out() -> &'static CAMediaTimingFunctionName { unsafe { kCAMediaTimingFunctionEaseInEaseOut } }
fn pres(l: &CALayer) -> Retained<CALayer> { unsafe { l.presentationLayer() }.unwrap_or_else(|| l.retain()) }

fn spring(key: &str, from: &AnyObject, to: Option<&AnyObject>, k: f64, d: f64) -> Retained<CASpringAnimation> {
    let a = CASpringAnimation::animationWithKeyPath(Some(&ns(key)));
    unsafe { a.setFromValue(Some(from)); a.setToValue(to); }
    a.setMass(1.0); a.setStiffness(k); a.setDamping(d);
    a.setDuration(a.settlingDuration()); a.setSpeed(speed());
    a
}
fn basic(key: &str, from: &AnyObject, to: Option<&AnyObject>, dur: f64, timing: &CAMediaTimingFunctionName) -> Retained<CABasicAnimation> {
    let a = CABasicAnimation::animationWithKeyPath(Some(&ns(key)));
    unsafe { a.setFromValue(Some(from)); a.setToValue(to); }
    a.setDuration(dur); a.setSpeed(speed());
    a.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(timing)));
    a
}
/// Translate / scale / rotate a view's layer about its centre (whatever its anchor point is).
fn vx(v: &NSView, dx: f64, dy: f64, s: f64, deg: f64) -> CATransform3D {
    let b = v.bounds().size;
    let ap = v.layer().map(|l| l.anchorPoint()).unwrap_or(CGPoint::new(0.0, 0.0));
    let (cx, cy) = ((0.5 - ap.x) * b.width, (0.5 - ap.y) * b.height);
    CATransform3D::new_translation(-cx, -cy, 0.0).concat(CATransform3D::new_scale(s, s, 1.0))
        .concat(CATransform3D::new_rotation(deg.to_radians(), 0.0, 0.0, 1.0)).concat(CATransform3D::new_translation(cx + dx, cy + dy, 0.0))
}
fn fade(v: &NSView, to: f64, dur: f64) {
    let Some(l) = v.layer() else { v.setAlphaValue(to); return };
    let from = pres(&l).opacity() as f64;
    v.setAlphaValue(to);
    l.addAnimation_forKey(&basic("opacity", &num(from), Some(&num(to)), dur, ease_out()), Some(&ns("o")));
}
/// Spring in from an offset / scale / rotation and transparent; the model ends visible at identity.
fn pop_in(v: &NSView, dx: f64, dy: f64, s: f64, deg: f64, k: f64, d: f64) {
    let Some(l) = v.layer() else { v.setAlphaValue(1.0); return };
    let from_o = if v.alphaValue() < 0.01 { 0.0 } else { pres(&l).opacity() as f64 };
    let from_t = if v.alphaValue() < 0.01 { vx(v, dx, dy, s, deg) } else { pres(&l).transform() };
    v.setAlphaValue(1.0);
    l.setTransform(ident());
    l.addAnimation_forKey(&basic("opacity", &num(from_o), Some(&num(1.0)), 0.18, ease_out()), Some(&ns("o")));
    if !reduce_motion() { l.addAnimation_forKey(&spring("transform", &tv(from_t), None, k, d), Some(&ns("t"))); }
}
fn pop_out(v: &NSView, dx: f64, dy: f64, s: f64, deg: f64, dur: f64) {
    let Some(l) = v.layer() else { v.setAlphaValue(0.0); return };
    let p = pres(&l);
    let to = if reduce_motion() { ident() } else { vx(v, dx, dy, s, deg) };
    v.setAlphaValue(0.0);
    l.setTransform(to);
    l.addAnimation_forKey(&basic("opacity", &num(p.opacity() as f64), Some(&num(0.0)), dur, ease_in()), Some(&ns("o")));
    l.addAnimation_forKey(&basic("transform", &tv(p.transform()), Some(&tv(to)), dur, ease_in()), Some(&ns("t")));
}
/// Move / resize a view, springing from wherever it is on screen now.
fn spring_frame(v: &NSView, f: NSRect, k: f64, d: f64) {
    let Some(l) = v.layer() else { v.setFrame(f); return };
    let p = pres(&l);
    let (pos, b) = (p.position(), p.bounds());
    v.setFrame(f);
    if reduce_motion() { return; }
    l.addAnimation_forKey(&spring("position", &pt_value(pos), None, k, d), Some(&ns("sf.p")));
    l.addAnimation_forKey(&spring("bounds", &rect_value(b), None, k, d), Some(&ns("sf.b")));
}
fn bounce(v: &NSView) {
    let Some(l) = v.layer() else { return };
    if reduce_motion() { return; }
    l.addAnimation_forKey(&spring("transform", &tv(vx(v, 0.0, 0.0, 1.22, 0.0)), Some(&tv(ident())), 420.0, 14.0), Some(&ns("bounce")));
}
fn set_corner(v: &NSView, r: f64, animated: bool) {
    let Some(l) = v.layer() else { return };
    let from = pres(&l).cornerRadius();
    l.setCornerRadius(r);
    if animated && !reduce_motion() { l.addAnimation_forKey(&spring("cornerRadius", &num(from), None, 300.0, 26.0), Some(&ns("cr"))); }
}
/// Resize a glass surface (glass needs AppKit to relayout it, so this goes through the animator rather than a layer spring).
fn morph(v: &NSView, f: NSRect, radius: f64, dur: f64) {
    match v.downcast_ref::<NSGlassEffectView>() { Some(g) => g.setCornerRadius(radius), None => if let Some(l) = v.layer() { l.setCornerRadius(radius) } }
    if reduce_motion() { v.setFrame(f); return; }
    let v2 = v.retain();
    let block = RcBlock::new(move |ctx: NonNull<NSAnimationContext>| {
        let ctx = unsafe { ctx.as_ref() };
        ctx.setDuration(dur * slowmo());
        ctx.setTimingFunction(Some(&CAMediaTimingFunction::functionWithControlPoints(0.2, 1.0, 0.3, 1.0)));
        ctx.setAllowsImplicitAnimation(true);
        let a: Retained<NSView> = unsafe { msg_send![&*v2, animator] };
        a.setFrame(f);
    });
    NSAnimationContext::runAnimationGroup(&block);
}
fn crossfade_text(l: &NSTextField) {
    if let Some(layer) = l.layer() {
        let t = CATransition::animation();
        t.setDuration(0.25);
        t.setSpeed(speed());
        layer.addAnimation_forKey(&t, Some(&ns("text")));
    }
}
fn pulse(v: &NSView) {
    let Some(l) = v.layer() else { return };
    if reduce_motion() { return; }
    let a = basic("opacity", &num(1.0), Some(&num(0.35)), 0.9, ease_in_out());
    a.setAutoreverses(true);
    a.setRepeatCount(f32::INFINITY);
    l.addAnimation_forKey(&a, Some(&ns("pulse")));
}

// ---- text, buttons, images ----

fn styled(s: &str, f: &NSFont, color: &NSColor, align: NSTextAlignment, kern: f64, spacing: f64, underline: bool) -> Retained<NSAttributedString> {
    let p = NSMutableParagraphStyle::new();
    p.setAlignment(align);
    p.setLineSpacing(spacing);
    unsafe {
        let mut keys: Vec<&NSAttributedStringKey> = vec![NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName, NSKernAttributeName];
        let mut vals: Vec<Retained<AnyObject>> = vec![Retained::cast_unchecked(f.retain()), Retained::cast_unchecked(color.retain()), Retained::cast_unchecked(p), Retained::cast_unchecked(num(kern))];
        if underline { keys.push(NSUnderlineStyleAttributeName); vals.push(Retained::cast_unchecked(num(1.0))); }
        let d: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> = NSDictionary::from_retained_objects(&keys, &vals);
        NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &ns(s), Some(&d))
    }
}
fn title_text(s: &str) -> Retained<NSAttributedString> { styled(s, &font(31.0, w::semibold()), &NSColor::labelColor(), NSTextAlignment::Center, -0.7, 0.0, false) }
fn sub_text(s: &str) -> Retained<NSAttributedString> { styled(s, &font(15.0, w::regular()), &NSColor::secondaryLabelColor(), NSTextAlignment::Center, -0.1, 2.0, false) }
fn text_label(a: &NSAttributedString, wrap: bool) -> Retained<NSTextField> {
    let l = if wrap { NSTextField::wrappingLabelWithString(&ns(""), mtm()) } else { NSTextField::labelWithString(&ns(""), mtm()) };
    l.setAttributedStringValue(a);
    l.setWantsLayer(true);
    l
}
fn fit(l: &NSTextField, max_w: f64) -> NSSize {
    let s = l.cell().map(|c| c.cellSizeForBounds(rect(0.0, 0.0, max_w, 2000.0))).unwrap_or(NSSize::new(max_w, 20.0));
    NSSize::new(s.width.ceil(), s.height.ceil())
}
/// Point a control at a closure; the target lives until the onboarding window is gone.
fn act(c: &NSControl, f: impl Fn() + 'static) {
    let t = Target::new(move |_| f());
    unsafe { c.setTarget(Some(&t)); c.setAction(Some(sel!(fire:))); }
    TARGETS.with(|v| v.borrow_mut().push(t));
}
fn button(title: &str, sym: Option<&str>, prominent: bool, size: NSControlSize, pt: f64, f: impl Fn() + 'static) -> Retained<NSButton> {
    let b = unsafe { NSButton::buttonWithTitle_target_action(&ns(title), None, None, mtm()) };
    glass::style(&b, prominent, false);
    b.setControlSize(size);
    b.setFont(Some(&font(pt, w::semibold())));
    if prominent { b.setBezelColor(Some(&brand())); }
    if let Some(s) = sym {
        b.setImage(symbol(s, pt, w::semibold(), None).as_deref());
        b.setImagePosition(NSCellImagePosition::ImageLeading);
    }
    act(&b, f);
    b.sizeToFit();
    b
}
fn round_button(sym: &str, pt: f64, weight: f64, tip: &str, f: impl Fn() + 'static) -> Retained<NSButton> {
    let img = symbol(sym, pt, weight, None).unwrap_or_else(NSImage::new);
    let b = unsafe { NSButton::buttonWithImage_target_action(&img, None, None, mtm()) };
    glass::style(&b, false, true);
    b.setImagePosition(NSCellImagePosition::ImageOnly);
    b.setToolTip(Some(&ns(tip)));
    act(&b, f);
    b
}
fn plain_button(title: &str, f: impl Fn() + 'static) -> Retained<NSButton> {
    let b = unsafe { NSButton::buttonWithTitle_target_action(&ns(title), None, None, mtm()) };
    b.setBordered(false);
    b.setAttributedTitle(&styled(title, &font(12.5, w::medium()), &NSColor::secondaryLabelColor(), NSTextAlignment::Center, 0.0, 0.0, false));
    act(&b, f);
    b.sizeToFit();
    b
}
fn symbol_view(name: &str, pt: f64, weight: f64, color: Option<&NSColor>, f: NSRect) -> Retained<NSImageView> {
    let iv = NSImageView::imageViewWithImage(&symbol(name, pt, weight, color).unwrap_or_else(NSImage::new), mtm());
    iv.setImageScaling(NSImageScaling::ScaleNone);
    iv.setFrame(f);
    iv.setWantsLayer(true);
    iv
}
fn palette_symbol(name: &str, pt: f64, weight: f64, cols: &[&NSColor]) -> Option<Retained<NSImage>> {
    let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(pt, weight)
        .configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(cols)));
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)?.imageWithSymbolConfiguration(&cfg)
}
/// Aspect-filled image (layer contents), optionally rounded.
fn image_view(f: NSRect, img: &NSImage, radius: f64) -> Retained<Hook> {
    let img = img.retain();
    hook(f, true, move |v| if let Some(l) = v.layer() {
        let o: &AnyObject = &img;
        unsafe { l.setContents(Some(o)); l.setContentsGravity(kCAGravityResizeAspectFill); }
        l.setMasksToBounds(true);
        l.setCornerRadius(radius);
    })
}
fn app_icon_view(f: NSRect, shadow: f64) -> Retained<NSImageView> {
    let img = NSApplication::sharedApplication(mtm()).applicationIconImage().unwrap_or_else(NSImage::new);
    let iv = NSImageView::imageViewWithImage(&img, mtm());
    iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    iv.setFrame(f);
    iv.setWantsLayer(true);
    if let Some(l) = iv.layer() {
        l.setShadowColor(Some(&NSColor::blackColor().CGColor()));
        l.setShadowOpacity(0.28); l.setShadowRadius(shadow); l.setShadowOffset(NSSize::new(0.0, -shadow * 0.55));
    }
    iv
}
fn demo_row(id: i64, kind: &str, title: &str, app: &str, meta: &str, bundle: &str) -> Row {
    Row { id, kind: kind.into(), title: title.into(), app: app.into(), bundle: bundle.into(), created: 0.0, pin: None, preview: title.into(), meta: meta.into() }
}
/// A real clipboard card (CardView in its demo slot), drawn at `h` points tall: the view's bounds stay full size so text stays crisp.
fn card_tile(row: Row, h: f64, image: Option<&NSImage>) -> Retained<NSView> {
    let s = h / card::H;
    let w = card::W * s;
    let wrap = plain(rect(0.0, 0.0, w, h));
    let c = CardView::new(row, Slot::Demo);
    c.setFrame(rect(0.0, 0.0, w, h));
    c.setBoundsSize(NSSize::new(card::W, card::H));
    wrap.addSubview(&c);
    if let Some(img) = image { wrap.addSubview(&image_view(rect(5.0 * s, 35.0 * s, 222.0 * s, 168.0 * s), img, 0.0)); } // the card's body
    if let Some(l) = wrap.layer() {
        l.setShadowColor(Some(&NSColor::blackColor().CGColor()));
        l.setShadowOpacity(0.22); l.setShadowRadius(8.0); l.setShadowOffset(NSSize::new(0.0, -4.0));
        l.setShadowPath(Some(&round_rect_path(rect(5.0 * s, 5.0 * s, w - 10.0 * s, h - 10.0 * s), card::RADIUS * s)));
    }
    wrap
}

// ---- pasteboard samples ----

fn sample_image() -> Retained<NSImage> {
    thread_local! {
        static IMG: Retained<NSImage> = {
            let block = RcBlock::new(|r: NSRect| -> Bool {
                let cols = NSArray::from_retained_slice(&[NSColor::systemPinkColor(), NSColor::systemOrangeColor(), NSColor::systemYellowColor()]);
                if let Some(g) = NSGradient::initWithColors(NSGradient::alloc(), &cols) { g.drawInRect_angle(r, 35.0); }
                white(0.85).setFill();
                NSBezierPath::bezierPathWithOvalInRect(rect(150.0, 90.0, 46.0, 46.0)).fill();
                white(0.55).setFill();
                NSBezierPath::fillRect(rect(0.0, 0.0, 240.0, 44.0));
                Bool::YES
            });
            NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(240.0, 160.0), false, &block)
        };
    }
    IMG.with(|i| i.clone())
}
/// 0 sentence, 1 link, 2 image: put a real item on the pasteboard (the app's own watcher records it like any other copy).
fn copy_sample(k: usize) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    match k {
        0 => { pb.setString_forType(&ns(SAMPLE_TEXT), unsafe { NSPasteboardTypeString }); }
        1 => { pb.setString_forType(&ns(SAMPLE_LINK), unsafe { NSPasteboardTypeString }); }
        _ => {
            let img = sample_image();
            let arr = NSArray::from_slice(&[ProtocolObject::<dyn NSPasteboardWriting>::from_ref(&*img)]);
            pb.writeObjects(&arr);
        }
    }
}

// ---- window ----

fn front_of(a: &NSRunningApplication) -> Front {
    Front { name: a.localizedName().map(|s| s.to_string()).unwrap_or_else(|| "your app".into()), bundle: a.bundleIdentifier().map(|s| s.to_string()).unwrap_or_default(), icon: a.icon() }
}
fn initial_front() -> Front {
    let me = std::process::id() as i32;
    let ws = NSWorkspace::sharedWorkspace();
    let a = ws.frontmostApplication().filter(|a| a.processIdentifier() != me).or_else(|| {
        ws.runningApplications().iter().find(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular && a.processIdentifier() != me && !a.isActive()
            && a.bundleIdentifier().map(|b| b.to_string()).as_deref() != Some("com.apple.finder"))
    });
    a.map(|a| front_of(&a)).unwrap_or(Front { name: "your app".into(), bundle: String::new(), icon: None })
}

fn build(step: Step) -> Onb {
    let m = mtm();
    let window: Retained<OnbWindow> = unsafe {
        msg_send![OnbWindow::alloc(m), initWithContentRect: rect(0.0, 0.0, W, H), styleMask: NSWindowStyleMask::Borderless, backing: NSBackingStoreType::Buffered, defer: false]
    };
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(true);
    window.setMovableByWindowBackground(true);
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&ns("Welcome to Pastry"));
    let tint = dyn_color(white(0.35), black(0.3));
    let (glass_v, content) = glass::surface(rect(0.0, 0.0, W, H), 38.0, Some(&tint), Some(NSVisualEffectMaterial::HUDWindow));
    window.setContentView(Some(&glass_v));

    let backdrop = backdrop(step);
    content.addSubview(&backdrop.view);
    let screens = plain(rect(0.0, 0.0, W, H));
    content.addSubview(&screens);

    let close = round_button("xmark", 12.0, w::bold(), "Close (esc)", dismiss);
    close.setFrame(rect(22.0, H - 20.0 - 30.0, 30.0, 30.0));
    content.addSubview(&close);
    let skip = plain_button("Skip tour", dismiss);
    let ss = skip.frame().size;
    skip.setFrameOrigin(NSPoint::new(W - 22.0 - ss.width, H - 20.0 - 15.0 - ss.height / 2.0));
    content.addSubview(&skip);

    let back_btn = round_button("chevron.left", 13.0, w::bold(), "Back (←)", || if let Some(o) = cur() { go_back(&o) });
    back_btn.setFrame(rect(28.0, 24.0, 32.0, 32.0));
    content.addSubview(&back_btn);
    let primary = button("Get started", None, true, NSControlSize::Large, 14.0, || if let Some(o) = cur() { go_next(&o) });
    primary.setToolTip(Some(&ns("↩")));
    content.addSubview(&primary);
    let (dot_view, dots, dot_step) = dots_view();
    content.addSubview(&dot_view);

    let fx = hook(rect(0.0, 0.0, W, H), true, |_| {});
    content.addSubview(&fx);

    let st = St {
        step, forward: true, token: 1, closing: false, finishing: false, clips: vec![], next_id: -1000, shelf_opened: false,
        ax: glass::ax::state(), ax_granted: false, jumped: false, demoed: false, tiles_on: false, tiles_gen: 0,
        front: initial_front(), poll: None, baseline: NSPasteboard::generalPasteboard().changeCount(), holding_ax: false,
    };
    Onb { window, screens, fx, backdrop, back: back_btn, primary, skip, dot_view, dots, dot_step, screen: RefCell::new(None), st: RefCell::new(st),
          monitor: RefCell::new(None), observers: RefCell::new(vec![]), ax_sub: Cell::new(0) }
}

fn present(o: &Onb) {
    o.window.center();
    o.window.setAlphaValue(0.0);
    bring_front(&o.window);
    let w = o.window.clone();
    let block = RcBlock::new(move |ctx: NonNull<NSAnimationContext>| {
        let ctx = unsafe { ctx.as_ref() };
        ctx.setDuration(0.5 * slowmo());
        ctx.setTimingFunction(Some(&CAMediaTimingFunction::functionWithControlPoints(0.2, 0.9, 0.25, 1.0)));
        let a: Retained<NSWindow> = unsafe { msg_send![&*w, animator] };
        a.setAlphaValue(1.0);
    });
    NSAnimationContext::runAnimationGroup(&block);
    let w = o.window.clone();
    later(0.2, move || w.invalidateShadow());
}

/// Keys, the real shelf appearing, the frontmost app and Accessibility trust.
fn arm(o: &Onb) {
    let block = RcBlock::new(|e: NonNull<NSEvent>| -> *mut NSEvent { if key(unsafe { e.as_ref() }) { std::ptr::null_mut() } else { e.as_ptr() } });
    *o.monitor.borrow_mut() = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &block) };
    let ws = NSWorkspace::sharedWorkspace().notificationCenter();
    let t = observe(&ws, unsafe { NSWorkspaceDidActivateApplicationNotification }, None, |n| {
        let Some(app) = n.userInfo().and_then(|u| u.objectForKey(unsafe { NSWorkspaceApplicationKey })).and_then(|a| a.downcast::<NSRunningApplication>().ok()) else { return };
        if let Some(o) = cur() { front_changed(&o, &app) }
    });
    o.observers.borrow_mut().push((ws, t));
    // the real shelf becoming key == the user pressed the hotkey
    let nc = NSNotificationCenter::defaultCenter();
    let panel: &AnyObject = &crate::app().shelf.panel;
    let t = observe(&nc, unsafe { NSWindowDidBecomeKeyNotification }, Some(panel), |_| if let Some(o) = cur() { shelf_shown(&o) });
    o.observers.borrow_mut().push((nc, t));
    o.ax_sub.set(glass::ax::subscribe(|| if let Some(o) = cur() { ax_changed(&o) }));
}

fn key(e: &NSEvent) -> bool {
    let Some(o) = cur() else { return false };
    let ours: &NSWindow = &o.window;
    if !e.window(mtm()).is_some_and(|w| std::ptr::eq(&*w, ours)) { return false; }
    let f = e.modifierFlags();
    if f.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control | NSEventModifierFlags::Option) { return false; }
    let code = e.keyCode();
    if f.contains(NSEventModifierFlags::Shift) { // ⇧→ / ⇧← drive the suggestions demo
        let step = o.st.borrow().step;
        if step != Step::Suggest || (code != 124 && code != 123) { return false; }
        jump(&o, code == 124);
        return true;
    }
    match code {
        124 | 36 | 76 => go_next(&o), // → ↩ enter
        123 => go_back(&o),          // ←
        53 => dismiss(),             // esc
        _ => return false,
    }
    true
}

/// Close (esc, ✕, Skip, Start): counts as done; quitting mid-tour does not.
fn dismiss() {
    let Some(o) = cur() else { return };
    { let mut st = o.st.borrow_mut(); if st.closing { return; } st.closing = true; }
    prefs::set_onboarding_done(true);
    prefs::set_onboarding_resume(None);
    teardown(&o);
    let w = o.window.clone();
    let block = RcBlock::new(move |ctx: NonNull<NSAnimationContext>| {
        let ctx = unsafe { ctx.as_ref() };
        ctx.setDuration(0.28 * slowmo());
        let a: Retained<NSWindow> = unsafe { msg_send![&*w, animator] };
        a.setAlphaValue(0.0);
    });
    let oc = o.clone();
    let done = RcBlock::new(move || destroy(oc.clone()));
    NSAnimationContext::runAnimationGroup_completionHandler(&block, Some(&done));
}
/// Nothing may keep running once the window is gone.
fn teardown(o: &Onb) {
    leave(o);
    o.st.borrow_mut().token += 1;
    for (c, t) in o.observers.take() { unobserve(&c, &t) }
    glass::ax::unsubscribe(o.ax_sub.replace(0));
    if let Some(m) = o.monitor.take() { unsafe { NSEvent::removeMonitor(&m) } }
    crate::app().shelf.close();
}
fn destroy(o: Rc<Onb>) {
    ONB.with(|x| { let mine = x.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, &o)); if mine { *x.borrow_mut() = None; } });
    if !o.window.isVisible() && o.screen.borrow().is_none() { return; } // already destroyed
    o.window.orderOut(None);
    o.screen.replace(None);
    o.window.setContentView(None);
    o.window.close();
    later(0.0, move || {
        drop(o);
        if cur().is_none() { TARGETS.with(|t| t.borrow_mut().clear()); }
        log("onboarding: closed");
    });
}

// ---- navigation ----

fn go_next(o: &Rc<Onb>) {
    let s = o.st.borrow().step;
    match Step::at(s.i() as i64 + 1) { Some(n) => go(o, n), None => finish(o) }
}
fn go_back(o: &Rc<Onb>) {
    let s = o.st.borrow().step;
    if s.i() > 0 { go(o, STEPS[s.i() - 1]) }
}
fn go(o: &Rc<Onb>, s: Step) {
    let cur_step = o.st.borrow().step;
    if s == cur_step || o.st.borrow().closing { return; }
    leave(o);
    { let mut st = o.st.borrow_mut(); st.token += 1; st.forward = s > cur_step; st.step = s; }
    prepare(o, s);
    let new = build_screen(o, s);
    o.screens.addSubview(&new.root);
    slide_in(&new.root, if s > cur_step { 80.0 } else { -80.0 });
    if let Some(old) = o.screen.replace(Some(new)) { slide_out(old.root) }
    backdrop_step(&o.backdrop, s);
    refresh_bar(o, true);
    enter(o);
}
fn finish(o: &Rc<Onb>) {
    { let mut st = o.st.borrow_mut(); if st.finishing { return; } st.finishing = true; }
    prefs::set_onboarding_done(true);
    celebrate(o);
    later(0.9, || {
        dismiss();
        later(0.45, || crate::app().shelf.show(now())); // the shelf rises once to say hello
    });
}
fn slide_in(v: &NSView, dx: f64) {
    let Some(l) = v.layer() else { return };
    l.addAnimation_forKey(&basic("opacity", &num(0.0), Some(&num(1.0)), 0.25, ease_out()), Some(&ns("o")));
    if !reduce_motion() { l.addAnimation_forKey(&spring("transform", &tv(CATransform3D::new_translation(dx, 0.0, 0.0)), Some(&tv(ident())), 300.0, 30.0), Some(&ns("t"))); }
}
fn slide_out(v: Retained<NSView>) {
    pop_out(&v, 0.0, 0.0, 0.94, 0.0, 0.2);
    later(0.3, move || v.removeFromSuperview());
}

/// State a screen is built from.
fn prepare(o: &Onb, step: Step) {
    let mut st = o.st.borrow_mut();
    st.jumped = false;
    match step {
        Step::Access => { st.ax_granted = false; st.ax = glass::ax::state(); }
        Step::Suggest => { st.tiles_on = false; st.tiles_gen += 1; }
        _ => {}
    }
}
/// Timers / holds a step needs while it is on screen.
fn enter(o: &Rc<Onb>) {
    let (step, token) = { let st = o.st.borrow(); (st.step, st.token) };
    log(format!("onboarding: step {}", step.i()));
    match step {
        Step::Copy => {
            o.st.borrow_mut().baseline = NSPasteboard::generalPasteboard().changeCount();
            let block = RcBlock::new(|_t: NonNull<NSTimer>| if let Some(o) = cur() { poll(&o) });
            let t = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.25, true, &block) };
            t.setTolerance(0.05);
            o.st.borrow_mut().poll = Some(t);
        }
        Step::Shelf => {
            later(30.0, move || if let Some(o) = alive(token) { show_hint(&o) });
            if env("PASTRY_ONB_AUTOSHELF").is_some() { later(1.5, move || if alive(token).is_some() { crate::app().shelf.show(now()) }); }
        }
        Step::Suggest => {
            later(0.45, move || if let Some(o) = alive(token) { set_tiles(&o, true) });
            later(4.0, move || if let Some(o) = alive(token) { // auto-demo once
                let (j, d) = { let st = o.st.borrow(); (st.jumped, st.demoed) };
                if !j && !d { jump(&o, true) }
            });
        }
        Step::Access => { o.st.borrow_mut().holding_ax = true; glass::ax::hold(); }
        _ => {}
    }
}
fn leave(o: &Onb) {
    let (timer, held) = { let mut st = o.st.borrow_mut(); (st.poll.take(), std::mem::take(&mut st.holding_ax)) };
    if let Some(t) = timer { t.invalidate() }
    if held { glass::ax::release() }
}

// ---- bottom bar ----

fn dots_view() -> (Retained<Hook>, Vec<Retained<CALayer>>, Rc<Cell<usize>>) {
    let dots: Vec<Retained<CALayer>> = (0..STEPS.len()).map(|_| CALayer::new()).collect();
    let step = Rc::new(Cell::new(0usize));
    let (d2, s2) = (dots.clone(), step.clone());
    let v = hook(rect((W - 96.0) / 2.0, 24.0 + 16.0 - 3.5, 96.0, 7.0), true, move |v| color_dots(&d2, s2.get(), dark_of(v)));
    if let Some(l) = v.layer() { for d in &dots { d.setCornerRadius(3.5); l.addSublayer(d); } }
    (v, dots, step)
}
fn color_dots(dots: &[Retained<CALayer>], step: usize, dark: bool) {
    for (i, d) in dots.iter().enumerate() {
        let a = if i == step { 0.8 } else if i < step { 0.4 } else { 0.16 };
        d.setBackgroundColor(Some(&ink(dark, a).CGColor()));
    }
}
fn update_dots(o: &Onb, animated: bool) {
    let step = o.st.borrow().step.i();
    o.dot_step.set(step);
    let mut x = 0.0;
    for (i, d) in o.dots.iter().enumerate() {
        let w = if i == step { 26.0 } else { 7.0 };
        let p = pres(d);
        let (pos, b) = (p.position(), p.bounds());
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        d.setFrame(rect(x, 0.0, w, 7.0));
        CATransaction::commit();
        if animated && !reduce_motion() && b.size.width > 0.0 {
            d.addAnimation_forKey(&spring("position", &pt_value(pos), None, 380.0, 26.0), Some(&ns("p")));
            d.addAnimation_forKey(&spring("bounds", &rect_value(b), None, 380.0, 26.0), Some(&ns("b")));
        }
        x += w + 7.0;
    }
    color_dots(&o.dots, step, dark_of(&o.dot_view));
}
fn refresh_bar(o: &Onb, animated: bool) {
    let (step, title, prominent) = {
        let st = o.st.borrow();
        let (t, p) = match st.step {
            Step::Welcome => ("Get started", true),
            Step::Copy => if st.clips.is_empty() { ("Skip", false) } else { ("Next", true) },
            Step::Shelf => if st.shelf_opened { ("Next", true) } else { ("Skip", false) },
            Step::Suggest => ("Next", true),
            Step::Access => if st.ax == Ax::Missing { ("Skip for now", false) } else { ("Next", true) },
            Step::Finish => ("Start using Pastry", true),
        };
        (st.step, t, p)
    };
    let b = &o.primary;
    if b.title().to_string() != title { b.setTitle(&ns(title)); }
    let accent = brand();
    b.setBezelColor(if prominent { Some(&*accent) } else { None });
    b.sizeToFit();
    let s = b.frame().size;
    let w = (s.width + 20.0).max(120.0);
    b.setFrame(rect(W - 28.0 - w, 24.0 + (32.0 - s.height) / 2.0, w, s.height));
    let first = step == Step::Welcome;
    o.back.setEnabled(!first);
    if animated { fade(&o.back, if first { 0.0 } else { 1.0 }, 0.2) } else { o.back.setAlphaValue(if first { 0.0 } else { 1.0 }) }
    o.skip.setHidden(step == Step::Finish);
    update_dots(o, animated);
}

// ---- backdrop: near-neutral base, two huge soft glows drifting very slowly, a vignette ----

fn backdrop(step: Step) -> Backdrop {
    let base = CALayer::new();
    let (g1, g2, vig) = (CAGradientLayer::new(), CAGradientLayer::new(), CAGradientLayer::new());
    let (holder, holder2) = (CALayer::new(), CALayer::new());
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    base.setFrame(rect(0.0, 0.0, W, H));
    for (g, d) in [(&g1, 640.0), (&g2, 560.0)] {
        g.setType(unsafe { kCAGradientLayerRadial });
        g.setBounds(rect(0.0, 0.0, d, d));
        g.setPosition(CGPoint::new(0.0, 0.0));
        g.setStartPoint(CGPoint::new(0.5, 0.5));
        g.setEndPoint(CGPoint::new(1.0, 1.0));
        g.setLocations(Some(&NSArray::from_retained_slice(&[num(0.0), num(0.45), num(1.0)])));
    }
    holder.setPosition(CGPoint::new(W / 2.0 - 170.0 + 14.0 * step.i() as f64, H / 2.0 + 150.0));
    holder.addSublayer(&g1);
    holder2.setPosition(CGPoint::new(W / 2.0 + 200.0, H / 2.0 - 170.0));
    holder2.addSublayer(&g2);
    vig.setType(unsafe { kCAGradientLayerRadial });
    vig.setFrame(rect(W / 2.0 - 520.0, H / 2.0 - 520.0, 1040.0, 1040.0));
    vig.setStartPoint(CGPoint::new(0.5, 0.5));
    vig.setEndPoint(CGPoint::new(1.0, 1.0));
    vig.setLocations(Some(&NSArray::from_retained_slice(&[num(0.0), num(0.423), num(1.0)])));
    CATransaction::commit();
    let (b2, g1c, g2c, vc) = (base.clone(), g1.clone(), g2.clone(), vig.clone());
    let view = hook(rect(0.0, 0.0, W, H), true, move |v| {
        let dark = dark_of(v);
        let set = |g: &CAGradientLayer, cols: [Retained<NSColor>; 3]| unsafe {
            let c: Vec<Retained<AnyObject>> = cols.iter().map(|c| Retained::cast_unchecked::<AnyObject>(c.CGColor())).collect();
            g.setColors(Some(&NSArray::from_retained_slice(&c)));
        };
        b2.setBackgroundColor(Some(&(if dark { rgba(0.085, 0.082, 0.09, 1.0) } else { rgba(0.972, 0.962, 0.952, 1.0) }).CGColor()));
        let (pa, ca) = if dark { (0.12, 0.05) } else { (0.11, 0.10) };
        let pink = |a: f64| rgba(0.91, 0.38, 0.56, a);
        let caramel = |a: f64| rgba(0.93, 0.74, 0.52, a);
        set(&g1c, [pink(pa), pink(pa * 0.45), pink(0.0)]);
        set(&g2c, [caramel(ca), caramel(ca * 0.45), caramel(0.0)]);
        let v_a = if dark { 0.35 } else { 0.07 };
        set(&vc, [black(0.0), black(0.0), black(v_a)]);
        if let Some(l) = v.layer() { l.setCornerRadius(38.0); unsafe { l.setCornerCurve(kCACornerCurveContinuous) }; l.setMasksToBounds(true); }
    });
    view.setAlphaValue(0.9);
    if let Some(l) = view.layer() { l.addSublayer(&base); l.addSublayer(&holder); l.addSublayer(&holder2); l.addSublayer(&vig); }
    if !reduce_motion() {
        for (g, rx, ry, rate) in [(&g1, 60.0, 40.0, 0.05), (&g2, 50.0, 40.0, 0.045)] {
            let k = CAKeyframeAnimation::animationWithKeyPath(Some(&ns("position")));
            let path = unsafe { CGPath::with_ellipse_in_rect(rect(-rx, -ry, 2.0 * rx, 2.0 * ry), std::ptr::null()) };
            k.setPath(Some(&path));
            k.setCalculationMode(unsafe { kCAAnimationPaced });
            k.setDuration(TAU / rate);
            k.setRepeatCount(f32::INFINITY);
            g.addAnimation_forKey(&k, Some(&ns("drift")));
        }
    }
    Backdrop { view, holder }
}
fn backdrop_step(b: &Backdrop, step: Step) {
    let from = pres(&b.holder).position();
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    b.holder.setPosition(CGPoint::new(W / 2.0 - 170.0 + 14.0 * step.i() as f64, H / 2.0 + 150.0));
    CATransaction::commit();
    if !reduce_motion() { b.holder.addAnimation_forKey(&basic("position", &pt_value(from), None, 1.6, ease_in_out()), Some(&ns("step"))); }
}

/// A soft ripple plus a few motes from the centre: one-shot layer animations, removed after 2.5 s.
fn celebrate(o: &Onb) {
    let Some(root) = o.fx.layer() else { return };
    let dark = dark_of(&o.fx);
    let c = CGPoint::new(W / 2.0, H / 2.0);
    let life = 2.4;
    let mut made: Vec<Retained<CALayer>> = vec![];
    let (p0, p1) = (circle(c, 40.0), circle(c, 370.0));
    let ring = CAShapeLayer::new();
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    ring.setFrame(rect(0.0, 0.0, W, H));
    ring.setPath(Some(&p1));
    ring.setFillColor(None);
    ring.setStrokeColor(Some(&ink(dark, 0.16).CGColor()));
    ring.setLineWidth(2.0);
    ring.setOpacity(0.0);
    root.addSublayer(&ring);
    CATransaction::commit();
    let cubic = CAMediaTimingFunction::functionWithControlPoints(0.215, 0.61, 0.355, 1.0);
    for (key, from, to) in [("path", cf_obj(&*p0), cf_obj(&*p1)), ("lineWidth", &*num(12.0) as &AnyObject, &*num(2.0) as &AnyObject), ("opacity", &*num(1.0) as &AnyObject, &*num(0.0) as &AnyObject)] {
        let a = basic(key, from, Some(to), 1.4, ease_out());
        a.setTimingFunction(Some(&cubic));
        ring.addAnimation_forKey(&a, Some(&ns(key)));
    }
    made.push(Retained::into_super(ring));
    let palette = [white(1.0), rgba(0.95, 0.82, 0.66, 1.0), ink(dark, 0.5)];
    let n = if reduce_motion() { 0 } else { 16 };
    for i in 0..n {
        let a = unit(i, 1.0) * TAU;
        let v = 90.0 + unit(i, 2.0) * 230.0;
        let sz = 3.0 + unit(i, 3.0) * 4.0;
        let m = CALayer::new();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        m.setBounds(rect(0.0, 0.0, sz, sz));
        m.setCornerRadius(sz / 2.0);
        m.setBackgroundColor(Some(&palette[i % palette.len()].CGColor()));
        m.setOpacity(0.0);
        root.addSublayer(&m);
        CATransaction::commit();
        let steps = 24;
        let (mut pts, mut ops, mut times) = (vec![], vec![], vec![]);
        for k in 0..=steps {
            let t = life * k as f64 / steps as f64;
            let p = 1.0 - (1.0 - (t / 1.4).min(1.0)).powi(3);
            pts.push(pt_value(CGPoint::new(c.x + a.cos() * v * p * 1.2, c.y - (a.sin() * v * p * 1.2 + 26.0 * t * t))));
            ops.push(num(((life - t) / 0.9).min(1.0) * 0.9));
            times.push(num(k as f64 / steps as f64));
        }
        m.setPosition(CGPoint::new(c.x, c.y));
        for (key, vals) in [("position", objs(pts)), ("opacity", objs(ops))] {
            let k = CAKeyframeAnimation::animationWithKeyPath(Some(&ns(key)));
            unsafe { k.setValues(Some(&vals)) };
            k.setKeyTimes(Some(&NSArray::from_retained_slice(&times)));
            k.setDuration(life);
            k.setSpeed(speed());
            m.addAnimation_forKey(&k, Some(&ns(key)));
        }
        made.push(m);
    }
    later(2.5 * slowmo(), move || for l in made { l.removeFromSuperlayer() });
}

// ---- screens ----

struct Shell { root: Retained<NSView>, stage: Retained<NSView>, title: Retained<NSTextField>, subtitle: Retained<NSTextField>, sub_top: f64, extra_y: f64 }
/// Stage on top, title + subtitle under it; extras go below (`place_extra`).
fn shell(title: &str, subtitle: &str, stage_h: f64) -> Shell {
    let root = plain(rect(0.0, 0.0, W, H));
    let stage = plain(rect(0.0, H - 50.0 - stage_h, W, stage_h));
    root.addSubview(&stage);
    let t = text_label(&title_text(title), false);
    let ty = 50.0 + stage_h + 8.0;
    t.setFrame(rect(30.0, H - ty - 40.0, W - 60.0, 40.0));
    root.addSubview(&t);
    let s = text_label(&sub_text(subtitle), true);
    s.setPreferredMaxLayoutWidth(520.0);
    let sy = ty + 44.0;
    let sh = fit(&s, 520.0).height;
    s.setFrame(rect((W - 520.0) / 2.0, H - sy - sh, 520.0, sh));
    root.addSubview(&s);
    Shell { root, stage, title: t, subtitle: s, sub_top: sy, extra_y: sy + sh + 14.0 }
}
fn place_extra(root: &NSView, v: &NSView, extra_y: f64) {
    let f = v.frame();
    v.setFrameOrigin(NSPoint::new(((W - f.size.width) / 2.0).round(), H - extra_y - f.size.height));
    root.addSubview(v);
}
fn screen(sh: Shell, ui: Ui) -> Screen { Screen { root: sh.root, title: sh.title, subtitle: sh.subtitle, sub_top: sh.sub_top, extra_y: sh.extra_y, ui } }

fn build_screen(o: &Onb, step: Step) -> Screen {
    let token = o.st.borrow().token;
    match step {
        Step::Welcome => welcome_screen(token),
        Step::Copy => { let clips = o.st.borrow().clips.clone(); copy_screen(&clips) }
        Step::Shelf => { let (opened, first) = { let st = o.st.borrow(); (st.shelf_opened, st.clips.first().cloned()) }; shelf_screen(opened, first.as_ref()) }
        Step::Suggest => { let front = o.st.borrow().front.clone(); suggest_screen(&front) }
        Step::Access => { let (ax, live) = { let st = o.st.borrow(); (st.ax, st.ax_granted) }; access_screen(ax, live) }
        Step::Finish => finish_screen(),
    }
}

// 1 Welcome: a glass blob melts into a shelf, cards spring up out of it
fn welcome_screen(token: u64) -> Screen {
    let (t, s) = Step::Welcome.text();
    let sh = shell(t, s, 250.0);
    let (cx, cy) = (W / 2.0, 125.0);
    let goo = goo_view(rect(cx - 130.0, cy - 130.0, 260.0, 260.0));
    sh.stage.addSubview(&goo);
    let (glass_v, _) = glass::surface(rect(cx - 50.0, cy - 50.0, 100.0, 100.0), 50.0, None, None);
    sh.stage.addSubview(&glass_v);
    let samples = [("text", "Meeting notes: ship onboarding Friday", "Notes", "42 chars", "com.apple.Notes"), ("link", "apple.com/macos", "Safari", "Link", "com.apple.Safari"),
                   ("text", "swift build -c release", "Ghostty", "22 chars", "com.mitchellh.ghostty"), ("text", "Order #48213 confirmed", "Mail", "22 chars", "com.apple.mail")];
    let mut cards = vec![];
    for (i, (kind, title, app, meta, bundle)) in samples.iter().enumerate() {
        let v = card_tile(demo_row(-(i as i64) - 1, kind, title, app, meta, bundle), 132.0, None);
        let w = v.frame().size.width;
        v.setFrameOrigin(NSPoint::new(cx + (i as f64 - 2.0) * 120.0 + 98.0 - w / 2.0, cy - 66.0));
        v.setAlphaValue(0.0);
        sh.stage.addSubview(&v);
        cards.push(v);
    }
    let icon = app_icon_view(rect(cx - 38.0, cy - 38.0, 76.0, 76.0), 8.0);
    sh.stage.addSubview(&icon);
    later(0.7, move || {
        if alive(token).is_none() { return; }
        fade(&goo, 0.0, 0.3);
        morph(&glass_v, rect(cx - 325.0, cy - 88.0, 650.0, 176.0), 36.0, 0.6);
        spring_frame(&icon, rect(cx - 268.0 - 32.0, cy - 32.0, 64.0, 64.0), 220.0, 24.0);
        for (i, c) in cards.into_iter().enumerate() {
            later(0.45 + 0.08 * i as f64, move || if alive(token).is_some() { pop_in(&c, 0.0, -110.0, 0.5, 0.0, 260.0, 20.0) });
        }
    });
    screen(sh, Ui::Plain)
}
/// Droplets orbiting the blob before it opens (render-server rotation, no redraws).
fn goo_view(f: NSRect) -> Retained<Hook> {
    let v = hook(f, true, |_| {});
    let Some(l) = v.layer() else { return v };
    let c = CGPoint::new(f.size.width / 2.0, f.size.height / 2.0);
    let col = white(0.55).CGColor();
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    let blob = CALayer::new();
    blob.setBounds(rect(0.0, 0.0, 104.0, 104.0));
    blob.setPosition(c);
    blob.setCornerRadius(52.0);
    blob.setBackgroundColor(Some(&col));
    l.addSublayer(&blob);
    let mut parts = vec![];
    for i in 0..4 {
        let holder = CALayer::new();
        holder.setPosition(c);
        let r = [15.0, 13.0, 17.0, 14.0][i];
        let d = CALayer::new();
        d.setBounds(rect(0.0, 0.0, 2.0 * r, 2.0 * r));
        d.setCornerRadius(r);
        d.setBackgroundColor(Some(&col));
        d.setPosition(CGPoint::new(62.0 + 4.0 * i as f64, 0.0));
        holder.addSublayer(&d);
        holder.setTransform(CATransform3D::new_rotation(i as f64 * 1.7, 0.0, 0.0, 1.0));
        l.addSublayer(&holder);
        parts.push((holder, d));
    }
    CATransaction::commit();
    if !reduce_motion() {
        for (i, (holder, d)) in parts.iter().enumerate() {
            let phase = i as f64 * 1.7;
            let rate = 0.9 + 0.25 * i as f64;
            let a = basic("transform.rotation.z", &num(phase), Some(&num(phase + TAU)), TAU / rate, unsafe { kCAMediaTimingFunctionLinear });
            a.setRepeatCount(f32::INFINITY);
            holder.addAnimation_forKey(&a, Some(&ns("orbit")));
            let b = basic("transform.scale", &num(0.8), Some(&num(1.2)), 0.9 + 0.2 * i as f64, ease_in_out());
            b.setAutoreverses(true);
            b.setRepeatCount(f32::INFINITY);
            d.addAnimation_forKey(&b, Some(&ns("breathe")));
        }
    }
    v
}

// 2 Copy something: real copies (⌘C or the Copy buttons) fly onto a mini shelf
fn copy_screen(clips: &[Clip]) -> Screen {
    let (t, s) = Step::Copy.text();
    let sh = shell(t, s, 250.0);
    let (lp, lc) = glass::surface(rect(38.0, 9.0, 330.0, 232.0), 32.0, None, None);
    sh.stage.addSubview(&lp);
    for k in 0..3usize {
        let y = 148.0 - 56.0 * k as f64;
        let b = button("Copy", Some("doc.on.doc"), false, NSControlSize::Small, 11.5, move || copy_sample(k));
        let bs = b.frame().size;
        b.setFrameOrigin(NSPoint::new(306.0 - bs.width, y + (48.0 - bs.height) / 2.0));
        lc.addSubview(&b);
        let avail = 306.0 - bs.width - 6.0 - 24.0;
        match k {
            0 => {
                let a = styled(SAMPLE_TEXT, &font(13.0, w::medium()), &NSColor::labelColor(), NSTextAlignment::Left, 0.0, 0.0, false);
                let l = selectable(&a, Some(avail - 12.0));
                let ls = fit(&l, avail - 12.0);
                let hl = hook(rect(24.0, y + (48.0 - ls.height - 4.0) / 2.0, ls.width + 12.0, ls.height + 4.0), false, |v| if let Some(l) = v.layer() {
                    l.setBackgroundColor(Some(&NSColor::systemYellowColor().colorWithAlphaComponent(0.3).CGColor()));
                    l.setCornerRadius(6.0);
                });
                l.setFrame(rect(6.0, 2.0, ls.width, ls.height));
                hl.addSubview(&l);
                lc.addSubview(&hl);
            }
            1 => {
                let a = styled("apple.com/macos", &font(13.0, w::regular()), &NSColor::linkColor(), NSTextAlignment::Left, 0.0, 0.0, true);
                let l = selectable(&a, None);
                l.sizeToFit();
                let ls = l.frame().size;
                l.setFrameOrigin(NSPoint::new(24.0, y + (48.0 - ls.height) / 2.0));
                lc.addSubview(&l);
            }
            _ => lc.addSubview(&image_view(rect(24.0, y + 4.0, 64.0, 40.0), &sample_image(), 8.0)),
        }
    }
    let (rp, rc) = glass::surface(rect(392.0, 9.0, 330.0, 232.0), 32.0, None, None);
    sh.stage.addSubview(&rp);
    let (bv, badge_label, badge_ring, badge_check) = badge(clips.len());
    let bw = bv.frame().size.width;
    bv.setFrameOrigin(NSPoint::new(((330.0 - bw) / 2.0).round(), 181.0));
    rc.addSubview(&bv);
    let area = plain(rect(24.0, 21.0, AREA_W, COPY_CARD_H));
    rc.addSubview(&area);
    let cw = card::W * COPY_CARD_H / card::H;
    let placeholder = placeholder(rect((AREA_W - cw) / 2.0, 0.0, cw, COPY_CARD_H));
    area.addSubview(&placeholder);
    if !clips.is_empty() { placeholder.setAlphaValue(0.0); }
    let mut cards = vec![];
    let n = clips.len();
    let x0 = (AREA_W - (cw + 52.0 * n.saturating_sub(1) as f64)) / 2.0;
    for (i, c) in clips.iter().enumerate().rev() { // oldest first, so the newest ends on top
        let v = card_tile(c.row.clone(), COPY_CARD_H, c.image.as_deref());
        v.setFrameOrigin(NSPoint::new(x0 + 52.0 * i as f64, 0.0));
        area.addSubview(&v);
        cards.insert(0, v);
    }
    screen(sh, Ui::Copy { area, placeholder, cards: RefCell::new(cards), badge_label, badge_ring, badge_check })
}
fn selectable(a: &NSAttributedString, wrap_w: Option<f64>) -> Retained<NSTextField> {
    let l = if wrap_w.is_some() { NSTextField::wrappingLabelWithString(&ns(""), mtm()) } else { NSTextField::labelWithString(&ns(""), mtm()) };
    l.setAttributedStringValue(a);
    l.setSelectable(true);
    l.setAllowsEditingTextAttributes(true);
    if let Some(w) = wrap_w { l.setPreferredMaxLayoutWidth(w) }
    l
}
/// "N copied" capsule with a ring that fills on the first copy.
fn badge(n: usize) -> (Retained<NSView>, Retained<NSTextField>, Retained<CAShapeLayer>, Retained<NSImageView>) {
    let mf = NSFont::monospacedDigitSystemFontOfSize_weight(12.0, w::semibold());
    let l = label(&format!("{n} copied"), 12.0, w::semibold(), &NSColor::labelColor());
    l.setFont(Some(&mf));
    l.setWantsLayer(true);
    l.sizeToFit();
    let ls = l.frame().size;
    let lw = ls.width.ceil() + 8.0;
    let (bw, bh) = (12.0 + 18.0 + 6.0 + lw + 10.0, 30.0);
    let (g, c) = glass::surface(rect(0.0, 0.0, bw, bh), bh / 2.0, None, None);
    let (track, prog) = (CAShapeLayer::new(), CAShapeLayer::new());
    let path = unsafe { CGPath::with_ellipse_in_rect(rect(1.0, 1.0, 16.0, 16.0), std::ptr::null()) };
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    for (s, lw) in [(&track, 2.0), (&prog, 2.5)] { s.setPath(Some(&path)); s.setFillColor(None); s.setLineWidth(lw); s.setFrame(rect(0.0, 0.0, 18.0, 18.0)); }
    prog.setLineCap(unsafe { kCALineCapRound });
    prog.setStrokeEnd(if n > 0 { 1.0 } else { 0.0 });
    CATransaction::commit();
    let (t2, p2) = (track.clone(), prog.clone());
    let host = hook(rect(12.0, 6.0, 18.0, 18.0), true, move |v| {
        t2.setStrokeColor(Some(&ink(dark_of(v), 0.2).CGColor()));
        p2.setStrokeColor(Some(&brand().CGColor()));
    });
    if let Some(hl) = host.layer() { hl.addSublayer(&track); hl.addSublayer(&prog); }
    c.addSubview(&host);
    let check = symbol_view("checkmark", 8.0, w::heavy(), Some(&brand()), rect(12.0, 6.0, 18.0, 18.0));
    check.setAlphaValue(if n > 0 { 1.0 } else { 0.0 });
    c.addSubview(&check);
    l.setFrame(rect(36.0, (bh - ls.height) / 2.0, lw, ls.height));
    c.addSubview(&l);
    (g, l, prog, check)
}
fn placeholder(f: NSRect) -> Retained<NSView> {
    let dash = CAShapeLayer::new();
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    dash.setPath(Some(&round_rect_path(rect(0.75, 0.75, f.size.width - 1.5, f.size.height - 1.5), 16.0)));
    dash.setFillColor(None);
    dash.setLineWidth(1.5);
    dash.setLineDashPattern(Some(&NSArray::from_retained_slice(&[num(6.0), num(5.0)])));
    dash.setFrame(rect(0.0, 0.0, f.size.width, f.size.height));
    CATransaction::commit();
    let d2 = dash.clone();
    let v = hook(f, true, move |v| d2.setStrokeColor(Some(&ink(dark_of(v), 0.25).CGColor())));
    if let Some(l) = v.layer() { l.addSublayer(&dash); }
    let icon = symbol_view("arrow.down.doc", 24.0, w::regular(), Some(&NSColor::secondaryLabelColor()), rect(0.0, f.size.height / 2.0 + 2.0, f.size.width, 32.0));
    v.addSubview(&icon);
    pulse(&icon);
    let t = NSTextField::wrappingLabelWithString(&ns("Waiting for\nyour copy…"), mtm());
    t.setFont(Some(&font(12.0, w::medium())));
    t.setTextColor(Some(&NSColor::secondaryLabelColor()));
    t.setAlignment(NSTextAlignment::Center);
    t.setFrame(rect(4.0, f.size.height / 2.0 - 38.0, f.size.width - 8.0, 34.0));
    v.addSubview(&t);
    Retained::into_super(v)
}

fn poll(o: &Rc<Onb>) {
    let pb = NSPasteboard::generalPasteboard();
    let cc = pb.changeCount();
    { let mut st = o.st.borrow_mut(); if st.baseline == cc { return; } st.baseline = cc; }
    if crate::clipboard::should_skip(&crate::clipboard::types(&pb)) { return; }
    let raw = crate::clipboard::read(&pb);
    let token = o.st.borrow().token;
    if raw.other_image.is_some() || !raw.file_urls.is_empty() { // image conversion / file thumbnails off the main thread
        std::thread::spawn(move || {
            let c = objc2::rc::autoreleasepool(|_| crate::clipboard::finish(raw));
            on_main(move || if let (Some(c), Some(o)) = (c, alive(token)) { captured(&o, c) });
        });
    } else if let Some(c) = crate::clipboard::finish(raw) {
        captured(o, c)
    }
}
fn captured(o: &Rc<Onb>, c: crate::clipboard::Clip) {
    if o.st.borrow().step != Step::Copy { return; }
    let image = if c.kind == "image" {
        c.flavors.iter().find(|(u, _)| u == store::T_PNG || u == store::THUMB_UTI).and_then(|(_, d)| NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(d)))
    } else { None };
    {
        let mut st = o.st.borrow_mut();
        st.next_id -= 1;
        let row = Row { id: st.next_id, kind: c.kind, title: c.title, app: st.front.name.clone(), bundle: st.front.bundle.clone(), created: 0.0, pin: None, preview: c.preview, meta: c.meta };
        st.clips.insert(0, Clip { row, image });
        st.clips.truncate(3);
    }
    update_copy(o, true);
    celebrate(o);
    refresh_bar(o, true);
}
fn update_copy(o: &Onb, inserted: bool) {
    let clips = o.st.borrow().clips.clone();
    let scr = o.screen.borrow();
    let Some(Screen { ui: Ui::Copy { area, placeholder, cards, badge_label, badge_ring, badge_check }, .. }) = scr.as_ref() else { return };
    let mut cards = cards.borrow_mut();
    if inserted {
        if let Some(c) = clips.first() {
            let v = card_tile(c.row.clone(), COPY_CARD_H, c.image.as_deref());
            v.setAlphaValue(0.0);
            area.addSubview(&v);
            cards.insert(0, v);
        }
    }
    while cards.len() > 3 {
        if let Some(v) = cards.pop() { fade(&v, 0.0, 0.2); later(0.25, move || v.removeFromSuperview()); }
    }
    let n = cards.len();
    let cw = card::W * COPY_CARD_H / card::H;
    let x0 = (AREA_W - (cw + 52.0 * n.saturating_sub(1) as f64)) / 2.0;
    for (i, v) in cards.iter().enumerate() {
        let f = rect(x0 + 52.0 * i as f64, 0.0, cw, COPY_CARD_H);
        if inserted && i == 0 { v.setFrame(f); pop_in(v, -260.0, 50.0, 0.35, 24.0, 220.0, 20.0) } // flies in from the left with a spin
        else { spring_frame(v, f, 260.0, 24.0) }
    }
    if n > 0 && placeholder.alphaValue() > 0.5 { fade(placeholder, 0.0, 0.2) }
    if let Some(l) = badge_label.layer() {
        let t = CATransition::animation();
        t.setType(unsafe { kCATransitionPush });
        t.setSubtype(Some(unsafe { kCATransitionFromTop }));
        t.setDuration(0.25);
        t.setSpeed(speed());
        l.addAnimation_forKey(&t, Some(&ns("count")));
    }
    badge_label.setStringValue(&ns(&format!("{n} copied")));
    if n > 0 && badge_ring.strokeEnd() < 1.0 {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        badge_ring.setStrokeEnd(1.0);
        CATransaction::commit();
        badge_ring.addAnimation_forKey(&basic("strokeEnd", &num(0.0), Some(&num(1.0)), 0.5, ease_out()), Some(&ns("fill")));
    }
    if n > 0 && badge_check.alphaValue() < 0.5 { pop_in(badge_check, 0.0, 0.0, 0.3, 0.0, 300.0, 14.0) }
}

// 3 Press the hotkey: keycaps press in a loop; the real shelf opening is the success
fn shelf_screen(opened: bool, first: Option<&Clip>) -> Screen {
    let hk = prefs::hot_key().display();
    let (t, s) = Step::Shelf.text();
    let sh = if opened { shell("Got it", GOT_IT, 250.0) } else { shell(&format!("{t}{hk}"), s, 250.0) };
    let (cx, cy) = (W / 2.0, 125.0);
    let caps = caps_view(&hk);
    let cf = caps.frame().size;
    // the capsule fits the shortcut (⇧⌘V is three keys, ⌃⌥⇧⌘V five)
    let pw = (cf.width + 64.0).max(300.0);
    let (glass_v, _) = if opened { glass::surface(rect(cx - 325.0, cy - 98.0, 650.0, 196.0), 36.0, None, None) } else { glass::surface(rect((cx - pw / 2.0).round(), cy - 56.0, pw, 112.0), 40.0, None, None) };
    sh.stage.addSubview(&glass_v);
    caps.setFrameOrigin(NSPoint::new((cx - cf.width / 2.0).round(), (cy - cf.height / 2.0).round()));
    sh.stage.addSubview(&caps);
    if opened { caps.setAlphaValue(0.0); }
    let ch = 160.0;
    let cw = card::W * ch / card::H;
    let row = plain(rect((cx - (4.0 * cw + 36.0) / 2.0).round(), cy - ch / 2.0, 4.0 * cw + 36.0, ch));
    sh.stage.addSubview(&row);
    let mut cards = vec![];
    let rest = [("link", "apple.com/macos", "Safari", "Link", "com.apple.Safari"), ("text", "swift build -c release", "Ghostty", "22 chars", "com.mitchellh.ghostty"),
                ("text", "Order #48213 confirmed", "Mail", "22 chars", "com.apple.mail")];
    for i in 0..4 {
        let v = match (i, first) {
            (0, Some(c)) => card_tile(c.row.clone(), ch, c.image.as_deref()),
            (0, None) => card_tile(demo_row(-11, "text", SAMPLE_TEXT, "Pastry", "44 characters", &bundle_id()), ch, None),
            _ => { let (k, ti, app, meta, b) = rest[i - 1]; card_tile(demo_row(-11 - i as i64, k, ti, app, meta, b), ch, None) }
        };
        v.setFrameOrigin(NSPoint::new(i as f64 * (cw + 12.0), 0.0));
        v.setAlphaValue(if opened { 1.0 } else { 0.0 });
        row.addSubview(&v);
        cards.push(v);
    }
    let hint = button("Open the shelf for me", None, false, NSControlSize::Regular, 13.0, || crate::app().shelf.show(now()));
    hint.setAlphaValue(0.0);
    hint.setHidden(true);
    place_extra(&sh.root, &hint, sh.extra_y);
    screen(sh, Ui::Shelf { glass: glass_v, caps, cards, hint })
}
fn caps_view(hk: &str) -> Retained<NSView> {
    let chars: Vec<char> = hk.chars().collect();
    let n_mods = chars.iter().take_while(|c| "⌃⌥⇧⌘".contains(**c)).count();
    let mut labels: Vec<String> = chars[..n_mods].iter().map(|c| c.to_string()).collect();
    labels.push(chars[n_mods..].iter().collect());
    let f = round_font(26.0, w::semibold());
    let widths: Vec<f64> = labels.iter().map(|l| { let tw = text_width(l, &f).ceil(); if l.chars().count() > 2 { (tw + 20.0).max(58.0) } else { tw.max(58.0) } }).collect();
    let total = widths.iter().sum::<f64>() + 10.0 * (labels.len().saturating_sub(1)) as f64;
    let wrap = plain(rect(0.0, 0.0, total, 68.0));
    let mut x = 0.0;
    for (i, (l, w)) in labels.iter().zip(&widths).enumerate() {
        let cap = hook(rect(x, 5.0, *w, 58.0), true, |v| if let Some(l) = v.layer() {
            let dark = dark_of(v);
            l.setBackgroundColor(Some(&(if dark { rgba(0.17, 0.17, 0.18, 0.8) } else { rgba(1.0, 1.0, 1.0, 0.8) }).CGColor()));
            l.setBorderColor(Some(&ink(dark, 0.12).CGColor()));
            l.setBorderWidth(0.5);
            l.setCornerRadius(16.0);
            unsafe { l.setCornerCurve(kCACornerCurveContinuous) };
            l.setShadowColor(Some(&NSColor::blackColor().CGColor()));
            l.setShadowOpacity(0.22);
            l.setShadowRadius(6.0);
            l.setShadowOffset(NSSize::new(0.0, -5.0));
        });
        let t = label(l, 26.0, w::semibold(), &NSColor::labelColor());
        t.setFont(Some(&f));
        t.setAlignment(NSTextAlignment::Center);
        t.sizeToFit();
        let th = t.frame().size.height;
        t.setFrame(rect(0.0, (58.0 - th) / 2.0, *w, th));
        cap.addSubview(&t);
        wrap.addSubview(&cap);
        press_loop(&cap, i);
        x += w + 10.0;
    }
    wrap
}
/// Each cap presses in turn every 2.6 s: a keyframe loop the render server repeats.
fn press_loop(v: &NSView, i: usize) {
    let Some(l) = v.layer() else { return };
    if reduce_motion() { return; }
    let cyc = 2.6;
    let t0 = 0.25 * i as f64;
    let times = || NSArray::from_retained_slice(&[0.0, t0, t0 + 0.12, t0 + 0.42, cyc].map(|t| num(t / cyc)));
    let down = vx(v, 0.0, -5.0, 0.96, 0.0);
    for (key, vals) in [("transform", objs(vec![tv(ident()), tv(ident()), tv(down), tv(ident()), tv(ident())])), ("shadowOpacity", objs(vec![num(0.22), num(0.22), num(0.0), num(0.22), num(0.22)]))] {
        let k = CAKeyframeAnimation::animationWithKeyPath(Some(&ns(key)));
        unsafe { k.setValues(Some(&vals)) };
        k.setKeyTimes(Some(&times()));
        k.setDuration(cyc);
        k.setRepeatCount(f32::INFINITY);
        k.setSpeed(speed());
        l.addAnimation_forKey(&k, Some(&ns(key)));
    }
}
fn show_hint(o: &Onb) {
    if o.st.borrow().shelf_opened { return; }
    let scr = o.screen.borrow();
    let Some(Screen { ui: Ui::Shelf { hint, .. }, .. }) = scr.as_ref() else { return };
    hint.setHidden(false);
    pop_in(hint, 0.0, 0.0, 0.9, 0.0, 300.0, 22.0);
}
fn shelf_shown(o: &Rc<Onb>) {
    let token = { let mut st = o.st.borrow_mut(); if st.step != Step::Shelf || st.shelf_opened || st.closing { return; } st.shelf_opened = true; st.token };
    open_shelf_ui(o, token);
    celebrate(o);
    refresh_bar(o, true);
    // let them see the real shelf, then hand back to the glass one and move on
    later(1.4, move || if let Some(o) = alive(token) { crate::app().shelf.close(); o.window.makeKeyAndOrderFront(None); });
    later(2.8, move || if let Some(o) = alive(token) { let s = o.st.borrow().step; if s == Step::Shelf { go_next(&o) } });
}
fn open_shelf_ui(o: &Onb, token: u64) {
    let scr = o.screen.borrow();
    let Some(s) = scr.as_ref() else { return };
    let Ui::Shelf { glass: glass_v, caps, cards, hint } = &s.ui else { return };
    let (cx, cy) = (W / 2.0, 125.0);
    morph(glass_v, rect(cx - 325.0, cy - 98.0, 650.0, 196.0), 36.0, 0.65);
    pop_out(caps, 0.0, 0.0, 0.6, 0.0, 0.25);
    let caps2 = caps.clone();
    later(0.3, move || for c in caps2.subviews().iter() { if let Some(l) = c.layer() { l.removeAllAnimations() } }); // stop the press loop
    for (i, c) in cards.iter().enumerate() {
        let c = c.clone();
        later(0.25 + 0.09 * i as f64, move || if alive(token).is_some() { pop_in(&c, -160.0, -20.0, 0.6, 0.0, 280.0, 18.0) });
    }
    crossfade_text(&s.title);
    s.title.setAttributedStringValue(&title_text("Got it"));
    crossfade_text(&s.subtitle);
    s.subtitle.setAttributedStringValue(&sub_text(GOT_IT));
    let h = fit(&s.subtitle, 520.0).height;
    s.subtitle.setFrame(rect((W - 520.0) / 2.0, H - s.sub_top - h, 520.0, h));
    if !hint.isHidden() { fade(hint, 0.0, 0.2) }
}

// 4 Smart suggestions: three tiles behind a divider; ⇧→ moves the ring onto them
fn suggestions(bundle: &str) -> [(&'static str, &'static str, &'static str); 3] {
    use crate::suggest::Cat;
    match crate::suggest::category(bundle, "") {
        Cat::Browser => [("link", "Link", "apple.com/macos"), ("text.quote", "Quote", "“Simple is hard.”"), ("doc.plaintext", "Plain text", "Pasted without styling")],
        Cat::Code => [("curlybraces", "Snippet", "func fetch() async"), ("exclamationmark.triangle", "Error", "Cannot find 'x' in scope"), ("terminal", "Command", "swift build -c release")],
        Cat::Terminal => [("terminal", "Command", "git rebase -i HEAD~3"), ("link", "Repo URL", "github.com/you/app"), ("key", "Path", "~/Code/paste-re")],
        Cat::Mail | Cat::Chat => [("envelope", "Address", "jane@acme.com"), ("text.bubble", "Reply", "Sounds good, I'll take a look"), ("link", "Link", "Meeting notes")],
        Cat::Design => [("photo", "Screenshot", "1440 × 900"), ("paintpalette", "Color", "#FF7A59"), ("textformat", "Heading", "Hello, world")],
        _ => [("doc.text", "Notes", "Meeting notes: Friday"), ("link", "Link", "apple.com/macos"), ("photo", "Image", "Screenshot 14.02")],
    }
}
fn suggest_screen(front: &Front) -> Screen {
    let (t, s) = Step::Suggest.text();
    let sh = shell(t, s, 250.0);
    let (g, gc) = glass::surface(rect(35.0, 27.0, 690.0, 196.0), 36.0, None, None);
    sh.stage.addSubview(&g);
    let sc = 0.36;
    let (cw, ch) = (card::W * sc, card::H * sc);
    let cy = 91.0;
    let hist = [("text", "Draft intro", "com.apple.Notes"), ("link", "apple.com", "com.apple.Safari"), ("text", "Order #48213", "com.apple.mail")];
    for (i, (k, title, b)) in hist.iter().enumerate() {
        let v = card_tile(demo_row(-21 - i as i64, k, title, "", "", b), ch, None);
        v.setFrameOrigin(NSPoint::new(24.0 + i as f64 * (cw + 8.0), cy - ch / 2.0));
        v.setAlphaValue(0.55);
        gc.addSubview(&v);
    }
    let hist0 = rect(24.0 + card::INSET * sc, cy - ch / 2.0 + card::INSET * sc, cw - 2.0 * card::INSET * sc, ch - 2.0 * card::INSET * sc);
    let dx = 24.0 + 3.0 * cw + 16.0 + 12.0;
    let divider = hook(rect(dx, cy - 59.0, 1.5, 118.0), true, |v| if let Some(l) = v.layer() { l.setBackgroundColor(Some(&ink(dark_of(v), 0.18).CGColor())); l.setCornerRadius(0.75); });
    gc.addSubview(&divider);
    let data = suggestions(&front.bundle);
    let (mut tiles, mut tile_views) = (vec![], vec![]);
    for (j, d) in data.iter().enumerate() {
        let wrap = plain(rect(dx + 1.5 + 12.0 + j as f64 * 120.0, cy - 67.0, 110.0, 134.0));
        let tile = SugTile::new(rect(0.0, 0.0, 110.0, 134.0), *d);
        wrap.addSubview(&tile);
        if let Some(l) = wrap.layer() {
            l.setShadowColor(Some(&NSColor::blackColor().CGColor()));
            l.setShadowOpacity(0.18); l.setShadowRadius(10.0); l.setShadowOffset(NSSize::new(0.0, -5.0));
            l.setShadowPath(Some(&round_rect_path(rect(0.0, 0.0, 110.0, 134.0), 18.0)));
        }
        wrap.setAlphaValue(0.0);
        gc.addSubview(&wrap);
        tiles.push(wrap);
        tile_views.push(tile);
    }
    let ring = hook(hist0, true, |v| if let Some(l) = v.layer() { l.setBorderColor(Some(&ink(dark_of(v), 0.8).CGColor())); l.setBorderWidth(2.5); unsafe { l.setCornerCurve(kCACornerCurveContinuous) }; });
    set_corner(&ring, 8.5, false);
    gc.addSubview(&ring);
    let sparkle = round_button("sparkle", 15.0, w::semibold(), "Turn suggestions on or off", || if let Some(o) = cur() { let on = !o.st.borrow().tiles_on; set_tiles(&o, on) });
    sparkle.setFrame(rect(690.0 - 12.0 - 32.0, 196.0 - 12.0 - 32.0, 32.0, 32.0));
    gc.addSubview(&sparkle);
    let picked = picked_view(front, false);
    place_extra(&sh.root, &picked, sh.extra_y);
    screen(sh, Ui::Suggest { ring, hist0, tiles, tile_views, sparkle, picked: RefCell::new(picked) })
}
fn mini_key(s: &str) -> Retained<NSView> {
    let f = round_font(13.0, w::semibold());
    let w = (text_width(s, &f).ceil() + 10.0).max(26.0);
    let v = hook(rect(0.0, 0.0, w, 26.0), true, |v| if let Some(l) = v.layer() {
        let dark = dark_of(v);
        l.setBackgroundColor(Some(&ink(dark, 0.08).CGColor()));
        l.setBorderColor(Some(&ink(dark, 0.18).CGColor()));
        l.setBorderWidth(0.5);
        l.setCornerRadius(7.0);
    });
    let t = label(s, 13.0, w::semibold(), &NSColor::labelColor());
    t.setFont(Some(&f));
    t.setAlignment(NSTextAlignment::Center);
    t.sizeToFit();
    let th = t.frame().size.height;
    t.setFrame(rect(0.0, (26.0 - th) / 2.0, w, th));
    v.addSubview(&t);
    Retained::into_super(v)
}
/// "Picked for <app>" plus the ⇧→ hint.
fn picked_view(front: &Front, jumped: bool) -> Retained<NSView> {
    let h = 40.0;
    let mut items: Vec<(Retained<NSView>, f64)> = vec![]; // view, gap before it
    if let Some(i) = &front.icon {
        let iv = NSImageView::imageViewWithImage(i, mtm());
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        iv.setFrame(rect(0.0, 0.0, 20.0, 20.0));
        items.push((Retained::into_super(Retained::into_super(iv)), 0.0));
    }
    let name = label(&format!("Picked for {}", front.name), 13.0, w::semibold(), &NSColor::labelColor());
    name.sizeToFit();
    items.push((Retained::into_super(Retained::into_super(name)), 10.0));
    let div = hook(rect(0.0, 0.0, 1.0, 16.0), true, |v| if let Some(l) = v.layer() { l.setBackgroundColor(Some(&ink(dark_of(v), 0.2).CGColor())); });
    items.push((Retained::into_super(div), 10.0));
    items.push((mini_key("⇧"), 10.0));
    items.push((mini_key(if jumped { "←" } else { "→" }), 4.0));
    let hint = label(if jumped { "Press ⇧← to go back to history" } else { "Press ⇧→ to jump to suggestions" }, 12.5, w::regular(), &NSColor::secondaryLabelColor());
    hint.sizeToFit();
    items.push((Retained::into_super(Retained::into_super(hint)), 10.0));
    if items.first().is_some_and(|(_, g)| *g > 0.0) { items[0].1 = 0.0; }
    let width = 14.0 + items.iter().map(|(v, g)| v.frame().size.width + g).sum::<f64>() + 14.0;
    let (g, c) = glass::surface(rect(0.0, 0.0, width.ceil(), h), h / 2.0, None, None);
    let mut x = 14.0;
    for (v, gap) in items {
        x += gap;
        let s = v.frame().size;
        v.setFrameOrigin(NSPoint::new(x, ((h - s.height) / 2.0).round()));
        c.addSubview(&v);
        x += s.width;
    }
    g
}
fn suggest_parts(o: &Onb) -> Option<(Retained<Hook>, NSRect, Vec<Retained<NSView>>, Retained<NSButton>)> {
    let s = o.screen.borrow();
    match s.as_ref().map(|s| &s.ui) {
        Some(Ui::Suggest { ring, hist0, tiles, sparkle, .. }) => Some((ring.clone(), *hist0, tiles.clone(), sparkle.clone())),
        _ => None,
    }
}
fn set_tiles(o: &Rc<Onb>, on: bool) {
    let Some((_, _, tiles, sparkle)) = suggest_parts(o) else { return };
    let gen = { let mut st = o.st.borrow_mut(); st.tiles_on = on; st.tiles_gen += 1; st.tiles_gen };
    sparkle.setImage(symbol(if on { "sparkles" } else { "sparkle" }, 15.0, w::semibold(), None).as_deref());
    bounce(&sparkle);
    for (j, t) in tiles.into_iter().enumerate() {
        let delay = 0.08 * (if on { j } else { 2 - j }) as f64;
        let dx = 150.0 - 30.0 * j as f64;
        later(delay, move || {
            if !cur().is_some_and(|o| o.st.borrow().tiles_gen == gen) { return; }
            if on { pop_in(&t, dx, 110.0, 0.1, 0.0, 260.0, 19.0) } else { pop_out(&t, dx, 110.0, 0.1, 0.0, 0.25) }
        });
    }
    update_ring(o);
}
fn update_ring(o: &Onb) {
    let Some((ring, hist0, tiles, _)) = suggest_parts(o) else { return };
    let (jumped, on) = { let st = o.st.borrow(); (st.jumped, st.tiles_on) };
    if jumped && !on { fade(&ring, 0.0, 0.15); return; }
    let (f, r) = if jumped { (tiles[0].frame(), 18.0) } else { (hist0, 8.5) };
    if ring.alphaValue() < 0.5 {
        ring.setFrame(f);
        set_corner(&ring, r, false);
        fade(&ring, 1.0, 0.2);
    } else {
        spring_frame(&ring, f, 300.0, 26.0);
        set_corner(&ring, r, true);
    }
}
/// ⇧→ / ⇧← on the suggestions step (and the one-time auto demo).
fn jump(o: &Rc<Onb>, to: bool) {
    { let mut st = o.st.borrow_mut(); if st.step != Step::Suggest { return; } st.demoed = true; st.jumped = to; }
    update_ring(o);
    replace_picked(o);
}
fn replace_picked(o: &Onb) {
    let (front, jumped) = { let st = o.st.borrow(); (st.front.clone(), st.jumped) };
    let scr = o.screen.borrow();
    let Some(s) = scr.as_ref() else { return };
    let Ui::Suggest { picked, .. } = &s.ui else { return };
    let new = picked_view(&front, jumped);
    place_extra(&s.root, &new, s.extra_y);
    new.setAlphaValue(0.0);
    fade(&new, 1.0, 0.2);
    let old = picked.replace(new);
    fade(&old, 0.0, 0.15);
    later(0.2, move || old.removeFromSuperview());
}
fn front_changed(o: &Rc<Onb>, app: &NSRunningApplication) {
    if app.processIdentifier() == std::process::id() as i32 || app.activationPolicy() != NSApplicationActivationPolicy::Regular { return; }
    let f = front_of(app);
    let step = { let mut st = o.st.borrow_mut(); st.front = f; st.step };
    if step != Step::Suggest { return; }
    let bundle = o.st.borrow().front.bundle.clone();
    {
        let scr = o.screen.borrow();
        if let Some(Screen { ui: Ui::Suggest { tile_views, .. }, .. }) = scr.as_ref() {
            for (t, d) in tile_views.iter().zip(suggestions(&bundle)) { t.set(d) }
        }
    }
    replace_picked(o);
}

// 5 Accessibility: a padlock in a glass well that springs open when the grant lands
fn access_screen(ax: Ax, live: bool) -> Screen {
    let (t, s) = Step::Access.text();
    let sh = shell(t, s, 250.0);
    let (cx, cy) = (W / 2.0, 125.0);
    let granted = live || ax != Ax::Missing;
    let (r1, r2) = (CAShapeLayer::new(), CAShapeLayer::new());
    let path = circle(CGPoint::new(70.0, 70.0), 70.0);
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    for r in [&r1, &r2] { r.setBounds(rect(0.0, 0.0, 140.0, 140.0)); r.setPosition(CGPoint::new(cx, cy)); r.setPath(Some(&path)); r.setFillColor(None); r.setLineWidth(2.0); r.setOpacity(0.0); }
    CATransaction::commit();
    let (a1, a2) = (r1.clone(), r2.clone());
    let ring_host = hook(rect(0.0, 0.0, W, 250.0), true, move |v| { let c = ink(dark_of(v), 0.18).CGColor(); a1.setStrokeColor(Some(&c)); a2.setStrokeColor(Some(&c)); });
    if let Some(l) = ring_host.layer() { l.addSublayer(&r1); l.addSublayer(&r2); }
    if !reduce_motion() { // a slow pulse every 2 s so the screen never looks frozen
        for (i, r) in [&r1, &r2].iter().enumerate() {
            for (key, from, to) in [("transform.scale", 1.0, 290.0 / 140.0), ("opacity", 1.0, 0.0)] {
                let a = basic(key, &num(from), Some(&num(to)), 2.0, unsafe { kCAMediaTimingFunctionLinear });
                a.setRepeatCount(f32::INFINITY);
                a.setTimeOffset(i as f64);
                r.addAnimation_forKey(&a, Some(&ns(key)));
            }
        }
    }
    ring_host.setAlphaValue(if granted { 0.0 } else { 1.0 });
    sh.stage.addSubview(&ring_host);
    let gl = CAGradientLayer::new();
    let gl2 = gl.clone();
    let glow = hook(rect(cx - 105.0, cy - 105.0, 210.0, 210.0), true, move |v| unsafe {
        let d = dark_of(v);
        let c: Vec<Retained<AnyObject>> = [ink(d, 0.1), ink(d, 0.0)].iter().map(|c| Retained::cast_unchecked::<AnyObject>(c.CGColor())).collect();
        gl2.setColors(Some(&NSArray::from_retained_slice(&c)));
    });
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    gl.setType(unsafe { kCAGradientLayerRadial });
    gl.setFrame(rect(0.0, 0.0, 210.0, 210.0));
    gl.setStartPoint(CGPoint::new(0.5, 0.5));
    gl.setEndPoint(CGPoint::new(1.0, 1.0));
    CATransaction::commit();
    if let Some(l) = glow.layer() { l.addSublayer(&gl); }
    glow.setAlphaValue(if granted { 1.0 } else { 0.0 });
    sh.stage.addSubview(&glow);
    let (lg, lc) = glass::surface(rect(cx - 70.0, cy - 70.0, 140.0, 140.0), 70.0, None, None);
    let lock = symbol_view(if granted { "lock.open.fill" } else { "lock.fill" }, 54.0, w::medium(), Some(&NSColor::labelColor()), rect(0.0, 0.0, 140.0, 140.0));
    lc.addSubview(&lock);
    sh.stage.addSubview(&lg);
    let check = hook(rect(cx + 52.0 - 21.0, cy - 50.0 - 21.0, 42.0, 42.0), true, |v| if let Some(l) = v.layer() { l.setBackgroundColor(Some(&NSColor::whiteColor().CGColor())); l.setCornerRadius(21.0); });
    let ci = NSImageView::imageViewWithImage(&palette_symbol("checkmark.circle.fill", 34.0, w::regular(), &[&NSColor::whiteColor(), &brand()]).unwrap_or_else(NSImage::new), mtm());
    ci.setImageScaling(NSImageScaling::ScaleNone);
    ci.setFrame(rect(0.0, 0.0, 42.0, 42.0));
    check.addSubview(&ci);
    check.setAlphaValue(if granted { 1.0 } else { 0.0 });
    sh.stage.addSubview(&check);
    let actions = actions_view(ax, live);
    place_extra(&sh.root, &actions, sh.extra_y);
    screen(sh, Ui::Access { ring_host, glow, lock, lock_open: Cell::new(granted), check, actions: RefCell::new(actions), kind: Cell::new((ax, live)) })
}
fn actions_view(ax: Ax, live: bool) -> Retained<NSView> {
    let small = |s: &str| { let l = label(s, 12.0, w::regular(), &NSColor::secondaryLabelColor()); l.sizeToFit(); l };
    let stack = |top: Retained<NSView>, bottom: Option<Retained<NSView>>| {
        let (ts, bs) = (top.frame().size, bottom.as_ref().map(|b| b.frame().size).unwrap_or(NSSize::new(0.0, 0.0)));
        let gap = if bottom.is_some() { 8.0 } else { 0.0 };
        let w = ts.width.max(bs.width);
        let v = plain(rect(0.0, 0.0, w.ceil(), (ts.height + gap + bs.height).ceil()));
        top.setFrameOrigin(NSPoint::new(((w - ts.width) / 2.0).round(), bs.height + gap));
        v.addSubview(&top);
        if let Some(b) = bottom { b.setFrameOrigin(NSPoint::new(((w - bs.width) / 2.0).round(), 0.0)); v.addSubview(&b); }
        v
    };
    match ax {
        Ax::Missing => {
            let b = button("Open System Settings", Some("gearshape"), true, NSControlSize::Large, 14.0, glass::ax::open_settings);
            let spin = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(mtm()), rect(0.0, 0.0, 16.0, 16.0));
            spin.setStyle(NSProgressIndicatorStyle::Spinning);
            spin.setControlSize(NSControlSize::Small);
            unsafe { spin.startAnimation(None) };
            let t = small("Waiting for permission. Skipping is fine: copying and browsing still work, pasting waits.");
            let ts = t.frame().size;
            let row = plain(rect(0.0, 0.0, 16.0 + 6.0 + ts.width, ts.height.max(16.0)));
            spin.setFrameOrigin(NSPoint::new(0.0, ((row.frame().size.height - 16.0) / 2.0).round()));
            t.setFrameOrigin(NSPoint::new(22.0, ((row.frame().size.height - ts.height) / 2.0).round()));
            row.addSubview(&spin);
            row.addSubview(&t);
            stack(Retained::into_super(Retained::into_super(b)), Some(row))
        }
        Ax::Stale => {
            let b = button("Relaunch Pastry", Some("arrow.clockwise"), true, NSControlSize::Large, 14.0, relaunch);
            let t = small("Granted. Relaunch once so pasting can start; this tour resumes here.");
            stack(Retained::into_super(Retained::into_super(b)), Some(Retained::into_super(Retained::into_super(t))))
        }
        Ax::Trusted => {
            let l = label(if live { "Granted. Pasting is ready." } else { "Already granted. Pasting is ready." }, 14.0, w::semibold(), &NSColor::labelColor());
            l.sizeToFit();
            stack(Retained::into_super(Retained::into_super(l)), None)
        }
    }
}
fn relaunch() {
    prefs::set_onboarding_resume(Some(Step::Access.i() as i64)); // the tour resumes on this step
    glass::ax::relaunch();
}
fn ax_changed(o: &Rc<Onb>) {
    let (was, now_ax, token) = {
        let mut st = o.st.borrow_mut();
        if st.step != Step::Access || st.closing { return; }
        let was = st.ax;
        st.ax = glass::ax::state();
        (was, st.ax, st.token)
    };
    let grant = was == Ax::Missing && now_ax != Ax::Missing;
    if grant { o.st.borrow_mut().ax_granted = true; }
    update_access(o);
    refresh_bar(o, true);
    if grant {
        celebrate(o);
        // a Stale grant still needs the Relaunch button: only a usable grant moves on by itself
        if now_ax != Ax::Trusted { return; }
        later(1.6, move || if let Some(o) = alive(token) { let s = o.st.borrow().step; if s == Step::Access { go_next(&o) } });
    }
}
fn update_access(o: &Onb) {
    let (ax, live) = { let st = o.st.borrow(); (st.ax, st.ax_granted) };
    let granted = live || ax != Ax::Missing;
    let scr = o.screen.borrow();
    let Some(s) = scr.as_ref() else { return };
    let Ui::Access { ring_host, glow, lock, lock_open, check, actions, kind } = &s.ui else { return };
    if granted {
        fade(ring_host, 0.0, 0.3);
        fade(glow, 1.0, 0.5);
        if !lock_open.replace(true) {
            if let Some(l) = lock.layer() { let t = CATransition::animation(); t.setDuration(0.2); t.setSpeed(speed()); l.addAnimation_forKey(&t, Some(&ns("swap"))); }
            lock.setImage(symbol("lock.open.fill", 54.0, w::medium(), Some(&NSColor::labelColor())).as_deref());
            bounce(lock);
        }
        if check.alphaValue() < 0.5 { pop_in(check, 0.0, 0.0, 0.1, 0.0, 300.0, 16.0) }
    }
    if kind.get() != (ax, live) {
        kind.set((ax, live));
        let new = actions_view(ax, live);
        place_extra(&s.root, &new, s.extra_y);
        new.setAlphaValue(0.0);
        fade(&new, 1.0, 0.25);
        let old = actions.replace(new);
        fade(&old, 0.0, 0.15);
        later(0.2, move || old.removeFromSuperview());
    }
}

// 6 Finish: the icon bobs while glass bubbles orbit it; launch-at-login switch
fn finish_screen() -> Screen {
    let (t, s) = Step::Finish.text();
    let sh = shell(t, s, 200.0);
    let (cx, cy) = (W / 2.0, 100.0);
    for (i, name) in ["sparkle", "doc.on.clipboard", "link", "photo", "pin.fill"].iter().enumerate() {
        let (g, c) = glass::surface(rect(0.0, 0.0, 38.0, 38.0), 19.0, None, None);
        let col = if i == 0 { NSColor::whiteColor() } else { NSColor::labelColor().colorWithAlphaComponent(0.7) };
        c.addSubview(&symbol_view(name, 15.0, w::semibold(), Some(&col), rect(0.0, 0.0, 38.0, 38.0)));
        sh.stage.addSubview(&g);
        orbit(&g, i, cx, cy);
    }
    let icon = app_icon_view(rect(cx - 64.0, cy - 64.0, 128.0, 128.0), 14.0);
    sh.stage.addSubview(&icon);
    if let (Some(l), false) = (icon.layer(), reduce_motion()) {
        let a = basic("transform.translation.y", &num(-3.0), Some(&num(3.0)), 2.1, ease_in_out());
        a.setAutoreverses(true);
        a.setRepeatCount(f32::INFINITY);
        l.addAnimation_forKey(&a, Some(&ns("bob")));
    }
    let (cap_w, cap_h) = (330.0, 44.0);
    let wrap = plain(rect(0.0, 0.0, cap_w, cap_h + 4.0 + 16.0));
    let (g, c) = glass::surface(rect(0.0, 20.0, cap_w, cap_h), cap_h / 2.0, None, None);
    wrap.addSubview(&g);
    let l = label("Launch Pastry at login", 14.0, w::semibold(), &NSColor::labelColor());
    l.sizeToFit();
    let ls = l.frame().size;
    l.setFrameOrigin(NSPoint::new(18.0, ((cap_h - ls.height) / 2.0).round()));
    c.addSubview(&l);
    let sw = NSSwitch::initWithFrame(NSSwitch::alloc(mtm()), rect(0.0, 0.0, 40.0, 24.0));
    sw.sizeToFit();
    sw.setState(if crate::login::enabled() { NSControlStateValueOn } else { NSControlStateValueOff });
    let ss = sw.frame().size;
    sw.setFrameOrigin(NSPoint::new(cap_w - 18.0 - ss.width, ((cap_h - ss.height) / 2.0).round()));
    let s2 = sw.clone();
    act(&sw, move || {
        if let Err(e) = crate::login::set(s2.state() == NSControlStateValueOn) { log(format!("onboarding login item: {e}")) }
        s2.setState(if crate::login::enabled() { NSControlStateValueOn } else { NSControlStateValueOff });
    });
    c.addSubview(&sw);
    let note = label("Change anytime in Settings > General.", 11.5, w::regular(), &NSColor::secondaryLabelColor());
    note.setAlignment(NSTextAlignment::Center);
    note.setFrame(rect(0.0, 0.0, cap_w, 16.0));
    wrap.addSubview(&note);
    place_extra(&sh.root, &wrap, sh.extra_y);
    screen(sh, Ui::Plain)
}
/// Circle along an ellipse around the icon: a paced keyframe loop, phase-shifted per bubble.
fn orbit(v: &NSView, i: usize, cx: f64, cy: f64) {
    let (rx, ry) = (170.0, 85.0);
    let a = i as f64 * TAU / 5.0;
    v.setFrameOrigin(NSPoint::new(cx + a.cos() * rx - 19.0, cy + a.sin() * ry - 19.0));
    if reduce_motion() { return; }
    let Some(l) = v.layer() else { return };
    let period = TAU / 0.35;
    let k = CAKeyframeAnimation::animationWithKeyPath(Some(&ns("position")));
    let path = unsafe { CGPath::with_ellipse_in_rect(rect(cx - rx - 19.0, cy - ry - 19.0, 2.0 * rx, 2.0 * ry), std::ptr::null()) };
    k.setPath(Some(&path));
    k.setCalculationMode(unsafe { kCAAnimationPaced });
    k.setDuration(period);
    k.setRepeatCount(f32::INFINITY);
    k.setTimeOffset(period * i as f64 / 5.0);
    k.setSpeed(speed());
    l.addAnimation_forKey(&k, Some(&ns("orbit")));
}

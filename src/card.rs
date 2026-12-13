//! One clipboard card. Layer-backed: it draws once per content change; hover / press springs and the selection ring run
//! on Core Animation, so moving the selection or hovering never redraws.
use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::*;
use objc2_core_foundation::CGPoint;
use objc2_foundation::*;
use objc2_quartz_core::*;

use crate::store::Row;
use crate::util::*;
use crate::visual;

pub const W: f64 = 232.0;
pub const H: f64 = 264.0;
pub const STEP: f64 = 234.0; // card + 2pt gap
pub const INSET: f64 = 5.0;
pub const RADIUS: f64 = 22.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot { History(usize), Side(usize), Demo }

pub struct CardIvars {
    pub row: RefCell<Row>,
    pub slot: Cell<Slot>,
    pub pick: Cell<Option<usize>>, // 1-based order in a ⌘-click multi-selection
    hovered: Cell<bool>,
    pressed: Cell<bool>,
    had_thumb: Cell<bool>,
    /// "⌘N" lives in its own tiny label so a card that only moves (a new copy shifts every index) never redraws
    hint: RefCell<Option<Retained<NSTextField>>>,
    /// the "5 min ago" text last drawn, so an open shelf never shows stale times
    drawn_ago: RefCell<String>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryCard"]
    #[ivars = CardIvars]
    pub struct CardView;
    impl CardView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool { true }
        /// The whole tile is one target (the ⌘N label inside must not swallow clicks).
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, p: NSPoint) -> Option<Retained<NSView>> {
            let f = self.frame();
            let inside = p.x >= f.origin.x && p.x < f.origin.x + f.size.width && p.y >= f.origin.y && p.y < f.origin.y + f.size.height;
            if inside && !self.isHidden() { Some(Retained::into_super(self.retain())) } else { None }
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            if self.ivars().slot.get() == Slot::Demo { return; }
            self.ivars().pressed.set(true); self.spring();
            crate::shelf::card_click(self, e.clickCount(), e.modifierFlags());
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _e: &NSEvent) { self.ivars().pressed.set(false); self.spring(); }
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _e: &NSEvent) { self.ivars().hovered.set(true); self.spring(); }
        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _e: &NSEvent) { self.ivars().hovered.set(false); self.ivars().pressed.set(false); self.spring(); }
        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, _e: &NSEvent) -> Option<Retained<NSMenu>> {
            if self.ivars().slot.get() == Slot::Demo { None } else { crate::menu::card_menu(self) }
        }
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _r: NSRect) {
            let t = now();
            self.draw();
            if trace() { log(format!("TRACE card {} draw {:.2}ms", self.id(), (now() - t) * 1000.0)); }
        }
    }
);

impl CardView {
    pub fn new(row: Row, slot: Slot) -> Retained<Self> {
        let this = Self::alloc(mtm()).set_ivars(CardIvars { row: RefCell::new(row), slot: Cell::new(slot), pick: Cell::new(None),
                                                            hovered: Cell::new(false), pressed: Cell::new(false), had_thumb: Cell::new(false),
                                                            hint: RefCell::new(None), drawn_ago: RefCell::new(String::new()) });
        let v: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, W, H)] };
        v.setWantsLayer(true);
        v.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::OnSetNeedsDisplay);
        if slot != Slot::Demo {
            let opts = NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveAlways | NSTrackingAreaOptions::InVisibleRect;
            let ta = unsafe { NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), NSRect::ZERO, opts, Some(&v as &AnyObject), None) };
            v.addTrackingArea(&ta);
            let hint = label("", 10.0, w::medium(), &NSColor::tertiaryLabelColor());
            hint.setAlignment(NSTextAlignment::Right);
            // the label's cell pads text by 2pt; this lands it where the card drew it before
            hint.setFrame(rect(W - INSET - 42.0, H - INSET - 22.0, 34.0, 15.0));
            v.addSubview(&hint);
            *v.ivars().hint.borrow_mut() = Some(hint);
            v.sync_hint();
        }
        v
    }
    fn sync_hint(&self) {
        let iv = self.ivars();
        let Some(h) = iv.hint.borrow().clone() else { return };
        match (iv.slot.get(), iv.pick.get()) {
            (Slot::History(i), None) if i < 9 => { h.setStringValue(&ns(&format!("⌘{}", i + 1))); h.setHidden(false); }
            _ => h.setHidden(true),
        }
    }
    pub fn row(&self) -> Row { self.ivars().row.borrow().clone() }
    pub fn id(&self) -> i64 { self.ivars().row.borrow().id }
    pub fn slot(&self) -> Slot { self.ivars().slot.get() }
    /// Point this (possibly recycled) view at a row; redraws only when something visible changed.
    pub fn configure(&self, row: &Row, slot: Slot, pick: Option<usize>) {
        let iv = self.ivars();
        let demo_changed = (iv.slot.get() == Slot::Demo) != (slot == Slot::Demo);
        let stale_ago = slot != Slot::Demo && *iv.drawn_ago.borrow() != visual::ago(row.created);
        let redraw = *iv.row.borrow() != *row || iv.pick.get() != pick || demo_changed || stale_ago;
        if iv.slot.get() != slot || iv.pick.get() != pick { iv.slot.set(slot); iv.pick.set(pick); self.sync_hint(); }
        if !redraw { return; }
        if iv.row.borrow().id != row.id { iv.had_thumb.set(false); }
        *iv.row.borrow_mut() = row.clone();
        self.setNeedsDisplay(true);
    }
    pub fn set_pick(&self, pick: Option<usize>) {
        if self.ivars().pick.replace(pick) != pick { self.sync_hint(); self.setNeedsDisplay(true); }
    }
    /// A thumbnail landed: cross-fade it in.
    pub fn thumb_arrived(&self) {
        if let Some(l) = self.layer() {
            let t = CATransition::animation();
            t.setDuration(0.18 * slowmo());
            l.addAnimation_forKey(&t, Some(&ns("thumb")));
        }
        self.setNeedsDisplay(true);
    }
    pub fn hover_scale(&self) -> f64 {
        let iv = self.ivars();
        if iv.pressed.get() { 0.97 } else if iv.hovered.get() { 1.025 } else { 1.0 }
    }

    /// Springy hover / press: scale about the centre whatever the layer's anchor point is.
    fn spring(&self) {
        let Some(l) = self.layer() else { return };
        let s = self.hover_scale();
        let t = scale_about_center(&l, self.bounds(), s);
        let a = CASpringAnimation::animationWithKeyPath(Some(&ns("transform")));
        let from = unsafe { l.presentationLayer() }.map(|p| p.transform()).unwrap_or(l.transform());
        unsafe {
            a.setFromValue(Some(&NSValue::valueWithCATransform3D(from)));
            a.setToValue(Some(&NSValue::valueWithCATransform3D(t)));
        }
        a.setDamping(16.0); a.setStiffness(420.0); a.setMass(1.0);
        a.setDuration(a.settlingDuration()); a.setSpeed(1.0 / slowmo() as f32);
        l.setTransform(t);
        if !reduce_motion() { l.addAnimation_forKey(&a, Some(&ns("spring"))); }
        crate::shelf::card_hovered(self, s);
    }

    /// Tile entrance / exit: fade + 0.96 scale + slight x offset on a spring (plain fade with Reduce Motion).
    pub fn animate(&self, appear: bool, delay: f64) {
        let Some(l) = self.layer() else { return };
        let reduce = reduce_motion();
        let begin = l.convertTime_fromLayer(CACurrentMediaTime(), None) + delay * slowmo();
        let away = { let t = scale_about_center(&l, self.bounds(), 0.96); t.translate(36.0 / 0.96, 0.0, 0.0) };
        let home = unsafe { CATransform3DIdentity };
        let fade = CABasicAnimation::animationWithKeyPath(Some(&ns("opacity")));
        unsafe { fade.setFromValue(Some(&NSNumber::new_f64(if appear { 0.0 } else { 1.0 }))); fade.setToValue(Some(&NSNumber::new_f64(if appear { 1.0 } else { 0.0 }))); }
        fade.setDuration(0.2); fade.setBeginTime(begin); fade.setFillMode(unsafe { kCAFillModeBoth }); fade.setSpeed(1.0 / slowmo() as f32);
        l.setOpacity(if appear { 1.0 } else { 0.0 });
        l.addAnimation_forKey(&fade, Some(&ns("fade")));
        if reduce { return; }
        let sp = CASpringAnimation::animationWithKeyPath(Some(&ns("transform")));
        unsafe {
            sp.setFromValue(Some(&NSValue::valueWithCATransform3D(if appear { away } else { home })));
            sp.setToValue(Some(&NSValue::valueWithCATransform3D(if appear { home } else { away })));
        }
        sp.setDamping(20.0); sp.setStiffness(320.0); sp.setMass(1.0); sp.setDuration(sp.settlingDuration()); sp.setBeginTime(begin);
        sp.setFillMode(unsafe { kCAFillModeBoth }); sp.setSpeed(1.0 / slowmo() as f32);
        l.setTransform(if appear { home } else { away });
        l.addAnimation_forKey(&sp, Some(&ns("enter")));
    }

    fn draw(&self) {
        let row = self.ivars().row.borrow().clone();
        let slot = self.ivars().slot.get();
        let pick = self.ivars().pick.get();
        let dark = drawing_dark();
        let card = inset(self.bounds(), INSET, INSET);
        let (minx, miny, cw, ch) = (card.origin.x, card.origin.y, card.size.width, card.size.height);
        let (maxx, maxy) = (minx + cw, miny + ch);
        let shape = rounded(card, RADIUS);
        (if dark { white(0.10) } else { white(0.74) }).setFill();
        shape.fill();
        NSGraphicsContext::saveGraphicsState_class();
        shape.addClip();
        // header: soft tint gradient, kind symbol + label + time, app icon
        let hh = 56.0;
        let src = if slot == Slot::Demo { row.bundle.clone() } else { visual::source(&row) };
        let (r, g, b) = visual::tint(&src, &row.kind);
        let tint = rgba(r, g, b, 1.0);
        let top = tint.blendedColorWithFraction_ofColor(0.18, &NSColor::whiteColor()).unwrap_or(tint.clone()).colorWithAlphaComponent(0.95);
        let bot = tint.blendedColorWithFraction_ofColor(0.1, &NSColor::blackColor()).unwrap_or(tint.clone()).colorWithAlphaComponent(0.95);
        if let Some(gr) = NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &top, &bot) { gr.drawInRect_angle(rect(minx, miny, cw, hh), 90.0); }
        let label = match row.kind.as_str() { "text" => "Text", "link" => "Link", "image" => "Image", "file" => "File", _ => "Item" };
        let suggested = matches!(slot, Slot::Side(_));
        let kind_sym = if suggested { "sparkles" } else { match row.kind.as_str() { "text" => "text.alignleft", "link" => "link", "image" => "photo", "file" => "doc.fill", _ => "square" } };
        if let Some(img) = symbol(kind_sym, 12.0, w::semibold(), Some(&white(0.95))) { draw_symbol_centered(&img, rect(minx + 14.0, miny + 12.0, 16.0, 18.0)); }
        draw_text(label, rect(minx + 34.0, miny + 11.0, cw - 90.0, 18.0), &font(14.0, w::semibold()), &NSColor::whiteColor(), NSTextAlignment::Left);
        let when = if slot == Slot::Demo { row.meta.clone() } else { visual::ago(row.created) };
        if slot != Slot::Demo { *self.ivars().drawn_ago.borrow_mut() = when.clone(); }
        draw_text(&when, rect(minx + 14.0, miny + 33.0, cw - 70.0, 14.0), &font(11.0, w::medium()), &white(0.82), NSTextAlignment::Left);
        if let Some(ic) = visual::icon(&src) { draw_image(&ic, rect(maxx - 50.0, miny + 8.0, 40.0, 40.0), 1.0); }
        // body
        let body = rect(minx, miny + hh, cw, ch - hh - 30.0);
        let pad = inset(body, 14.0, 12.0);
        let label_color = NSColor::labelColor();
        match row.kind.as_str() {
            "image" => { if let Some(t) = visual::thumb(&row) { self.ivars().had_thumb.set(true); cover(&t, body) } }
            "file" => {
                let paths = visual::file_paths(row.id);
                let thumb = if paths.len() == 1 && crate::clipboard::is_image_path(&paths[0]) { visual::thumb(&row) } else { None };
                if let Some(t) = thumb { cover(&t, body) } else {
                    let ic = visual::file_icon(paths.first().map(String::as_str).unwrap_or("/"));
                    draw_image(&ic, rect(minx + cw / 2.0 - 36.0, body.origin.y + 28.0, 72.0, 72.0), 1.0);
                    draw_text(&row.title, rect(pad.origin.x, body.origin.y + 112.0, pad.size.width, 60.0), &font(12.0, w::medium()), &label_color, NSTextAlignment::Center);
                }
            }
            "link" => {
                let c = if dark { rgba(0.45, 0.72, 1.0, 1.0) } else { NSColor::systemBlueColor() };
                draw_text(row.text(), pad, &font(13.0, w::medium()), &c, NSTextAlignment::Left);
            }
            _ => draw_text(row.text(), pad, &font(12.0, w::regular()), &label_color, NSTextAlignment::Left),
        }
        // footer
        (if dark { white(0.06) } else { black(0.04) }).setFill();
        NSBezierPath::fillRect(rect(minx, maxy - 30.0, cw, 30.0));
        let meta = if row.meta.is_empty() { label.to_string() } else { row.meta.clone() };
        if slot != Slot::Demo {
            draw_text(&meta, rect(minx + 30.0, maxy - 22.0, cw - 60.0, 14.0), &font(11.0, w::regular()), &NSColor::secondaryLabelColor(), NSTextAlignment::Center);
        } else {
            draw_text(&row.app, rect(minx + 30.0, maxy - 22.0, cw - 60.0, 14.0), &font(11.0, w::regular()), &NSColor::secondaryLabelColor(), NSTextAlignment::Center);
        }
        if let Some(n) = pick {
            let b = rect(maxx - 30.0, maxy - 25.0, 20.0, 20.0);
            NSColor::controlAccentColor().setFill();
            NSBezierPath::bezierPathWithOvalInRect(b).fill();
            draw_text(&n.to_string(), rect(b.origin.x, b.origin.y + 3.0, 20.0, 14.0), &font(11.0, w::bold()), &NSColor::whiteColor(), NSTextAlignment::Center);
        }
        if row.pin.is_some() {
            if let Some(img) = symbol("pin.fill", 11.0, w::semibold(), Some(&NSColor::systemOrangeColor())) { draw_symbol_centered(&img, rect(minx + 8.0, maxy - 26.0, 20.0, 22.0)); }
        }
        NSGraphicsContext::restoreGraphicsState_class();
        (if dark { white(0.20) } else { black(0.10) }).setStroke();
        shape.setLineWidth(0.5);
        shape.stroke();
        if pick.is_some() { // picked cards keep a soft ring; the live selection ring is its own layer
            let ring = rounded(inset(card, -3.5, -3.5), RADIUS + 3.5);
            NSColor::controlAccentColor().colorWithAlphaComponent(0.5).setStroke();
            ring.setLineWidth(3.0);
            ring.stroke();
        }
    }
}

pub fn scale_about_center(l: &CALayer, b: NSRect, s: f64) -> CATransform3D {
    let ap = l.anchorPoint();
    let (cx, cy) = (b.size.width / 2.0, b.size.height / 2.0);
    let (ax, ay) = (ap.x * b.size.width, ap.y * b.size.height);
    CATransform3D::new_scale(s, s, 1.0).translate((cx - ax) * (1.0 - s) / s, (cy - ay) * (1.0 - s) / s, 0.0)
}

/// Aspect-fill an image into `body`, clipped.
fn cover(t: &NSImage, body: NSRect) {
    let sz = t.size();
    if sz.width <= 0.0 || sz.height <= 0.0 { return; }
    let sc = (body.size.width / sz.width).max(body.size.height / sz.height);
    let (w, h) = (sz.width * sc, sz.height * sc);
    NSGraphicsContext::saveGraphicsState_class();
    NSBezierPath::clipRect(body);
    draw_image(t, rect(body.origin.x + (body.size.width - w) / 2.0, body.origin.y + (body.size.height - h) / 2.0, w, h), 1.0);
    NSGraphicsContext::restoreGraphicsState_class();
}

// ---- the selection ring: a non-interactive layer that springs between cards ----
define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryRing"]
    pub struct RingView;
    impl RingView {
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool { true }
        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            if let Some(l) = self.layer() {
                l.setBorderColor(Some(&cg_for(self, &NSColor::controlAccentColor())));
                l.setBorderWidth(3.0);
                l.setCornerRadius(RADIUS + 3.5 + 1.5);
            }
        }
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _p: NSPoint) -> Option<Retained<NSView>> { None }
    }
);
impl RingView {
    pub fn new() -> Retained<Self> {
        let v: Retained<Self> = unsafe { msg_send![Self::alloc(mtm()), initWithFrame: rect(0.0, 0.0, W, H)] };
        v.setWantsLayer(true);
        v
    }
    /// Move to `frame`; springs from wherever it is on screen now.
    pub fn move_to(&self, frame: NSRect, animated: bool) {
        let Some(l) = self.layer() else { self.setFrame(frame); return };
        let from = unsafe { l.presentationLayer() }.map(|p| p.position()).unwrap_or(l.position());
        let was_hidden = self.isHidden();
        l.removeAnimationForKey(&ns("position"));
        self.setFrame(frame);
        self.setHidden(false);
        if !animated || was_hidden || reduce_motion() {
            if was_hidden { self.pop_in(); }
            return;
        }
        let a = CASpringAnimation::animationWithKeyPath(Some(&ns("position")));
        unsafe { a.setFromValue(Some(&NSValue::valueWithPoint(CGPoint::new(from.x, from.y)))); }
        a.setMass(1.0); a.setStiffness(520.0); a.setDamping(36.0);
        a.setDuration(a.settlingDuration()); a.setSpeed(1.0 / slowmo() as f32);
        l.addAnimation_forKey(&a, Some(&ns("position")));
    }
    pub fn pop_in(&self) {
        let Some(l) = self.layer() else { return };
        let f = CABasicAnimation::animationWithKeyPath(Some(&ns("opacity")));
        unsafe { f.setFromValue(Some(&NSNumber::new_f64(0.0))); f.setToValue(Some(&NSNumber::new_f64(1.0))); }
        f.setDuration(0.14); f.setSpeed(1.0 / slowmo() as f32);
        l.addAnimation_forKey(&f, Some(&ns("pop")));
    }
    /// Mirror the hover scale of the selected card.
    pub fn set_scale(&self, s: f64) {
        let Some(l) = self.layer() else { return };
        let t = scale_about_center(&l, self.bounds(), s);
        let a = CASpringAnimation::animationWithKeyPath(Some(&ns("transform")));
        let from = unsafe { l.presentationLayer() }.map(|p| p.transform()).unwrap_or(l.transform());
        unsafe { a.setFromValue(Some(&NSValue::valueWithCATransform3D(from))); }
        a.setDamping(16.0); a.setStiffness(420.0); a.setMass(1.0); a.setDuration(a.settlingDuration()); a.setSpeed(1.0 / slowmo() as f32);
        l.setTransform(t);
        if !reduce_motion() { l.addAnimation_forKey(&a, Some(&ns("spring"))); }
    }
}

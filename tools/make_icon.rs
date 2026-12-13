//! Draws the Pastry app icon (clipboard + glazed donut on a warm rounded square) and writes an .iconset folder.
//! Usage: make-icon <out.iconset>
use objc2::rc::Retained;
use objc2::AllocAnyThread;
use objc2_app_kit::*;
use objc2_foundation::*;

fn color(hex: u32, a: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(((hex >> 16) & 255) as f64 / 255.0, ((hex >> 8) & 255) as f64 / 255.0, (hex & 255) as f64 / 255.0, a)
}
fn rr(x: f64, y: f64, w: f64, h: f64, r: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)), r, r)
}
fn shadow(alpha: f64, blur: f64, dy: f64) {
    let s = NSShadow::new();
    s.setShadowColor(Some(&NSColor::blackColor().colorWithAlphaComponent(alpha)));
    s.setShadowBlurRadius(blur);
    s.setShadowOffset(NSSize::new(0.0, dy));
    s.set();
}
fn oval(cx: f64, cy: f64, r: f64) -> Retained<NSBezierPath> { NSBezierPath::bezierPathWithOvalInRect(NSRect::new(NSPoint::new(cx - r, cy - r), NSSize::new(2.0 * r, 2.0 * r))) }

/// Everything is drawn on a 1024 grid and scaled.
fn draw() {
    // background squircle with soft shadow
    NSGraphicsContext::saveGraphicsState_class();
    shadow(0.3, 24.0, -12.0);
    let bg = rr(100.0, 100.0, 824.0, 824.0, 186.0);
    color(0xF2994A, 1.0).setFill(); bg.fill();
    NSGraphicsContext::restoreGraphicsState_class();
    if let Some(g) = NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &color(0xFFCB77, 1.0), &color(0xEE7F38, 1.0)) { g.drawInBezierPath_angle(&bg, -90.0); }
    // clipboard board
    NSGraphicsContext::saveGraphicsState_class();
    shadow(0.25, 14.0, -6.0);
    color(0x8A5230, 1.0).setFill(); rr(268.0, 170.0, 470.0, 620.0, 48.0).fill();
    NSGraphicsContext::restoreGraphicsState_class();
    color(0xFFF7EA, 1.0).setFill(); rr(296.0, 196.0, 414.0, 560.0, 30.0).fill();
    for i in 0..4 { color(0xE0C9A8, 1.0).setFill(); rr(344.0, 650.0 - i as f64 * 78.0, if i == 3 { 150.0 } else { 318.0 }, 26.0, 13.0).fill(); }
    // clip
    color(0xB8B2AA, 1.0).setFill(); rr(398.0, 724.0, 210.0, 110.0, 30.0).fill();
    color(0x8E8880, 1.0).setFill(); rr(432.0, 760.0, 142.0, 38.0, 19.0).fill();
    // donut
    let (cx, cy) = (690.0, 330.0);
    let ring = |r: f64, hole: f64, col: &NSColor| {
        let p = oval(cx, cy, r);
        p.appendBezierPath(&oval(cx, cy, hole));
        p.setWindingRule(NSWindingRule::EvenOdd);
        col.setFill(); p.fill();
    };
    NSGraphicsContext::saveGraphicsState_class();
    shadow(0.3, 12.0, -6.0);
    ring(150.0, 48.0, &color(0xD9944A, 1.0));
    NSGraphicsContext::restoreGraphicsState_class();
    ring(132.0, 56.0, &color(0xF57BA6, 1.0));
    let sprinkles = [0xFFFFFF, 0xFFF2A8, 0x9DE0FF];
    for (i, a) in [20.0f64, 75.0, 130.0, 190.0, 245.0, 305.0].iter().enumerate() {
        let rad = (a + 12.0).to_radians();
        let d = 96.0;
        let t = NSAffineTransform::transform();
        t.translateXBy_yBy(cx + rad.cos() * d, cy + rad.sin() * d);
        t.rotateByDegrees((a * 3.0) % 180.0);
        let p = rr(-18.0, -6.0, 36.0, 12.0, 6.0);
        p.transformUsingAffineTransform(&t);
        color(sprinkles[i % 3], 1.0).setFill(); p.fill();
    }
}

fn main() {
    let out = std::env::args().nth(1).expect("usage: make-icon <out.iconset>");
    std::fs::create_dir_all(&out).expect("create output folder");
    let sizes = [("16x16", 16), ("16x16@2x", 32), ("32x32", 32), ("32x32@2x", 64), ("128x128", 128), ("128x128@2x", 256),
                 ("256x256", 256), ("256x256@2x", 512), ("512x512", 512), ("512x512@2x", 1024)];
    for (name, px) in sizes {
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), std::ptr::null_mut(), px, px, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0)
        }.expect("bitmap");
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep).as_deref());
        let t = NSAffineTransform::transform();
        t.scaleBy(px as f64 / 1024.0);
        t.concat();
        draw();
        NSGraphicsContext::restoreGraphicsState_class();
        let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }.expect("png");
        std::fs::write(format!("{out}/icon_{name}.png"), png.to_vec()).expect("write png");
    }
}

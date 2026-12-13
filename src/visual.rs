//! Card visuals: app icons, header tints, source-app resolution, relative time, and the background thumbnail worker.
//! Everything is cached; drawing never touches the database or decodes images on the main thread.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc;

use objc2::rc::Retained;
use objc2::AllocAnyThread;
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::ffi::{self, CgImage};
use crate::store::{self, Row};
use crate::util::*;

/// Max thumbnails kept decoded (about 8 screens' worth of image cards at 2x).
const THUMB_CAP: usize = 48;
const THUMB_PX: usize = 520;

#[derive(Default)]
struct Caches {
    icons: HashMap<String, Option<Retained<NSImage>>>,
    installed: HashMap<String, bool>,
    tints: HashMap<String, (f64, f64, f64)>,
    source: HashMap<i64, String>,
    file_paths: HashMap<i64, Vec<String>>,
    file_icons: HashMap<String, Retained<NSImage>>,
    thumbs: HashMap<i64, Option<Retained<NSImage>>>, // None = known to have none
    thumb_order: VecDeque<i64>,
    inflight: HashSet<i64>,
    default_browser: Option<String>,
}
thread_local! {
    static C: RefCell<Caches> = RefCell::new(Caches::default());
    static WORKER: RefCell<Option<mpsc::Sender<(i64, String)>>> = const { RefCell::new(None) };
    static ON_THUMB: RefCell<Option<Box<dyn Fn(i64)>>> = const { RefCell::new(None) };
}

pub fn app_url(bundle: &str) -> Option<Retained<NSURL>> {
    if bundle.is_empty() { return None; }
    NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&ns(bundle))
}
pub fn installed(bundle: &str) -> bool {
    if let Some(v) = C.with(|c| c.borrow().installed.get(bundle).copied()) { return v; }
    let v = app_url(bundle).is_some();
    C.with(|c| c.borrow_mut().installed.insert(bundle.to_string(), v));
    v
}
pub fn icon(bundle: &str) -> Option<Retained<NSImage>> {
    if let Some(i) = C.with(|c| c.borrow().icons.get(bundle).cloned()) { return i; }
    let i = app_url(bundle).and_then(|u| u.path()).map(|p| NSWorkspace::sharedWorkspace().iconForFile(&p));
    C.with(|c| c.borrow_mut().icons.insert(bundle.to_string(), i.clone()));
    i
}
pub fn file_icon(path: &str) -> Retained<NSImage> {
    if let Some(i) = C.with(|c| c.borrow().file_icons.get(path).cloned()) { return i; }
    let i = NSWorkspace::sharedWorkspace().iconForFile(&ns(if path.is_empty() { "/" } else { path }));
    C.with(|c| c.borrow_mut().file_icons.insert(path.to_string(), i.clone()));
    i
}

fn kind_default(kind: &str) -> (f64, f64, f64) {
    // systemBlue / systemTeal / systemPurple / systemOrange (light variants)
    match kind { "link" => (0.19, 0.69, 0.78), "image" => (0.69, 0.32, 0.87), "file" => (1.0, 0.58, 0.0), _ => (0.0, 0.48, 1.0) }
}
/// Dominant colour of the app icon: saturation-weighted average of a 16x16 downsample, clamped to a readable brightness.
pub fn tint(bundle: &str, kind: &str) -> (f64, f64, f64) {
    if let Some(t) = C.with(|c| c.borrow().tints.get(bundle).copied()) { return t; }
    let mut out = kind_default(kind);
    if let Some(img) = icon(bundle) {
        if let Some(px) = downsample16(&img) {
            let (mut r, mut g, mut b, mut wsum) = (0.0, 0.0, 0.0, 0.0);
            for p in px.chunks(4) {
                if p[3] <= 200 { continue; }
                let (cr, cg, cb) = (p[0] as f64 / 255.0, p[1] as f64 / 255.0, p[2] as f64 / 255.0);
                let (_, s, v) = rgb_to_hsv(cr, cg, cb);
                let wt = s * v + 0.02;
                r += wt * cr; g += wt * cg; b += wt * cb; wsum += wt;
            }
            if wsum > 0.0 {
                let (h, s, v) = rgb_to_hsv(r / wsum, g / wsum, b / wsum);
                out = hsv_to_rgb(h, (s * 1.1).min(1.0), v.clamp(0.5, 0.82));
            }
        }
    }
    C.with(|c| c.borrow_mut().tints.insert(bundle.to_string(), out));
    out
}
fn downsample16(img: &NSImage) -> Option<Vec<u8>> {
    unsafe {
        let rep = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), std::ptr::null_mut(), 16, 16, 8, 4, true, false, NSDeviceRGBColorSpace, 64, 32)?;
        let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&ctx));
        img.drawInRect_fromRect_operation_fraction(rect(0.0, 0.0, 16.0, 16.0), NSRect::ZERO, NSCompositingOperation::Copy, 1.0);
        ctx.flushGraphics();
        NSGraphicsContext::restoreGraphicsState_class();
        let p = rep.bitmapData();
        if p.is_null() { return None; }
        Some(std::slice::from_raw_parts(p, 16 * 16 * 4).to_vec())
    }
}
pub fn rgb_to_hsv(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b); let min = r.min(g).min(b); let d = max - min;
    let h = if d == 0.0 { 0.0 } else if max == r { ((g - b) / d).rem_euclid(6.0) / 6.0 } else if max == g { ((b - r) / d + 2.0) / 6.0 } else { ((r - g) / d + 4.0) / 6.0 };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}
pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    let i = (h * 6.0).floor(); let f = h * 6.0 - i; let (p, q, t) = (v * (1.0 - s), v * (1.0 - f * s), v * (1.0 - (1.0 - f) * s));
    match (i as i64).rem_euclid(6) { 0 => (v, t, p), 1 => (q, v, p), 2 => (p, v, t), 3 => (p, q, v), 4 => (t, p, v), _ => (v, p, q) }
}

fn bundle_of(url: Option<Retained<NSURL>>) -> Option<String> {
    url.and_then(|u| NSBundle::bundleWithURL(&u)).and_then(|b| b.bundleIdentifier()).map(|s| s.to_string())
}
/// The app whose icon heads a card: where the item was copied from; if unknown / Pastry itself / not installed, a default for the content.
pub fn source(r: &Row) -> String {
    if let Some(s) = C.with(|c| c.borrow().source.get(&r.id).cloned()) { return s; }
    let me = bundle_id();
    let first = |ids: &[&str]| ids.iter().find(|i| installed(i)).map(|s| s.to_string());
    let mut out = r.bundle.clone();
    if out.is_empty() || out == me || out.starts_with("com.manavchordia.pastry") || !installed(&out) {
        let ext = std::path::Path::new(&r.title).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        out = match r.kind.as_str() {
            "image" => first(&["com.apple.Photos", "com.apple.Preview"]).unwrap_or_default(),
            "link" => {
                let cached = C.with(|c| c.borrow().default_browser.clone());
                cached.unwrap_or_else(|| {
                    let b = NSURL::URLWithString(&ns("https://apple.com")).and_then(|u| bundle_of(NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&u))).unwrap_or_else(|| "com.apple.Safari".into());
                    C.with(|c| c.borrow_mut().default_browser = Some(b.clone()));
                    b
                })
            }
            "file" => {
                let named: &[&str] = match ext.as_str() {
                    "pptx" | "ppt" => &["com.apple.iWork.Keynote", "com.microsoft.Powerpoint"], "key" => &["com.apple.iWork.Keynote"],
                    "doc" | "docx" => &["com.apple.iWork.Pages", "com.microsoft.Word"], "pages" => &["com.apple.iWork.Pages"],
                    "xls" | "xlsx" => &["com.apple.iWork.Numbers", "com.microsoft.Excel"], "numbers" | "csv" => &["com.apple.iWork.Numbers"], "pdf" => &["com.apple.Preview"],
                    _ => &[],
                };
                first(named).or_else(|| if ext.is_empty() { None } else { bundle_of(NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&NSURL::fileURLWithPath(&ns(&format!("/x.{ext}"))))) })
                    .unwrap_or_else(|| "com.apple.finder".into())
            }
            _ => "com.apple.TextEdit".into(),
        };
    }
    C.with(|c| c.borrow_mut().source.insert(r.id, out.clone()));
    out
}

/// Paths of a file card (small text flavor, cached per row).
pub fn file_paths(id: i64) -> Vec<String> {
    if let Some(p) = C.with(|c| c.borrow().file_paths.get(&id).cloned()) { return p; }
    let p: Vec<String> = crate::app().store.flavor(id, store::T_FILE_URL).map(|d| crate::clipboard::file_urls_of(&d)).unwrap_or_default()
        .iter().filter_map(|u| crate::clipboard::url_path(u)).collect();
    C.with(|c| c.borrow_mut().file_paths.insert(id, p.clone()));
    p
}

// ---- thumbnails ----
/// Called on the main thread when a requested thumbnail is ready.
pub fn on_thumb(f: impl Fn(i64) + 'static) { ON_THUMB.with(|o| *o.borrow_mut() = Some(Box::new(f))) }

pub fn start_worker(db_path: &str) {
    let (tx, rx) = mpsc::channel::<(i64, String)>();
    let path = db_path.to_string();
    std::thread::Builder::new().name("pastry-thumbs".into()).spawn(move || {
        let Some(db) = store::Store::open_reader(&path) else { return };
        while let Ok((id, kind)) = rx.recv() {
            let img = objc2::rc::autoreleasepool(|_| decode(&db, id, &kind));
            on_main(move || thumb_ready(id, img));
        }
    }).ok();
    WORKER.with(|w| *w.borrow_mut() = Some(tx));
}
fn decode(db: &rusqlite::Connection, id: i64, kind: &str) -> Option<CgImage> {
    let get = |uti: &str| db.query_row("SELECT data FROM item_data WHERE item_id=? AND uti=? LIMIT 1", rusqlite::params![id, uti], |r| r.get::<_, Vec<u8>>(0)).ok();
    if kind == "image" {
        if let Some(d) = get(store::T_PNG).or_else(|| get(store::THUMB_UTI)) { return ffi::thumb_from_data(&d, THUMB_PX); }
    }
    // image *file* (also rows stored before a thumbnail could be made)
    let urls = get(store::T_FILE_URL).map(|d| crate::clipboard::file_urls_of(&d)).unwrap_or_default();
    let u = urls.first()?;
    let path = crate::clipboard::url_path(u)?;
    if !crate::clipboard::is_image_path(&path) { return None; }
    let url = NSURL::URLWithString(&ns(u))?;
    ffi::thumb_from_file(&url, THUMB_PX).map(|(i, _, _)| i)
}
fn thumb_ready(id: i64, img: Option<CgImage>) {
    let ns_img = img.map(|i| NSImage::initWithCGImage_size(NSImage::alloc(), i.as_cg(), NSSize::new(i.width() as f64, i.height() as f64)));
    C.with(|c| {
        let mut c = c.borrow_mut();
        c.inflight.remove(&id);
        c.thumbs.insert(id, ns_img);
        c.thumb_order.push_back(id);
        while c.thumb_order.len() > THUMB_CAP { if let Some(old) = c.thumb_order.pop_front() { c.thumbs.remove(&old); } }
    });
    ON_THUMB.with(|o| if let Some(f) = o.borrow().as_ref() { f(id) });
}
/// Cached thumbnail, or None while it decodes (the card redraws when it lands).
pub fn thumb(r: &Row) -> Option<Retained<NSImage>> {
    if let Some(t) = C.with(|c| c.borrow().thumbs.get(&r.id).cloned()) { return t; }
    request_thumb(r);
    None
}
pub fn request_thumb(r: &Row) {
    if r.kind != "image" && r.kind != "file" { return; }
    let go = C.with(|c| { let mut c = c.borrow_mut(); !c.thumbs.contains_key(&r.id) && c.inflight.insert(r.id) });
    if go { WORKER.with(|w| if let Some(tx) = w.borrow().as_ref() { let _ = tx.send((r.id, r.kind.clone())); }); }
}
pub fn forget(id: i64) {
    C.with(|c| { let mut c = c.borrow_mut(); c.thumbs.remove(&id); c.source.remove(&id); c.file_paths.remove(&id); });
}
pub fn forget_all() { C.with(|c| { let mut c = c.borrow_mut(); c.thumbs.clear(); c.thumb_order.clear(); c.source.clear(); c.file_paths.clear(); }) }

pub fn ago(t: f64) -> String {
    let s = (store::unix_now() - t) as i64;
    if s < 60 { return "Just now".into(); }
    if s < 3600 { return format!("{} min ago", s / 60); }
    if s < 86400 { return format!("{} hr ago", s / 3600); }
    thread_local! { static F: Retained<NSDateFormatter> = { let f = NSDateFormatter::new(); f.setDateStyle(NSDateFormatterStyle::MediumStyle); f.setTimeStyle(NSDateFormatterStyle::NoStyle); f }; }
    F.with(|f| f.stringFromDate(&NSDate::dateWithTimeIntervalSince1970(t)).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hsv_round_trip() {
        let (h, s, v) = rgb_to_hsv(0.2, 0.4, 0.8);
        let (r, g, b) = hsv_to_rgb(h, s, v);
        assert!((r - 0.2).abs() < 1e-9 && (g - 0.4).abs() < 1e-9 && (b - 0.8).abs() < 1e-9);
    }
}

//! Raw C APIs with no (or awkward) objc2 bindings: Carbon hotkeys, CGEvent, Accessibility, CommonCrypto, ImageIO.
#![allow(non_upper_case_globals, non_snake_case, dead_code)]
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSData, NSDictionary, NSMutableData, NSNumber, NSString, NSURL};

pub type CFTypeRef = *const c_void;

// ---- Carbon (global hotkey) ----
#[repr(C)]
pub struct EventHotKeyID { pub signature: u32, pub id: u32 }
#[repr(C)]
pub struct EventTypeSpec { pub class: u32, pub kind: u32 }
pub type EventHandler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;
pub const eventHotKeyExistsErr: i32 = -9878;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    pub fn GetApplicationEventTarget() -> *mut c_void;
    pub fn RegisterEventHotKey(code: u32, mods: u32, id: EventHotKeyID, target: *mut c_void, opts: u32, out: *mut *mut c_void) -> i32;
    pub fn UnregisterEventHotKey(r: *mut c_void) -> i32;
    /// Seconds since boot when the event happened (same clock as CACurrentMediaTime).
    pub fn GetEventTime(e: *mut c_void) -> f64;
    pub fn InstallEventHandler(target: *mut c_void, h: EventHandler, n: usize, list: *const EventTypeSpec, ud: *mut c_void, out: *mut *mut c_void) -> i32;
}

// ---- CoreFoundation ----
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFRelease(p: CFTypeRef);
}

// ---- Accessibility + CGEvent ----
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(opts: CFTypeRef) -> u8;
    static kAXTrustedCheckOptionPrompt: CFTypeRef;
    fn AXUIElementCreateApplication(pid: i32) -> *mut c_void;
    fn AXUIElementSetMessagingTimeout(el: *mut c_void, t: f32) -> i32;
    fn AXUIElementCopyAttributeValue(el: *mut c_void, attr: CFTypeRef, out: *mut CFTypeRef) -> i32;
    fn CGEventSourceCreate(state: i32) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(src: *mut c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventSetFlags(e: *mut c_void, f: u64);
    fn CGEventPost(tap: u32, e: *mut c_void);
}

pub fn ax_trusted() -> bool { unsafe { AXIsProcessTrusted() != 0 } }
/// Shows the system "allow Accessibility" prompt once.
pub fn ax_prompt() {
    unsafe {
        let key: &NSString = &*(kAXTrustedCheckOptionPrompt as *const NSString);
        let d = NSDictionary::<NSString, AnyObject>::from_retained_objects(&[key], &[Retained::into_super(Retained::into_super(NSNumber::new_bool(true))).into()]);
        AXIsProcessTrustedWithOptions(Retained::as_ptr(&d) as CFTypeRef);
    }
}
/// Title of the focused window of `pid` (needs Accessibility; 0.2 s timeout). Empty when unknown.
pub fn window_title(pid: i32) -> String {
    if pid <= 0 || !ax_trusted() { return String::new(); }
    unsafe {
        let app = AXUIElementCreateApplication(pid);
        if app.is_null() { return String::new(); }
        AXUIElementSetMessagingTimeout(app, 0.2);
        let mut w: CFTypeRef = null();
        let fw = NSString::from_str("AXFocusedWindow");
        let mut out = String::new();
        if AXUIElementCopyAttributeValue(app, Retained::as_ptr(&fw) as CFTypeRef, &mut w) == 0 && !w.is_null() {
            let mut t: CFTypeRef = null();
            let ta = NSString::from_str("AXTitle");
            if AXUIElementCopyAttributeValue(w as *mut c_void, Retained::as_ptr(&ta) as CFTypeRef, &mut t) == 0 && !t.is_null() {
                let obj: &AnyObject = &*(t as *const AnyObject);
                if let Some(s) = obj.downcast_ref::<NSString>() { out = s.to_string().chars().take(80).collect(); }
                CFRelease(t);
            }
            CFRelease(w);
        }
        CFRelease(app);
        out
    }
}
/// Posts ⌘V to the frontmost app (kVK_ANSI_V = 9, HID tap).
pub fn post_cmd_v() {
    unsafe {
        let src = CGEventSourceCreate(0); // combined session state
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(src, 9, down);
            if !e.is_null() { CGEventSetFlags(e, 0x100000); CGEventPost(0, e); CFRelease(e); }
        }
        if !src.is_null() { CFRelease(src); }
    }
}

// ---- CommonCrypto SHA-256 (libSystem) ----
#[repr(C)]
struct ShaCtx { _d: [u32; 26] }
extern "C" {
    fn CC_SHA256_Init(c: *mut ShaCtx) -> i32;
    fn CC_SHA256_Update(c: *mut ShaCtx, d: *const c_void, len: u32) -> i32;
    fn CC_SHA256_Final(md: *mut u8, c: *mut ShaCtx) -> i32;
}
/// SHA-256 over each (uti bytes, data) pair in order, lowercase hex: the checksum the history has always used.
pub fn checksum<'a>(parts: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut c = ShaCtx { _d: [0; 26] };
    let mut md = [0u8; 32];
    unsafe {
        CC_SHA256_Init(&mut c);
        for (t, d) in parts {
            CC_SHA256_Update(&mut c, t.as_ptr().cast(), t.len() as u32);
            for chunk in d.chunks(1 << 30) { CC_SHA256_Update(&mut c, chunk.as_ptr().cast(), chunk.len() as u32); }
        }
        CC_SHA256_Final(md.as_mut_ptr(), &mut c);
    }
    md.iter().map(|b| format!("{b:02x}")).collect()
}

// ---- ImageIO / CoreGraphics images ----
#[link(name = "ImageIO", kind = "framework")]
extern "C" {
    fn CGImageSourceCreateWithData(data: CFTypeRef, opts: CFTypeRef) -> *mut c_void;
    fn CGImageSourceCreateWithURL(url: CFTypeRef, opts: CFTypeRef) -> *mut c_void;
    fn CGImageSourceCopyPropertiesAtIndex(src: *mut c_void, i: usize, opts: CFTypeRef) -> CFTypeRef;
    fn CGImageSourceCreateThumbnailAtIndex(src: *mut c_void, i: usize, opts: CFTypeRef) -> *mut c_void;
    fn CGImageDestinationCreateWithData(data: CFTypeRef, ty: CFTypeRef, count: usize, opts: CFTypeRef) -> *mut c_void;
    fn CGImageDestinationAddImage(d: *mut c_void, img: *mut c_void, props: CFTypeRef);
    fn CGImageDestinationFinalize(d: *mut c_void) -> bool;
    static kCGImageSourceCreateThumbnailFromImageAlways: CFTypeRef;
    static kCGImageSourceThumbnailMaxPixelSize: CFTypeRef;
    static kCGImageSourceCreateThumbnailWithTransform: CFTypeRef;
    static kCGImageSourceShouldCacheImmediately: CFTypeRef;
    static kCGImagePropertyPixelWidth: CFTypeRef;
    static kCGImagePropertyPixelHeight: CFTypeRef;
}
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGImageGetWidth(i: *mut c_void) -> usize;
    fn CGImageGetHeight(i: *mut c_void) -> usize;
}

/// An owned, immutable CGImage. CGImage is thread-safe, so decoded thumbnails cross from the worker to the main thread.
pub struct CgImage(*mut c_void);
unsafe impl Send for CgImage {}
impl Drop for CgImage { fn drop(&mut self) { unsafe { CFRelease(self.0) } } }
impl CgImage {
    pub fn width(&self) -> usize { unsafe { CGImageGetWidth(self.0) } }
    pub fn height(&self) -> usize { unsafe { CGImageGetHeight(self.0) } }
    pub fn as_cg(&self) -> &objc2_core_graphics::CGImage { unsafe { &*(self.0 as *const objc2_core_graphics::CGImage) } }
}

unsafe fn cfkey(k: CFTypeRef) -> &'static NSString { &*(k as *const NSString) }
fn thumb_opts(max_px: usize, transform: bool) -> Retained<NSDictionary<NSString, AnyObject>> {
    unsafe {
        let t: Retained<AnyObject> = Retained::into_super(Retained::into_super(NSNumber::new_bool(true))).into();
        let n: Retained<AnyObject> = Retained::into_super(Retained::into_super(NSNumber::new_usize(max_px))).into();
        let f: Retained<AnyObject> = Retained::into_super(Retained::into_super(NSNumber::new_bool(transform))).into();
        NSDictionary::from_retained_objects(
            &[cfkey(kCGImageSourceCreateThumbnailFromImageAlways), cfkey(kCGImageSourceThumbnailMaxPixelSize), cfkey(kCGImageSourceCreateThumbnailWithTransform), cfkey(kCGImageSourceShouldCacheImmediately)],
            &[t.clone(), n, f, t],
        )
    }
}
unsafe fn props_size(src: *mut c_void) -> Option<(usize, usize)> {
    let p = CGImageSourceCopyPropertiesAtIndex(src, 0, null());
    if p.is_null() { return None; }
    let d: &NSDictionary<NSString, AnyObject> = &*(p as *const NSDictionary<NSString, AnyObject>);
    let num = |k: CFTypeRef| d.objectForKey(cfkey(k)).and_then(|o| o.downcast::<NSNumber>().ok()).map(|n| n.as_usize());
    let r = num(kCGImagePropertyPixelWidth).zip(num(kCGImagePropertyPixelHeight));
    CFRelease(p);
    r
}
unsafe fn thumb_of(src: *mut c_void, max_px: usize, transform: bool) -> Option<CgImage> {
    if src.is_null() { return None; }
    let o = thumb_opts(max_px, transform);
    let img = CGImageSourceCreateThumbnailAtIndex(src, 0, Retained::as_ptr(&o) as CFTypeRef);
    if img.is_null() { None } else { Some(CgImage(img)) }
}
/// Decoded thumbnail (longest side <= max_px) of encoded image bytes.
pub fn thumb_from_data(bytes: &[u8], max_px: usize) -> Option<CgImage> {
    let data = NSData::with_bytes(bytes);
    unsafe {
        let src = CGImageSourceCreateWithData(Retained::as_ptr(&data) as CFTypeRef, null());
        let r = thumb_of(src, max_px, false);
        if !src.is_null() { CFRelease(src) }
        r
    }
}
/// Thumbnail of an image file plus its full pixel size.
pub fn thumb_from_file(url: &NSURL, max_px: usize) -> Option<(CgImage, usize, usize)> {
    unsafe {
        let src = CGImageSourceCreateWithURL(url as *const NSURL as CFTypeRef, null());
        if src.is_null() { return None; }
        let size = props_size(src);
        let r = thumb_of(src, max_px, true);
        CFRelease(src);
        let (w, h) = size?;
        r.map(|i| (i, w, h))
    }
}
/// Pixel size of encoded image bytes, without decoding.
pub fn image_size(bytes: &[u8]) -> Option<(usize, usize)> {
    let data = NSData::with_bytes(bytes);
    unsafe {
        let src = CGImageSourceCreateWithData(Retained::as_ptr(&data) as CFTypeRef, null());
        if src.is_null() { return None; }
        let r = props_size(src);
        CFRelease(src);
        r
    }
}
pub fn png_of(img: &CgImage) -> Option<Vec<u8>> {
    let out = NSMutableData::new();
    let ty = NSString::from_str("public.png");
    unsafe {
        let d = CGImageDestinationCreateWithData(Retained::as_ptr(&out) as CFTypeRef, Retained::as_ptr(&ty) as CFTypeRef, 1, null());
        if d.is_null() { return None; }
        CGImageDestinationAddImage(d, img.0, null());
        let ok = CGImageDestinationFinalize(d);
        CFRelease(d);
        if ok { Some(out.to_vec()) } else { None }
    }
}
/// Any encoded image (TIFF, JPEG, HEIC, PDF...) re-encoded as PNG at full size.
pub fn to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let data = NSData::with_bytes(bytes);
    unsafe {
        let src = CGImageSourceCreateWithData(Retained::as_ptr(&data) as CFTypeRef, null());
        if src.is_null() { return None; }
        let (w, h) = props_size(src).unwrap_or((4096, 4096));
        let r = thumb_of(src, w.max(h).max(1), true);
        CFRelease(src);
        png_of(&r?)
    }
}

#[allow(unused)]
pub fn null_mut_v() -> *mut c_void { null_mut() }

#[cfg(test)]
mod tests {
    #[test]
    fn sha_matches_known_vector() {
        // sha256("abc")
        assert_eq!(super::checksum([("a", b"bc".as_slice())]), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}

//! Right-click card menu (history and suggestions), the inline text editor, Quick Look and Share.
use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, MainThreadOnly, Message};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_quick_look_ui::*;

use crate::card::CardView;
use crate::store::{self, Row};
use crate::util::*;

/// A menu item that runs a closure. The symbol rides in the title as a text attachment (menu images are not drawn for these menus on some builds).
pub fn item(title: &str, sym: &str, key: &str, mods: NSEventModifierFlags, run: impl Fn() + 'static) -> Retained<NSMenuItem> {
    let m = mtm();
    let t = Target::new(move |_| run());
    let i = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(m), &ns(title), Some(sel!(fire:)), &ns(key)) };
    i.setKeyEquivalentModifierMask(mods);
    unsafe { i.setTarget(Some(&t)); i.setRepresentedObject(Some(&t)); }
    if let Some(img) = symbol(sym, 13.0, w::regular(), None) {
        let att = NSTextAttachment::new();
        att.setImage(Some(&img));
        att.setBounds(rect(0.0, -2.0, img.size().width, img.size().height));
        let s = NSMutableAttributedString::new();
        s.appendAttributedString(&NSAttributedString::attributedStringWithAttachment(&att));
        s.appendAttributedString(&NSAttributedString::from_nsstring(&ns(&format!("  {title}"))));
        i.setAttributedTitle(Some(&s));
    }
    i
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryMenuHold"]
    struct MenuHold;
    unsafe impl NSObjectProtocol for MenuHold {}
    unsafe impl NSMenuDelegate for MenuHold {
        #[unsafe(method(menuWillOpen:))]
        fn will_open(&self, _m: &NSMenu) { crate::app().shelf.hold(1) }
        #[unsafe(method(menuDidClose:))]
        fn did_close(&self, _m: &NSMenu) { later(0.0, || crate::app().shelf.hold(-1)) } // after the chosen action has run
    }
);
thread_local! { static HOLD: Retained<MenuHold> = unsafe { msg_send![MenuHold::alloc(mtm()), init] }; }

fn file_urls(id: i64) -> Vec<Retained<NSURL>> {
    crate::app().store.flavor(id, store::T_FILE_URL).map(|d| crate::clipboard::file_urls_of(&d)).unwrap_or_default()
        .iter().filter_map(|u| NSURL::URLWithString(&ns(u))).collect()
}
fn plain_text(id: i64) -> Option<String> { crate::app().store.flavor(id, store::T_STRING).map(|d| String::from_utf8_lossy(&d).into_owned()) }

pub fn card_menu(card: &CardView) -> Option<Retained<NSMenu>> {
    let shelf = &crate::app().shelf;
    shelf.select_card(card);
    let r = card.row();
    let id = r.id;
    let is_text = r.kind == "text" || r.kind == "link";
    let files = file_urls(id);
    let m = NSMenu::new(mtm());
    m.setAutoenablesItems(false);
    HOLD.with(|h| m.setDelegate(Some(ProtocolObject::from_ref(&**h))));
    let none = NSEventModifierFlags::empty();
    let cmd = NSEventModifierFlags::Command;
    m.addItem(&item("Paste", "doc.on.clipboard", "\r", none, move || crate::app().shelf.paste(vec![id], crate::prefs::plain_paste())));
    if is_text { m.addItem(&item("Paste as Plain Text", "textformat", "\r", NSEventModifierFlags::Shift, move || crate::app().shelf.paste(vec![id], true))); }
    m.addItem(&item("Copy", "doc.on.doc", "c", cmd, move || crate::clipboard::copy(&crate::app().store.flavors(id))));
    if is_text { let c = card.retain(); m.addItem(&item("Edit Text…", "pencil", "", none, move || edit_text(&c))); }
    m.addItem(&item(if r.pin.is_none() { "Pin" } else { "Unpin" }, if r.pin.is_none() { "pin" } else { "pin.slash" }, "p", cmd, move || toggle_pin(id)));
    m.addItem(&NSMenuItem::separatorItem(mtm()));
    if r.kind == "link" || !files.is_empty() { let rr = r.clone(); m.addItem(&item("Open", if r.kind == "link" { "safari" } else { "arrow.up.forward.app" }, "o", cmd, move || open_item(&rr))); }
    if !files.is_empty() {
        let f = files.clone();
        m.addItem(&item("Reveal in Finder", "folder", "", none, move || NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&f))));
    }
    { let c = card.retain(); m.addItem(&item("Quick Look", "eye", " ", none, move || quick_look(&c))); }
    { let c = card.retain(); m.addItem(&item("Share…", "square.and.arrow.up", "", none, move || share(&c))); }
    m.addItem(&NSMenuItem::separatorItem(mtm()));
    m.addItem(&item("Delete", "trash", "\u{8}", cmd, move || delete_item(id)));
    Some(m)
}

pub fn toggle_pin(id: i64) { crate::app().store.toggle_pin(id); crate::app().shelf.refresh_after_change(); }
pub fn delete_item(id: i64) {
    crate::app().store.delete(id);
    crate::visual::forget(id);
    crate::app().shelf.refresh_after_change();
}
pub fn open_item(r: &Row) {
    let ws = NSWorkspace::sharedWorkspace();
    if r.kind == "link" {
        if let Some(u) = NSURL::URLWithString(&ns(r.text().trim())) { crate::app().shelf.close(); ws.openURL(&u); }
    } else {
        let files = file_urls(r.id);
        if !files.is_empty() { crate::app().shelf.close(); for f in files { ws.openURL(&f); } }
    }
}

/// Editor / Quick Look need Pastry active; the shelf hands focus back to the target when it closes.
fn activate() {
    crate::app().shelf.note_activated();
    #[allow(deprecated)] NSApplication::sharedApplication(mtm()).activateIgnoringOtherApps(true);
}
/// Back to the shelf after a sheet / popover / preview closes.
fn back_to_shelf() { later(0.0, || { let s = &crate::app().shelf; s.hold(-1); if s.panel.isVisible() { s.refocus() } }) }

// ---- editor popover ----
struct Editor { pop: Retained<NSPopover>, tv: Retained<NSTextView>, id: i64 }
thread_local! { static EDITOR: RefCell<Option<Editor>> = const { RefCell::new(None) }; }

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryPopoverDelegate"]
    struct PopDelegate;
    unsafe impl NSObjectProtocol for PopDelegate {}
    unsafe impl NSPopoverDelegate for PopDelegate {
        #[unsafe(method(popoverDidClose:))]
        fn did_close(&self, _n: &NSNotification) { EDITOR.with(|e| e.borrow_mut().take()); back_to_shelf(); }
    }
);
thread_local! { static POP_DEL: Retained<PopDelegate> = unsafe { msg_send![PopDelegate::alloc(mtm()), init] }; }

/// Text editor in a popover: monospaced for code-ish text, ⌘↩ saves, esc cancels.
pub fn edit_text(card: &CardView) {
    let r = card.row();
    let text = plain_text(r.id).unwrap_or(r.title.clone());
    let m = mtm();
    let v = NSView::initWithFrame(NSView::alloc(m), rect(0.0, 0.0, 440.0, 280.0));
    let sc = NSScrollView::initWithFrame(NSScrollView::alloc(m), rect(14.0, 54.0, 412.0, 212.0));
    let code = text.contains('{') || text.contains(';') || text.starts_with('/') || text.starts_with('$') || text.contains("    ");
    let tv = NSTextView::initWithFrame(NSTextView::alloc(m), rect(0.0, 0.0, 412.0, 212.0));
    tv.setString(&ns(&text));
    let f = if code { mono(12.0, w::regular()) } else { font(13.0, w::regular()) };
    tv.setFont(Some(&f));
    tv.setRichText(false); tv.setAllowsUndo(true);
    tv.setAutomaticQuoteSubstitutionEnabled(false); tv.setAutomaticDashSubstitutionEnabled(false);
    tv.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    tv.setTextContainerInset(NSSize::new(6.0, 6.0));
    sc.setDocumentView(Some(&tv)); sc.setHasVerticalScroller(true); sc.setBorderType(NSBorderType::BezelBorder); sc.setDrawsBackground(true);
    v.addSubview(&sc);
    let save = crate::glass::button("Save", true, save_editor);
    save.setKeyEquivalent(&ns("\r")); save.setKeyEquivalentModifierMask(NSEventModifierFlags::Command); save.setToolTip(Some(&ns("Save (⌘↩)")));
    let cancel = crate::glass::button("Cancel", false, || {
        // clone out first: closing delivers popoverDidClose:, which takes the editor
        let pop = EDITOR.with(|e| e.borrow().as_ref().map(|ed| ed.pop.clone()));
        if let Some(p) = pop { unsafe { p.performClose(None) } }
    });
    cancel.setKeyEquivalent(&ns("\u{1b}"));
    save.setFrame(rect(340.0, 14.0, 86.0, 28.0)); cancel.setFrame(rect(248.0, 14.0, 86.0, 28.0));
    let hint = label("⌘↩ Save   esc Cancel", 11.0, w::regular(), &NSColor::tertiaryLabelColor());
    hint.setFrame(rect(16.0, 20.0, 160.0, 16.0));
    v.addSubview(&save); v.addSubview(&cancel); v.addSubview(&hint);
    let vc = NSViewController::new(m);
    vc.setView(&v);
    let pop = NSPopover::new(m);
    pop.setBehavior(NSPopoverBehavior::ApplicationDefined);
    pop.setAnimates(true);
    pop.setContentViewController(Some(&vc));
    POP_DEL.with(|d| pop.setDelegate(Some(ProtocolObject::from_ref(&**d))));
    crate::app().shelf.hold(1);
    activate();
    pop.showRelativeToRect_ofView_preferredEdge(card.bounds(), card, NSRectEdge::MaxY);
    if let Some(w) = tv.window() { w.makeKeyWindow(); w.makeFirstResponder(Some(&tv)); }
    EDITOR.with(|e| *e.borrow_mut() = Some(Editor { pop, tv, id: r.id }));
}
fn save_editor() {
    let Some((id, text, pop)) = EDITOR.with(|e| e.borrow().as_ref().map(|ed| (ed.id, ed.tv.string().to_string(), ed.pop.clone()))) else { return };
    crate::app().store.update_text(id, &text);
    crate::visual::forget(id);
    unsafe { pop.performClose(None) };
    crate::app().shelf.refresh_after_change();
}

// ---- Quick Look ----
thread_local! { static QL_URL: RefCell<Option<Retained<NSURL>>> = const { RefCell::new(None) }; static QL_OBS: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>> = const { RefCell::new(None) }; }
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryQLSource"]
    struct QlSource;
    unsafe impl NSObjectProtocol for QlSource {}
    unsafe impl QLPreviewPanelDataSource for QlSource {
        #[unsafe(method(numberOfPreviewItemsInPreviewPanel:))]
        fn count(&self, _p: Option<&QLPreviewPanel>) -> NSInteger { if QL_URL.with(|u| u.borrow().is_some()) { 1 } else { 0 } }
        #[unsafe(method_id(previewPanel:previewItemAtIndex:))]
        fn item_at(&self, _p: Option<&QLPreviewPanel>, _i: NSInteger) -> Option<Retained<ProtocolObject<dyn QLPreviewItem>>> {
            QL_URL.with(|u| u.borrow().clone()).map(ProtocolObject::from_retained)
        }
    }
);
thread_local! { static QL_SRC: Retained<QlSource> = unsafe { msg_send![QlSource::alloc(mtm()), init] }; }

fn temp_file(id: i64, ext: &str, bytes: &[u8]) -> Option<Retained<NSURL>> {
    let p = std::env::temp_dir().join(format!("Pastry-{id}.{ext}"));
    std::fs::write(&p, bytes).ok()?;
    Some(NSURL::fileURLWithPath(&ns(p.to_str()?)))
}
fn preview_url(r: &Row) -> Option<Retained<NSURL>> {
    if let Some(f) = file_urls(r.id).into_iter().next() { return Some(f); }
    match r.kind.as_str() {
        "image" => crate::app().store.flavor(r.id, store::T_PNG).and_then(|d| temp_file(r.id, "png", &d)),
        _ => plain_text(r.id).and_then(|t| temp_file(r.id, "txt", t.as_bytes())),
    }
}
/// Toggle a Quick Look preview of the card (Space, like Finder).
pub fn quick_look(card: &CardView) {
    let m = mtm();
    unsafe {
        if QLPreviewPanel::sharedPreviewPanelExists(m) {
            let ql = QLPreviewPanel::sharedPreviewPanel(m);
            // close (not orderOut): the will-close observer releases the shelf's hold and refocuses it
            if let Some(ql) = ql { if ql.isVisible() { ql.close(); return; } }
        }
    }
    let Some(url) = preview_url(&card.row()) else { return };
    QL_URL.with(|u| *u.borrow_mut() = Some(url));
    let Some(ql) = (unsafe { QLPreviewPanel::sharedPreviewPanel(m) }) else { return };
    QL_SRC.with(|s| unsafe { ql.setDataSource(Some(ProtocolObject::from_ref(&**s))) });
    unsafe { ql.reloadData() };
    crate::app().shelf.hold(1);
    let nc = NSNotificationCenter::defaultCenter();
    let tok = observe(&nc, unsafe { NSWindowWillCloseNotification }, Some(&ql), |_| {
        if let Some(t) = QL_OBS.with(|o| o.borrow_mut().take()) { unobserve(&NSNotificationCenter::defaultCenter(), &t); }
        back_to_shelf();
    });
    if let Some(old) = QL_OBS.with(|o| o.borrow_mut().replace(tok)) { unobserve(&nc, &old); crate::app().shelf.hold(-1); }
    activate();
    ql.makeKeyAndOrderFront(None);
}

// ---- Share ----
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryShareDelegate"]
    struct ShareDelegate;
    unsafe impl NSObjectProtocol for ShareDelegate {}
    unsafe impl NSSharingServicePickerDelegate for ShareDelegate {
        #[unsafe(method(sharingServicePicker:didChooseSharingService:))]
        fn chose(&self, _p: &NSSharingServicePicker, _s: Option<&NSSharingService>) { back_to_shelf() }
    }
);
thread_local! {
    static SHARE_DEL: Retained<ShareDelegate> = unsafe { msg_send![ShareDelegate::alloc(mtm()), init] };
    static PICKER: RefCell<Option<Retained<NSSharingServicePicker>>> = const { RefCell::new(None) };
}
pub fn share(card: &CardView) {
    let r = card.row();
    let mut items: Vec<Retained<AnyObject>> = file_urls(r.id).into_iter().map(|u| unsafe { Retained::cast_unchecked(u) }).collect();
    if items.is_empty() {
        if r.kind == "image" { if let Some(u) = preview_url(&r) { items.push(unsafe { Retained::cast_unchecked(u) }) } }
        else if let Some(t) = plain_text(r.id) { items.push(unsafe { Retained::cast_unchecked(ns(&t)) }) }
    }
    if items.is_empty() { return; }
    let picker = unsafe { NSSharingServicePicker::initWithItems(NSSharingServicePicker::alloc(), &NSArray::from_retained_slice(&items)) };
    SHARE_DEL.with(|d| picker.setDelegate(Some(ProtocolObject::from_ref(&**d))));
    crate::app().shelf.hold(1);
    picker.showRelativeToRect_ofView_preferredEdge(card.bounds(), card, NSRectEdge::MaxY);
    PICKER.with(|p| *p.borrow_mut() = Some(picker));
}

/// Debug (PASTRY_AUTOMENU=menu|edit|editsave): open the context menu / editor on the first history card.
pub fn debug(what: &str) {
    let Some(c) = crate::app().shelf.first_card() else { return };
    match what {
        "menu" => { if let Some(m) = card_menu(&c) { m.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(116.0, 132.0), Some(&c)); } }
        "ql" => quick_look(&c),
        _ => {
            edit_text(&c);
            if what == "editsave" {
                later(1.5, || {
                    EDITOR.with(|e| if let Some(ed) = e.borrow().as_ref() { let s = format!("{} (edited)", ed.tv.string()); ed.tv.setString(&ns(&s)); });
                    save_editor();
                });
            }
        }
    }
}

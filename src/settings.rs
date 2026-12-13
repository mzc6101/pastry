//! Settings window (General / Shortcuts / History) and the shortcut recorder control.
//! Built on first use and kept for the life of the app; nothing here runs while the window is closed.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::glass::{self, Banner, Tile};
use crate::prefs::{self, HotKey, CMD, CONTROL, OPTION};
use crate::util::*;
use crate::{hotkey, login, suggest};

const WIDTH: f64 = 540.0;

// ---- shortcut recorder: click, then press a combination (needs ⌘, ⌃ or ⌥). Esc cancels. ----
pub struct RecIvars { recording: Cell<bool>, key: Cell<HotKey>, on_change: RefCell<Option<Box<dyn Fn(HotKey)>>> }
define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryShortcutRecorder"]
    #[ivars = RecIvars]
    struct Recorder;
    impl Recorder {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool { true }
        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.set_recording(false);
            unsafe { msg_send![super(self), resignFirstResponder] }
        }
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, e: &NSEvent) -> bool {
            if self.ivars().recording.get() { self.capture(e) } else { unsafe { msg_send![super(self), performKeyEquivalent: e] } }
        }
        #[unsafe(method(keyDown:))]
        fn key_down(&self, e: &NSEvent) {
            if !self.ivars().recording.get() || !self.capture(e) { unsafe { let _: () = msg_send![super(self), keyDown: e]; } }
        }
        #[unsafe(method(begin:))]
        fn begin(&self, _sender: Option<&AnyObject>) {
            self.set_recording(true);
            let me: &NSResponder = self;
            if let Some(w) = self.window() { w.makeFirstResponder(Some(me)); }
        }
    }
);
impl Recorder {
    fn new() -> Retained<Self> {
        let this = Self::alloc(mtm()).set_ivars(RecIvars { recording: Cell::new(false), key: Cell::new(prefs::hot_key()), on_change: RefCell::new(None) });
        let b: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        glass::style(&b, false, false);
        unsafe { b.setTarget(Some(&b)); b.setAction(Some(sel!(begin:))); }
        b.refresh();
        b
    }
    fn refresh(&self) {
        let iv = self.ivars();
        self.setTitle(&ns(&if iv.recording.get() { "Type shortcut…".to_string() } else { iv.key.get().display() }));
    }
    fn set_key(&self, k: HotKey) { self.ivars().key.set(k); self.refresh(); }
    fn on_change(&self, f: impl Fn(HotKey) + 'static) { *self.ivars().on_change.borrow_mut() = Some(Box::new(f)); }
    /// While recording, the live global hotkey is parked so pressing it reaches the recorder instead of toggling the shelf.
    fn set_recording(&self, on: bool) {
        if self.ivars().recording.replace(on) == on { return; }
        self.refresh();
        if on { suspend_hotkey() } else { resume_hotkey() }
    }
    fn capture(&self, e: &NSEvent) -> bool {
        let mods = HotKey::carbon_mods(e.modifierFlags());
        if e.keyCode() == 53 && mods == 0 { self.set_recording(false); return true; }
        if mods & (CMD | CONTROL | OPTION) == 0 { NSBeep(); return true; }
        self.set_recording(false);
        let k = HotKey { code: e.keyCode() as u32, mods };
        if let Some(f) = self.ivars().on_change.borrow().as_ref() { f(k) }
        true
    }
}

/// Carbon delivers a registered hotkey before the key window sees it, so the live key is unregistered while recording.
fn suspend_hotkey() { hotkey::suspend() }
fn resume_hotkey() { hotkey::resume(); }

// ---- ignored apps table ----
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PastryIgnoredAppsSource"]
    struct AppsSource;
    unsafe impl NSObjectProtocol for AppsSource {}
    unsafe impl NSTableViewDataSource for AppsSource {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn rows(&self, _t: &NSTableView) -> NSInteger { prefs::ignored_apps().len() as NSInteger }
    }
    unsafe impl NSControlTextEditingDelegate for AppsSource {}
    unsafe impl NSTableViewDelegate for AppsSource {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for(&self, _t: &NSTableView, _c: Option<&NSTableColumn>, row: NSInteger) -> Option<Retained<NSView>> {
            prefs::ignored_apps().get(row as usize).map(|id| {
                let name = crate::visual::app_url(id).and_then(|u| u.path()).map(|p| NSFileManager::defaultManager().displayNameAtPath(&p).to_string());
                let text = match name { Some(n) => format!("{n}  ({id})"), None => id.clone() };
                Retained::into_super(Retained::into_super(NSTextField::labelWithString(&ns(&text), mtm())))
            })
        }
    }
);

struct Settings {
    win: Retained<NSWindow>,
    tabs: Retained<NSTabViewController>,
    pages: Vec<Retained<NSViewController>>,
    recorder: Retained<Recorder>,
    hk_status: Retained<NSTextField>,
    login_box: Retained<NSSwitch>,
    login_note: Retained<NSTextField>,
    sound_box: Retained<NSSwitch>,
    plain_box: Retained<NSSwitch>,
    suggest_box: Retained<NSSwitch>,
    suggest_caption: Retained<NSTextField>,
    table: Retained<NSTableView>,
    app_field: Retained<NSTextField>,
    retention: Retained<NSPopUpButton>,
    max_field: Retained<NSTextField>,
    pin_box: Retained<NSSwitch>,
    count_label: Retained<NSTextField>,
    banner: Rc<Banner>,
    banner_row: Retained<NSView>,
    banner_w: Retained<NSLayoutConstraint>,
    holding_ax: Cell<bool>,
    _source: Retained<AppsSource>,
}

thread_local! { static S: Cell<Option<&'static Settings>> = const { Cell::new(None) }; }
/// The window if it has been built (callbacks use this, so they never build it).
fn cur() -> Option<&'static Settings> { S.with(|s| s.get()) }
fn get() -> &'static Settings {
    if let Some(s) = cur() { return s; }
    let s: &'static Settings = Box::leak(Box::new(build()));
    S.with(|c| c.set(Some(s)));
    s.fit_pages();
    s.win.center();
    s
}

pub fn show() { get().present() }
/// Select a tab (0 General, 1 Shortcuts, 2 History) and show the window.
pub fn show_tab(i: usize) {
    let s = get();
    s.tabs.setSelectedTabViewItemIndex(i.min(s.pages.len() - 1) as NSInteger);
    if s.win.isVisible() { s.fit_pages() } else { s.present() }
}
/// The saved hotkey could not be registered at launch.
pub fn report_hotkey_failure(st: i32, k: HotKey) {
    let s = get();
    s.hk_status.setHidden(false);
    s.hk_status.setTextColor(Some(&NSColor::systemRedColor()));
    s.hk_status.setStringValue(&ns(&format!("{} Pick another shortcut.", hotkey::explain(st, k))));
    s.tabs.setSelectedTabViewItemIndex(1);
    s.fit_pages();
}

// ---- layout helpers (grouped forms) ----
fn act(c: Retained<NSLayoutConstraint>) { c.setActive(true) }
fn eq_width(a: &NSView, b: &NSView, c: f64) { act(a.widthAnchor().constraintEqualToAnchor_constant(&b.widthAnchor(), c)) }
fn stack(views: &[&NSView], vertical: bool, spacing: f64) -> Retained<NSStackView> {
    let s = NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm());
    s.setOrientation(if vertical { NSUserInterfaceLayoutOrientation::Vertical } else { NSUserInterfaceLayoutOrientation::Horizontal });
    s.setAlignment(if vertical { NSLayoutAttribute::Leading } else { NSLayoutAttribute::CenterY });
    s.setSpacing(spacing);
    s
}
fn insets(top: f64, left: f64, bottom: f64, right: f64) -> NSEdgeInsets { NSEdgeInsets { top, left, bottom, right } }
fn hug(v: &NSView, p: f32) { v.setContentHuggingPriority_forOrientation(p, NSLayoutConstraintOrientation::Horizontal) }
fn on() -> NSControlStateValue { NSControlStateValueOn }
fn off() -> NSControlStateValue { NSControlStateValueOff }
fn state(b: bool) -> NSControlStateValue { if b { on() } else { off() } }

fn page(views: &[&NSView]) -> Retained<NSView> {
    let bx = NSView::initWithFrame(NSView::alloc(mtm()), NSRect::ZERO);
    let s = stack(views, true, 16.0);
    s.setTranslatesAutoresizingMaskIntoConstraints(false);
    bx.addSubview(&s);
    act(s.topAnchor().constraintEqualToAnchor_constant(&bx.topAnchor(), 20.0));
    act(s.bottomAnchor().constraintEqualToAnchor_constant(&bx.bottomAnchor(), -22.0));
    act(s.leadingAnchor().constraintEqualToAnchor_constant(&bx.leadingAnchor(), 24.0));
    act(s.trailingAnchor().constraintEqualToAnchor_constant(&bx.trailingAnchor(), -24.0));
    for v in views { eq_width(v, &s, 0.0) }
    bx
}
/// Rounded grouped section with an optional small header; rows separated by hairlines.
fn group(title: Option<&str>, rows: &[&NSView]) -> Retained<NSView> {
    let m = mtm();
    let inner = stack(&[], true, 0.0);
    inner.setTranslatesAutoresizingMaskIntoConstraints(false);
    let tile = Tile::new(14.0, dyn_color(black(0.035), white(0.06)), Some(dyn_color(black(0.07), white(0.09))), false);
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            let sep = NSBox::initWithFrame(NSBox::alloc(m), NSRect::ZERO);
            sep.setBoxType(NSBoxType::Separator);
            inner.addArrangedSubview(&sep);
            eq_width(&sep, &inner, -28.0);
        }
        inner.addArrangedSubview(r);
        eq_width(r, &inner, 0.0);
    }
    tile.addSubview(&inner);
    act(inner.topAnchor().constraintEqualToAnchor(&tile.topAnchor()));
    act(inner.bottomAnchor().constraintEqualToAnchor(&tile.bottomAnchor()));
    act(inner.leadingAnchor().constraintEqualToAnchor_constant(&tile.leadingAnchor(), 14.0));
    act(inner.trailingAnchor().constraintEqualToAnchor(&tile.trailingAnchor()));
    let Some(title) = title else { return Retained::into_super(tile) };
    let h = label(&title.to_uppercase(), 11.0, w::semibold(), &NSColor::secondaryLabelColor());
    let head = stack(&[&h], false, 0.0);
    head.setEdgeInsets(insets(0.0, 6.0, 0.0, 0.0));
    let s = stack(&[&head, &tile], true, 6.0);
    eq_width(&tile, &s, 0.0);
    Retained::into_super(s)
}
fn caption(text: &str) -> Retained<NSTextField> {
    let n = NSTextField::wrappingLabelWithString(&ns(text), mtm());
    n.setFont(Some(&font(11.0, w::regular())));
    n.setTextColor(Some(&NSColor::secondaryLabelColor()));
    n.setPreferredMaxLayoutWidth(300.0);
    n
}
/// One form row: label (+ optional caption) on the left, control on the right.
fn form_row(text: &str, cap: Option<&NSTextField>, control: &NSView) -> Retained<NSView> {
    let l = label(text, 13.0, w::regular(), &NSColor::labelColor());
    let left = stack(&[&l], true, 2.0);
    if let Some(c) = cap { left.addArrangedSubview(c); }
    let r = stack(&[&left, control], false, 12.0);
    r.setEdgeInsets(insets(10.0, 0.0, 10.0, 14.0));
    r.setDistribution(NSStackViewDistribution::Fill);
    hug(&left, 1.0);
    hug(control, NSLayoutPriorityRequired);
    Retained::into_super(r)
}
fn note(text: &str) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&ns(text), mtm());
    l.setFont(Some(&font(11.0, w::regular())));
    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    l.setPreferredMaxLayoutWidth(WIDTH - 60.0);
    l
}
fn switch(initial: bool, f: impl Fn(bool) + 'static) -> Retained<NSSwitch> {
    let s = NSSwitch::new(mtm());
    s.setState(state(initial));
    let me = Weak::from_retained(&s);
    on_action(&s, move || if let Some(s) = me.load() { f(s.state() == on()) });
    s
}
fn button(title: &str, f: impl Fn() + 'static) -> Retained<NSButton> { glass::button(title, false, f) }
fn with<F: Fn(&'static Settings) + 'static>(f: F) -> impl Fn() + 'static { move || if let Some(s) = cur() { f(s) } }

fn build() -> Settings {
    let m = mtm();
    let win = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(m), rect(0.0, 0.0, WIDTH, 480.0),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable, NSBackingStoreType::Buffered, false)
    };
    win.setTitle(&ns("Pastry Settings"));
    unsafe { win.setReleasedWhenClosed(false) };
    win.setAutorecalculatesKeyViewLoop(true);

    // ---- General ----
    let login_box = NSSwitch::new(m);
    on_action(&login_box, with(|s| s.toggle_login()));
    let login_note = NSTextField::wrappingLabelWithString(&ns(""), m);
    login_note.setFont(Some(&font(11.0, w::regular())));
    login_note.setTextColor(Some(&NSColor::secondaryLabelColor()));
    login_note.setPreferredMaxLayoutWidth(WIDTH - 60.0);
    let sound_box = switch(prefs::play_sound(), prefs::set_play_sound);
    let plain_box = switch(prefs::plain_paste(), prefs::set_plain_paste);
    let suggest_box = switch(prefs::smart_suggestions(), |v| {
        prefs::set_smart_suggestions(v);
        crate::app().shelf.sync_suggestions_pref(false);
    });
    let suggest_caption = caption(&suggest::status_text());

    let source: Retained<AppsSource> = unsafe { msg_send![AppsSource::alloc(m), init] };
    let table = NSTableView::new(m);
    table.addTableColumn(&NSTableColumn::initWithIdentifier(NSTableColumn::alloc(m), &ns("app")));
    table.setHeaderView(None);
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(&*source)));
        table.setDelegate(Some(ProtocolObject::from_ref(&*source)));
    }
    table.setBackgroundColor(&NSColor::clearColor());
    table.setStyle(NSTableViewStyle::Plain);
    let sc = NSScrollView::initWithFrame(NSScrollView::alloc(m), NSRect::ZERO);
    sc.setDocumentView(Some(&table));
    sc.setHasVerticalScroller(true);
    sc.setDrawsBackground(false);
    sc.setBorderType(NSBorderType::NoBorder);
    act(sc.heightAnchor().constraintEqualToConstant(96.0));
    let app_field = NSTextField::initWithFrame(NSTextField::alloc(m), NSRect::ZERO);
    app_field.setPlaceholderString(Some(&ns("com.example.app")));
    app_field.setControlSize(NSControlSize::Regular);
    app_field.setBezelStyle(NSTextFieldBezelStyle::RoundedBezel);
    on_action(&app_field, with(|s| s.add_ignored(&s.app_field.stringValue().to_string()))); // ↩ adds
    let add = button("Add", with(|s| s.add_ignored(&s.app_field.stringValue().to_string())));
    let choose = button("Choose App…", with(|s| s.choose_app()));
    let remove = button("Remove", with(|s| s.remove_app()));
    let actions = stack(&[&app_field, &add, &choose, &remove], false, 8.0);
    actions.setEdgeInsets(insets(10.0, 0.0, 10.0, 14.0));
    hug(&app_field, NSLayoutPriorityDefaultLow);
    // two lines, so the footer fits the 540pt window next to its buttons
    let about = NSTextField::wrappingLabelWithString(&ns(&format!("Pastry {}, a clipboard history manager.\n© 2026 Manav Chordia", app_version())), m);
    about.setFont(Some(&font(11.0, w::regular())));
    about.setTextColor(Some(&NSColor::tertiaryLabelColor()));
    about.setPreferredMaxLayoutWidth(260.0);
    let replay = button("Replay Onboarding…", crate::onboarding::show);
    let quit = button("Quit Pastry", || NSApplication::sharedApplication(mtm()).terminate(None));
    let foot = stack(&[&about, &replay, &quit], false, 8.0);
    hug(&about, NSLayoutPriorityDefaultLow);

    let banner = Banner::new();
    let bview = &banner.view;
    bview.setTranslatesAutoresizingMaskIntoConstraints(false);
    act(bview.heightAnchor().constraintEqualToConstant(34.0));
    let banner_row = NSView::initWithFrame(NSView::alloc(m), NSRect::ZERO);
    banner_row.addSubview(bview);
    act(bview.leadingAnchor().constraintEqualToAnchor(&banner_row.leadingAnchor()));
    act(bview.topAnchor().constraintEqualToAnchor(&banner_row.topAnchor()));
    act(bview.bottomAnchor().constraintEqualToAnchor(&banner_row.bottomAnchor()));
    act(banner_row.heightAnchor().constraintEqualToConstant(34.0));
    let banner_w = bview.widthAnchor().constraintEqualToConstant(bview.frame().size.width.max(1.0));
    banner_w.setActive(true);
    banner_row.setHidden(bview.isHidden());
    banner.on_layout(with(|s| {
        s.banner_w.setConstant(s.banner.view.frame().size.width);
        s.banner_row.setHidden(s.banner.view.isHidden());
        s.fit_pages();
    }));

    let general = page(&[
        &banner_row,
        &group(Some("Startup"), &[&form_row("Launch Pastry at login", None, &login_box)]),
        &login_note,
        &group(Some("Pasting"), &[
            &form_row("Play sound on copy", None, &sound_box),
            &form_row("Paste as plain text by default", Some(&caption("Hold ⇧ with Return to paste the other way.")), &plain_box),
        ]),
        &group(Some("Suggestions"), &[&form_row("Smart suggestions (on-device)", Some(&suggest_caption), &suggest_box)]),
        &group(Some("Ignored apps (never recorded)"), &[&sc, &actions]),
        &foot,
    ]);

    // ---- Shortcuts ----
    let recorder = Recorder::new();
    act(recorder.widthAnchor().constraintEqualToConstant(150.0));
    recorder.on_change(|k| if let Some(s) = cur() { s.apply(k) });
    let reset = button(&format!("Reset to {}", HotKey::DEFAULT.display()), with(|s| s.apply(HotKey::DEFAULT)));
    let hk_status = note("");
    hk_status.setHidden(true);
    let keys: Vec<Retained<NSView>> = [
        ("↩", "Paste"), ("⇧↩", "Paste the other way (plain / rich)"), ("⌘1 – ⌘9", "Paste a card"),
        ("⌘-click / ⇧-click", "Select several cards, then ↩ pastes them in order"), ("⌘P", "Pin or unpin"),
        ("⇥", "Switch Clipboard / Pinned"), ("⇧→ / ⇧←", "Jump to suggestions / back to history"), ("␣", "Quick Look the selected card"),
        ("⌘C", "Copy the selected card"), ("⌘O", "Open a link or file"), ("⌫", "Delete the selected card"),
        ("right-click", "Card menu"), ("⌘,", "Settings"), ("esc", "Close"),
    ].iter().map(|(k, d)| {
        let t = label(k, 12.0, w::medium(), &NSColor::secondaryLabelColor());
        t.setFont(Some(&mono(12.0, w::medium())));
        form_row(d, None, &t)
    }).collect();
    let key_refs: Vec<&NSView> = keys.iter().map(|v| &**v).collect();
    let shortcuts = page(&[
        &group(Some("Show clipboard history"), &[&form_row("Shortcut", None, &stack(&[&recorder, &reset], false, 8.0))]),
        &hk_status,
        &note("Click the shortcut, then press the new combination (it needs ⌘, ⌃ or ⌥). Esc cancels. Changes apply immediately."),
        &group(Some("In the shelf"), &key_refs),
    ]);

    // ---- History ----
    let retention = NSPopUpButton::new(m);
    for (t, d) in [("1 day", 1), ("1 week", 7), ("1 month", 30), ("1 year", 365), ("Forever", 0)] {
        retention.addItemWithTitle(&ns(t));
        if let Some(i) = retention.lastItem() { i.setTag(d) }
    }
    on_action(&retention, with(|s| {
        prefs::set_retention_days(s.retention.selectedItem().map(|i| i.tag() as i64).unwrap_or(0));
        s.enforce_and_refresh();
    }));
    let fmt = NSNumberFormatter::new();
    fmt.setMinimum(Some(&NSNumber::new_i64(10)));
    fmt.setMaximum(Some(&NSNumber::new_i64(1_000_000)));
    fmt.setAllowsFloats(false);
    let max_field = NSTextField::initWithFrame(NSTextField::alloc(m), NSRect::ZERO);
    max_field.setFormatter(Some(&fmt));
    max_field.setAlignment(NSTextAlignment::Right);
    max_field.setBezelStyle(NSTextFieldBezelStyle::RoundedBezel);
    if let Some(cell) = max_field.cell() { cell.setSendsActionOnEndEditing(true); } // tabbing away applies too
    act(max_field.widthAnchor().constraintEqualToConstant(80.0));
    on_action(&max_field, with(|s| {
        prefs::set_max_items((s.max_field.integerValue() as i64).max(10));
        s.max_field.setIntegerValue(prefs::max_items() as NSInteger);
        s.enforce_and_refresh();
    }));
    let pin_box = switch(prefs::keep_pinned(), |v| { prefs::set_keep_pinned(v); if let Some(s) = cur() { s.enforce_and_refresh() } });
    let count_label = label("", 12.0, w::regular(), &NSColor::secondaryLabelColor());
    let clear = button("Clear history now…", with(|s| s.clear_now()));
    let history = page(&[
        &group(Some("Retention"), &[
            &form_row("Keep history for", None, &retention),
            &form_row("Maximum items", Some(&caption("The oldest are removed first.")), &max_field),
            &form_row("Keep pinned items when clearing", Some(&caption("Applies to automatic cleanup and to “Clear history now”.")), &pin_box),
        ]),
        &group(None, &[&form_row("Stored", None, &count_label), &form_row("Clear history", None, &clear)]),
    ]);

    // ---- tabs ----
    let tabs = NSTabViewController::new(m);
    tabs.setTabStyle(NSTabViewControllerTabStyle::Toolbar);
    let mut pages = vec![];
    for (name, sym, content) in [("General", "gearshape", general), ("Shortcuts", "command", shortcuts), ("History", "clock.arrow.circlepath", history)] {
        let vc = NSViewController::new(m);
        vc.setView(&content);
        vc.setTitle(Some(&ns(name)));
        let item = NSTabViewItem::tabViewItemWithViewController(&vc);
        item.setLabel(&ns(name));
        item.setImage(NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(sym), Some(&ns(name))).as_deref());
        tabs.addTabViewItem(&item);
        pages.push(vc);
    }
    win.setContentViewController(Some(&tabs));

    let nc = NSNotificationCenter::defaultCenter();
    keep(observe(&nc, unsafe { NSWindowWillCloseNotification }, Some(&win), |_| if let Some(s) = cur() {
        s.recorder.set_recording(false);
        if s.holding_ax.replace(false) { glass::ax::release(); }
    }));

    Settings {
        win, tabs, pages, recorder, hk_status, login_box, login_note, sound_box, plain_box, suggest_box, suggest_caption, table, app_field,
        retention, max_field, pin_box, count_label, banner, banner_row, banner_w, holding_ax: Cell::new(false), _source: source,
    }
}

impl Settings {
    fn present(&'static self) {
        self.refresh_login();
        self.refresh_history();
        self.table.reloadData();
        self.sound_box.setState(state(prefs::play_sound()));
        self.plain_box.setState(state(prefs::plain_paste()));
        self.suggest_box.setState(state(prefs::smart_suggestions()));
        self.refresh_model_status(0);
        if !self.holding_ax.replace(true) { glass::ax::hold(); }
        self.banner.update();
        self.fit_pages();
        bring_front(&self.win);
        log("settings shown");
    }
    /// Size each tab to its content (the toolbar tab controller animates the window to the selected page's size).
    fn fit_pages(&self) {
        for vc in &self.pages {
            let v = vc.view();
            v.layoutSubtreeIfNeeded();
            vc.setPreferredContentSize(NSSize::new(WIDTH, v.fittingSize().height));
        }
        let i = self.tabs.selectedTabViewItemIndex();
        if i >= 0 && self.win.isVisible() {
            if let Some(vc) = self.pages.get(i as usize) { self.win.setContentSize(vc.preferredContentSize()); }
        }
    }
    /// The model check runs in the background on first ask; show its answer when it lands.
    fn refresh_model_status(&self, tries: u32) {
        let t = suggest::status_text();
        if self.suggest_caption.stringValue().to_string() != t { self.suggest_caption.setStringValue(&ns(&t)); self.fit_pages(); }
        if t.starts_with("Checking") && tries < 20 { later(0.5, move || if let Some(s) = cur() { s.refresh_model_status(tries + 1) }); }
    }

    // ---- General ----
    fn toggle_login(&self) {
        if let Err(e) = login::set(self.login_box.state() == on()) {
            self.login_note.setStringValue(&ns(&format!("Could not change login item: {e}")));
        }
        self.refresh_login();
    }
    fn refresh_login(&self) {
        self.login_box.setState(state(login::enabled()));
        let old = self.login_note.stringValue().to_string();
        let text = if login::requires_approval() { "Approve Pastry in System Settings > General > Login Items.".to_string() }
                   else if old.starts_with("Could") { old } else { String::new() };
        self.login_note.setStringValue(&ns(&text));
        self.login_note.setHidden(text.is_empty());
        self.fit_pages();
    }
    fn add_ignored(&self, id: &str) {
        let id = id.trim();
        let mut apps = prefs::ignored_apps();
        if id.is_empty() || apps.iter().any(|a| a == id) { return; }
        apps.push(id.to_string());
        prefs::set_ignored_apps(&apps);
        self.table.reloadData();
        self.app_field.setStringValue(&ns(""));
    }
    fn remove_app(&self) {
        let row = self.table.selectedRow();
        let mut apps = prefs::ignored_apps();
        if row < 0 || row as usize >= apps.len() { return; }
        apps.remove(row as usize);
        prefs::set_ignored_apps(&apps);
        self.table.reloadData();
    }
    fn choose_app(&self) {
        let p = NSOpenPanel::openPanel(mtm());
        // objc2-app-kit's typed setter sits behind a crate feature this build doesn't enable
        let types = NSArray::from_slice(&[unsafe { objc2_uniform_type_identifiers::UTTypeApplication }]);
        let _: () = unsafe { msg_send![&*p, setAllowedContentTypes: &*types] };
        p.setDirectoryURL(Some(&NSURL::fileURLWithPath(&ns("/Applications"))));
        p.setPrompt(Some(&ns("Ignore")));
        let weak = Weak::from_retained(&p);
        let done = RcBlock::new(move |r: NSModalResponse| {
            if r != NSModalResponseOK { return; }
            let id = weak.load().and_then(|p| p.URL()).and_then(|u| NSBundle::bundleWithURL(&u)).and_then(|b| b.bundleIdentifier());
            if let (Some(id), Some(s)) = (id, cur()) { s.add_ignored(&id.to_string()) }
        });
        p.beginSheetModalForWindow_completionHandler(&self.win, &done);
    }

    // ---- Shortcuts ----
    fn apply(&self, k: HotKey) {
        self.recorder.set_recording(false); // puts the live key back before swapping
        let st = hotkey::register(k);
        self.hk_status.setHidden(false);
        if st == 0 {
            prefs::set_hot_key(k);
            self.recorder.set_key(k);
            self.hk_status.setTextColor(Some(&NSColor::secondaryLabelColor()));
            self.hk_status.setStringValue(&ns(&format!("Saved: {}", k.display())));
        } else {
            let still = hotkey::current().unwrap_or_else(prefs::hot_key);
            self.recorder.set_key(still);
            self.hk_status.setTextColor(Some(&NSColor::systemRedColor()));
            self.hk_status.setStringValue(&ns(&format!("{} Still using {}.", hotkey::explain(st, k), still.display())));
        }
        self.fit_pages();
    }

    // ---- History ----
    fn enforce_and_refresh(&self) {
        crate::app().store.enforce(crate::store::Retention::current(), crate::store::unix_now());
        self.refresh_history();
        crate::app().shelf.refresh_after_change();
    }
    fn refresh_history(&self) {
        self.retention.selectItemWithTag(prefs::retention_days() as NSInteger);
        self.max_field.setIntegerValue(prefs::max_items() as NSInteger);
        self.pin_box.setState(state(prefs::keep_pinned()));
        let n = crate::app().store.count();
        self.count_label.setStringValue(&ns(&format!("{n} item{} stored", if n == 1 { "" } else { "s" })));
    }
    fn clear_now(&self) {
        let a = NSAlert::new(mtm());
        a.setAlertStyle(NSAlertStyle::Warning);
        a.setMessageText(&ns("Clear clipboard history?"));
        a.setInformativeText(&ns(if prefs::keep_pinned() { "All items except pinned ones will be deleted. This cannot be undone." }
                                 else { "All items, including pinned ones, will be deleted. This cannot be undone." }));
        a.addButtonWithTitle(&ns("Clear"));
        a.addButtonWithTitle(&ns("Cancel"));
        let done = RcBlock::new(|r: NSModalResponse| {
            if r != NSAlertFirstButtonReturn { return; }
            crate::app().store.clear_all(prefs::keep_pinned());
            crate::visual::forget_all();
            if let Some(s) = cur() { s.refresh_history() }
            crate::app().shelf.refresh_after_change();
        });
        a.beginSheetModalForWindow_completionHandler(&self.win, Some(&done));
    }
}

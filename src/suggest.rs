//! "Suggested for <App>" tiles. A heuristic ranker answers instantly (microseconds). When Apple Intelligence is available,
//! a tiny Swift helper (FoundationModels has no C/ObjC surface) re-ranks the top candidates in the background; the result
//! is cached per (app, history) so the *next* open is instant and smart. Nothing runs while suggestions are off.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use objc2_app_kit::NSRunningApplication;

use crate::store::Row;
use crate::util::*;

pub const COUNT: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source { Model, Heuristic }
impl Source { pub fn label(&self) -> &'static str { match self { Source::Model => "on-device model", Source::Heuristic => "quick ranking" } } }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cat { Mail, Code, Terminal, Chat, Browser, Finder, Design, Writing, Other }

pub fn category(bundle: &str, title: &str) -> Cat {
    let b = bundle.to_lowercase();
    let t = title.to_lowercase();
    let any = |s: &str, ks: &[&str]| ks.iter().any(|k| s.contains(k));
    if b == "com.apple.finder" { return Cat::Finder; }
    if any(&b, &["terminal", "ghostty", "iterm", "warp", "kitty", "alacritty"]) { return Cat::Terminal; }
    if any(&b, &["xcode", "vscode", "cursor", "jetbrains", "sublime", "zed", "nova"]) { return Cat::Code; }
    if any(&b, &["mail", "outlook", "spark", "superhuman", "mimestream"]) { return Cat::Mail; }
    if any(&b, &["mobilesms", "slack", "discord", "whatsapp", "telegram", "teams", "beeper", "signal"]) { return Cat::Chat; }
    if any(&b, &["figma", "adobe", "sketch", "pixelmator", "preview", "affinity", "shottr", "canva"]) { return Cat::Design; }
    if any(&b, &["safari", "chrome", "firefox", "thebrowser", "brave", "edgemac", "ardia", "arc"]) {
        if any(&t, &["gmail", "outlook", "inbox", "compose", "yahoo mail"]) { return Cat::Mail; }
        if any(&t, &["slack", "whatsapp", "messenger", "discord"]) { return Cat::Chat; }
        if any(&t, &["github", "stack overflow", "codepen"]) { return Cat::Code; }
        if any(&t, &["figma", "canva"]) { return Cat::Design; }
        return Cat::Browser;
    }
    if any(&b, &["textedit", "notes", "pages", "word", "notion", "obsidian", "bear", "keynote"]) { return Cat::Writing; }
    Cat::Other
}

const CMDS: [&str; 30] = ["git", "cd", "ls", "npm", "npx", "brew", "docker", "ssh", "curl", "swift", "swiftc", "make", "sudo", "python", "python3", "pip", "kubectl",
    "cargo", "yarn", "pnpm", "cat", "grep", "open", "kill", "chmod", "node", "xcodebuild", "defaults", "rustc", "go"];
const CODE_MARKS: [&str; 14] = ["{", "};", "func ", "def ", "import ", "=>", "</", "();", "#include", "const ", "let ", "var ", "class ", "return "];
const GREETINGS: [&str; 13] = ["hi ", "hi,", "hello", "dear ", "hey ", "thanks", "thank you", "best", "regards", "sincerely", "cheers", "good morning", "i hope"];

/// `^[^\s@]+@[^\s@]+\.[a-z]{2,}$` (case-insensitive)
pub fn is_email(s: &str) -> bool {
    let Some((user, host)) = s.split_once('@') else { return false };
    if user.is_empty() || host.contains('@') || s.chars().any(char::is_whitespace) { return false; }
    let Some(dot) = host.rfind('.') else { return false };
    let (name, tld) = (&host[..dot], &host[dot + 1..]);
    !name.is_empty() && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
}
/// `^#?[0-9a-f]{6}$` (case-insensitive)
pub fn is_hex_color(s: &str) -> bool { let h = s.strip_prefix('#').unwrap_or(s); h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()) }

pub fn score(r: &Row, rank: usize, cat: Cat) -> f64 {
    let text = r.text().trim();
    let low = text.to_lowercase();
    let len = text.chars().count();
    let token = !text.contains(' ') && !text.contains('\n');
    let email = token && is_email(text);
    let (link, image, file, plain) = (r.kind == "link", r.kind == "image", r.kind == "file", r.kind == "text");
    let first = low.split([' ', '\n']).find(|s| !s.is_empty()).unwrap_or("");
    let command = plain && (CMDS.contains(&first) || low.starts_with("$ "));
    let path = plain && (text.starts_with('/') || text.starts_with("~/")) && len < 200 && !text.contains('\n');
    let code = plain && !command && CODE_MARKS.iter().filter(|m| text.contains(*m)).count() >= 2;
    let greeting = (plain && GREETINGS.iter().any(|g| low.starts_with(g) || low.contains(&format!("\n{g}")))) || low.contains("regards,") || low.contains("best,");
    let paragraph = plain && len > 80 && !code && !command;
    let mut s = 3.0 / (1.0 + 0.25 * rank as f64); // recency
    let mut add = |b: bool, v: f64| if b { s += v };
    match cat {
        Cat::Mail => { add(email, 4.0); add(greeting, 3.0); add(paragraph, 2.0); add(link, 1.0); add(image, 0.5); add(code || command, -2.0) }
        Cat::Terminal => { add(command, 5.0); add(path, 3.5); add(code, 2.0); add(link, 0.5); add(paragraph, -1.0); add(image || file, -1.0) }
        Cat::Code => { add(code, 4.5); add(command, 3.0); add(path, 3.0); add(link, 1.0); add(paragraph, -0.5); add(image, -0.5) }
        Cat::Chat => { add(plain && len < 200 && !code, 2.0); add(link, 2.5); add(image, 1.0); add(code, -1.0); add(len > 600, -1.5) }
        Cat::Browser => { add(link, 5.0); add(email, 1.0); add(plain && len < 80, 1.0); add(code, -1.0) }
        Cat::Finder => { add(file, 5.0); add(image, 2.0); add(path, 2.5) }
        Cat::Design => { add(image, 5.0); add(file, 1.5); add(is_hex_color(text), 3.0) }
        Cat::Writing => { add(paragraph, 2.0); add(plain, 1.0); add(greeting, 1.0); add(image, 0.5); add(code || command, -1.0) }
        Cat::Other => {}
    }
    s
}
pub fn heuristic(rows: &[Row], bundle: &str, title: &str, limit: usize) -> Vec<i64> {
    let cat = category(bundle, title);
    let mut ranked: Vec<(i64, f64)> = rows.iter().take(40).enumerate().map(|(i, r)| (r.id, score(r, i, cat))).collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked.into_iter().take(limit).map(|x| x.0).collect()
}

// ---- cache + entry point ----
thread_local! {
    /// picks per (app, recent history); `settled` once the background refinement (window title, model) has run
    static CACHE: RefCell<HashMap<String, Entry>> = RefCell::new(HashMap::new());
    static INFLIGHT: RefCell<Option<String>> = const { RefCell::new(None) };
    static GEN: Cell<u64> = const { Cell::new(0) };
    static MODEL: RefCell<Option<(bool, String)>> = const { RefCell::new(None) };
    static CHECKING: Cell<bool> = const { Cell::new(false) };
}
#[derive(Clone)]
struct Entry { ids: Vec<i64>, src: Source, settled: bool }
fn key(bundle: &str, rows: &[Row]) -> String {
    format!("{bundle}|{}", rows.iter().take(20).map(|r| r.id.to_string()).collect::<Vec<_>>().join(","))
}
/// Instant picks for the app: cached (maybe model-refined) result, else the heuristic. May start a background refinement.
pub fn pick(app: Option<&NSRunningApplication>, rows: &[Row]) -> (Vec<Row>, Source) {
    let bundle = app.and_then(|a| a.bundleIdentifier()).map(|s| s.to_string()).unwrap_or_default();
    let recent: Vec<Row> = rows.iter().take(40).cloned().collect();
    let by_id = |ids: &[i64]| ids.iter().filter_map(|id| recent.iter().find(|r| r.id == *id).cloned()).collect::<Vec<_>>();
    let k = key(&bundle, &recent);
    let cached = CACHE.with(|c| c.borrow().get(&k).cloned());
    let entry = match cached {
        Some(e) if e.settled => return (by_id(&e.ids), e.src),
        Some(e) => e, // quick ranking only so far: retry the refinement below
        None => {
            let t0 = now();
            let quick = heuristic(&recent, &bundle, "", COUNT);
            log(format!("suggest: heuristic {:.2}ms for {bundle}", (now() - t0) * 1000.0));
            let e = Entry { ids: quick, src: Source::Heuristic, settled: false };
            CACHE.with(|c| c.borrow_mut().insert(k.clone(), e.clone()));
            e
        }
    };
    let name = app.and_then(|a| a.localizedName()).map(|s| s.to_string()).unwrap_or_else(|| bundle.clone());
    let pid = app.map(|a| a.processIdentifier()).unwrap_or(0);
    refine(k, bundle, name, pid, recent.clone(), entry.ids.clone());
    (by_id(&entry.ids), entry.src)
}
/// Warm the cache for an app that just became frontmost, so its next shelf opens with model picks.
pub fn warm(app: &NSRunningApplication) {
    if !crate::prefs::smart_suggestions() { return; }
    let rows = crate::app().store.search("", false);
    let _ = pick(Some(app), &rows);
}
fn refine(k: String, bundle: String, name: String, pid: i32, recent: Vec<Row>, quick: Vec<i64>) {
    if !crate::prefs::smart_suggestions() || recent.len() <= COUNT { return; }
    // the window title sharpens the quick ranking (a Gmail tab in a browser ranks like Mail) even without the model;
    // the model is used once its availability is known (asked once, in the background)
    let use_model = model_available();
    if !use_model && !crate::ffi::ax_trusted() { return; }
    if INFLIGHT.with(|i| i.borrow().as_deref() == Some(&k)) { return; }
    INFLIGHT.with(|i| *i.borrow_mut() = Some(k.clone()));
    let gen = GEN.with(|g| g.get());
    let helper = if use_model { helper_path() } else { None };
    let model_known = MODEL.with(|m| m.borrow().is_some());
    std::thread::spawn(move || {
        let started = Instant::now();
        let title = crate::ffi::window_title(pid);
        let refined = if title.is_empty() { quick.clone() } else { heuristic(&recent, &bundle, &title, COUNT) };
        // the model only re-ranks the heuristic's 8 best candidates (tiny prompt, fewer wild picks)
        let top: Vec<Row> = heuristic(&recent, &bundle, &title, 8).iter().filter_map(|id| recent.iter().find(|r| r.id == *id).cloned()).collect();
        let picked = helper.and_then(|h| model_pick(&h, &name, &bundle, &title, &top));
        let (ids, src) = match picked { Some(ids) => (ids, Source::Model), None => (refined, Source::Heuristic) };
        on_main(move || {
            INFLIGHT.with(|i| { if i.borrow().as_deref() == Some(&k) { *i.borrow_mut() = None } });
            if GEN.with(|g| g.get()) != gen || ids.is_empty() { return; }
            let changed = ids != quick;
            // settled unless the model's availability was still unknown (then the next open tries again)
            CACHE.with(|c| c.borrow_mut().insert(k, Entry { ids, src: if changed { src } else { Source::Heuristic }, settled: model_known }));
            log(format!("suggest: {} result in {}ms", src.label(), started.elapsed().as_millis()));
            if changed { crate::app().shelf.suggestions_refined(&bundle) }
        });
    });
}
/// History content changed (edit / delete): forget cached picks and drop results still in flight.
pub fn invalidate() { CACHE.with(|c| c.borrow_mut().clear()); cancel(); }
/// Drop results still in flight (suggestions turned off). Closing the shelf does not cancel: a late result is cached
/// for the next open.
pub fn cancel() { GEN.with(|g| g.set(g.get() + 1)); INFLIGHT.with(|i| *i.borrow_mut() = None); }

// ---- on-device model (Swift helper: Contents/MacOS/PastryModel) ----
fn helper_path() -> Option<std::path::PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.join("PastryModel");
    p.exists().then_some(p)
}
/// Availability is asked once per launch, in the background.
pub fn model_available() -> bool {
    if let Some((ok, _)) = MODEL.with(|m| m.borrow().clone()) { return ok; }
    check_model();
    false
}
pub fn status_text() -> String {
    match MODEL.with(|m| m.borrow().clone()) {
        Some((_, s)) => s,
        None => { check_model(); "Checking the on-device model…".into() }
    }
}
fn check_model() {
    if CHECKING.with(|c| c.replace(true)) { return; }
    let helper = helper_path();
    std::thread::spawn(move || {
        let res = match helper {
            None => (false, "On-device model helper not installed. Using quick ranking by app and content type.".to_string()),
            Some(h) => match Command::new(h).arg("--status").output() {
                Ok(o) => (o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string()),
                Err(e) => (false, format!("On-device model unavailable ({e}). Using quick ranking.")),
            },
        };
        on_main(move || {
            let ok = res.0;
            MODEL.with(|m| *m.borrow_mut() = Some(res));
            CHECKING.with(|c| c.set(false));
            if ok { crate::app().shelf.model_ready(); }
        });
    });
}
pub fn numbers(s: &str) -> Vec<usize> { s.split(|c: char| !c.is_ascii_digit()).filter_map(|t| t.parse().ok()).collect() }
fn model_pick(helper: &std::path::Path, name: &str, bundle: &str, title: &str, rows: &[Row]) -> Option<Vec<i64>> {
    let line = |i: usize, r: &Row| {
        let t = if r.kind == "image" || r.kind == "file" { r.title.as_str() } else { r.text() };
        format!("{}. [{}] {}", i + 1, r.kind, t.replace('\n', " ").chars().take(80).collect::<String>())
    };
    let prompt = format!("App: {name} ({bundle}){}\nClipboard items:\n{}", if title.is_empty() { String::new() } else { format!("\nWindow: {title}") },
                         rows.iter().enumerate().map(|(i, r)| line(i, r)).collect::<Vec<_>>().join("\n"));
    let mut child = Command::new(helper).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    child.stdin.take()?.write_all(prompt.as_bytes()).ok()?;
    let deadline = Instant::now() + Duration::from_millis(2500);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => { let _ = child.kill(); let _ = child.wait(); log("suggest: model timed out"); return None; }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<i64> = numbers(&out).into_iter().filter(|n| *n >= 1 && *n <= rows.len() && seen.insert(*n)).take(COUNT).map(|n| rows[n - 1].id).collect();
    if ids.is_empty() { return None; }
    let mut all = ids.clone();
    all.extend(rows.iter().map(|r| r.id).filter(|id| !ids.contains(id))); // always 3 tiles
    Some(all.into_iter().take(COUNT).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id: i64, kind: &str, text: &str) -> Row { Row { id, kind: kind.into(), title: text.into(), app: String::new(), bundle: String::new(), created: 0.0, pin: None, preview: text.into(), meta: String::new() } }
    #[test]
    fn matchers() {
        assert!(is_email("jane@acme.com")); assert!(!is_email("jane@acme")); assert!(!is_email("a b@c.de")); assert!(!is_email("@acme.com"));
        assert!(is_hex_color("#FF7A59")); assert!(is_hex_color("ff7a59")); assert!(!is_hex_color("#FF7A5"));
        assert_eq!(numbers("3, 1, 7"), vec![3, 1, 7]);
    }
    #[test]
    fn terminal_prefers_commands() {
        let rows = vec![row(1, "text", "Hello there, hope you are well and everything is going great with the project this week"), row(2, "link", "https://apple.com"), row(3, "text", "git rebase -i HEAD~3"), row(4, "text", "~/Code/paste-re")];
        let ids = heuristic(&rows, "com.mitchellh.ghostty", "", 2);
        assert_eq!(ids, vec![3, 4]);
        assert_eq!(heuristic(&rows, "com.apple.Safari", "", 1), vec![2]);
        assert_eq!(category("com.google.Chrome", "Inbox (3) - Gmail"), Cat::Mail);
    }
}

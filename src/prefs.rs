//! User preferences (UserDefaults, same keys and domain as Pastry 1.0) and the hotkey model.
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSEventModifierFlags;
use objc2_foundation::*;

use crate::util::ns;

pub const DEFAULT_IGNORED: [&str; 8] = ["com.agilebits.onepassword7", "com.1password.1password", "com.apple.keychainaccess", "com.apple.Passwords",
    "com.bitwarden.desktop", "org.keepassxc.keepassxc", "com.lastpass.LastPass", "com.dashlane.dashlanephonefinal"];

pub fn d() -> Retained<NSUserDefaults> { NSUserDefaults::standardUserDefaults() }

pub fn register() {
    fn n(v: i64) -> Retained<AnyObject> { unsafe { Retained::cast_unchecked(NSNumber::new_i64(v)) } }
    fn b(v: bool) -> Retained<AnyObject> { unsafe { Retained::cast_unchecked(NSNumber::new_bool(v)) } }
    let ignored: Vec<Retained<NSString>> = DEFAULT_IGNORED.iter().map(|s| ns(s)).collect();
    let arr: Retained<AnyObject> = unsafe { Retained::cast_unchecked(NSArray::from_retained_slice(&ignored)) };
    let keys = ["retentionDays", "maxItems", "keepPinned", "playSound", "plainPaste", "smartSuggestions", "ignoredApps", "hotKeyCode", "hotKeyMods"].map(ns);
    let vals = [n(0), n(1000), b(true), b(false), b(false), b(true), arr, n(HotKey::DEFAULT.code as i64), n(HotKey::DEFAULT.mods as i64)];
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let dict = NSDictionary::<NSString, AnyObject>::from_retained_objects(&key_refs, &vals);
    unsafe { d().registerDefaults(&dict) };
}

fn int(k: &str) -> i64 { d().integerForKey(&ns(k)) as i64 }
fn set_int(k: &str, v: i64) { d().setInteger_forKey(v as isize, &ns(k)) }
fn boolean(k: &str) -> bool { d().boolForKey(&ns(k)) }
fn set_bool(k: &str, v: bool) { d().setBool_forKey(v, &ns(k)) }

/// 0 = forever
pub fn retention_days() -> i64 { int("retentionDays") }
pub fn set_retention_days(v: i64) { set_int("retentionDays", v) }
pub fn max_items() -> i64 { int("maxItems").max(10) }
pub fn set_max_items(v: i64) { set_int("maxItems", v.max(10)) }
pub fn keep_pinned() -> bool { boolean("keepPinned") }
pub fn set_keep_pinned(v: bool) { set_bool("keepPinned", v) }
pub fn play_sound() -> bool { boolean("playSound") }
pub fn set_play_sound(v: bool) { set_bool("playSound", v) }
pub fn plain_paste() -> bool { boolean("plainPaste") }
pub fn set_plain_paste(v: bool) { set_bool("plainPaste", v) }
pub fn smart_suggestions() -> bool { boolean("smartSuggestions") }
pub fn set_smart_suggestions(v: bool) { set_bool("smartSuggestions", v) }
pub fn ax_prompted() -> bool { boolean("axPrompted") }
pub fn set_ax_prompted(v: bool) { set_bool("axPrompted", v) }
pub fn onboarding_done() -> bool { boolean("onboardingDone") }
pub fn set_onboarding_done(v: bool) { set_bool("onboardingDone", v) }
/// Step to resume onboarding at after a relaunch (set during the Accessibility step).
pub fn onboarding_resume() -> Option<i64> {
    let k = ns("onboardingResume");
    d().objectForKey(&k).map(|_| d().integerForKey(&k) as i64)
}
pub fn set_onboarding_resume(v: Option<i64>) {
    match v { Some(s) => set_int("onboardingResume", s), None => d().removeObjectForKey(&ns("onboardingResume")) }
}
pub fn ignored_apps() -> Vec<String> {
    d().stringArrayForKey(&ns("ignoredApps")).map(|a| a.iter().map(|s| s.to_string()).collect()).unwrap_or_default()
}
pub fn set_ignored_apps(v: &[String]) {
    let items: Vec<Retained<NSString>> = v.iter().map(|s| ns(s)).collect();
    let arr = NSArray::from_retained_slice(&items);
    unsafe { d().setObject_forKey(Some(&arr), &ns("ignoredApps")) };
}
pub fn hot_key() -> HotKey { HotKey { code: int("hotKeyCode") as u32, mods: int("hotKeyMods") as u32 } }
pub fn set_hot_key(k: HotKey) { set_int("hotKeyCode", k.code as i64); set_int("hotKeyMods", k.mods as i64) }

// Carbon modifier masks
pub const CMD: u32 = 1 << 8;
pub const SHIFT: u32 = 1 << 9;
pub const OPTION: u32 = 1 << 11;
pub const CONTROL: u32 = 1 << 12;

/// Carbon virtual key + Carbon modifier mask.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HotKey { pub code: u32, pub mods: u32 }
impl HotKey {
    pub const DEFAULT: HotKey = HotKey { code: 9, mods: CMD | SHIFT }; // ⇧⌘V
    pub fn key_name(code: u32) -> String {
        let n = match code {
            0 => "A", 1 => "S", 2 => "D", 3 => "F", 4 => "H", 5 => "G", 6 => "Z", 7 => "X", 8 => "C", 9 => "V", 11 => "B", 12 => "Q", 13 => "W", 14 => "E", 15 => "R",
            16 => "Y", 17 => "T", 18 => "1", 19 => "2", 20 => "3", 21 => "4", 22 => "6", 23 => "5", 24 => "=", 25 => "9", 26 => "7", 27 => "-", 28 => "8", 29 => "0",
            30 => "]", 31 => "O", 32 => "U", 33 => "[", 34 => "I", 35 => "P", 36 => "↩", 37 => "L", 38 => "J", 39 => "'", 40 => "K", 41 => ";", 42 => "\\", 43 => ",",
            44 => "/", 45 => "N", 46 => "M", 47 => ".", 48 => "⇥", 49 => "Space", 50 => "`", 51 => "⌫", 53 => "⎋", 96 => "F5", 97 => "F6", 98 => "F7", 99 => "F3",
            100 => "F8", 101 => "F9", 103 => "F11", 109 => "F10", 111 => "F12", 118 => "F4", 120 => "F2", 122 => "F1", 123 => "←", 124 => "→", 125 => "↓", 126 => "↑",
            _ => return format!("key {code}"),
        };
        n.to_string()
    }
    pub fn display(&self) -> String {
        let m = self.mods;
        format!("{}{}{}{}{}", if m & CONTROL != 0 { "⌃" } else { "" }, if m & OPTION != 0 { "⌥" } else { "" }, if m & SHIFT != 0 { "⇧" } else { "" },
                if m & CMD != 0 { "⌘" } else { "" }, Self::key_name(self.code))
    }
    pub fn carbon_mods(f: NSEventModifierFlags) -> u32 {
        (if f.contains(NSEventModifierFlags::Command) { CMD } else { 0 }) | (if f.contains(NSEventModifierFlags::Shift) { SHIFT } else { 0 })
            | (if f.contains(NSEventModifierFlags::Option) { OPTION } else { 0 }) | (if f.contains(NSEventModifierFlags::Control) { CONTROL } else { 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display() {
        assert_eq!(HotKey::DEFAULT.display(), "⇧⌘V");
        assert_eq!(HotKey { code: 49, mods: CONTROL | OPTION }.display(), "⌃⌥Space");
    }
}

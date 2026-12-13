<p align="center"><img src="docs/images/hero.jpg" alt="Pastry — Your clipboard, remembered." width="800"></p>

<p align="center">
  <a href="https://github.com/mzc6101/pastry/releases/latest/download/Pastry.dmg"><b>⬇️ Download Pastry for macOS</b></a>
  &nbsp;·&nbsp; free, forever &nbsp;·&nbsp; macOS 14+ · Apple Silicon
</p>

# Pastry

**Your clipboard, remembered.** Pastry keeps everything you copy (text, links, images, files) on a glass shelf at the bottom of your screen. Press ⇧⌘V, pick a card, and it's pasted. That's it.

> **New in 1.1: rewritten in Rust.** Same app, same history and settings, but faster. The shelf is on screen 10 to 30 ms after you press ⇧⌘V, first open included (1.0 took 20 to 100 ms). A paste goes out 10 to 40 ms after you press Return, because you never leave the app you're in (1.0 waited at least 150 ms). It also launches about twice as fast. Updating keeps your history, settings and Accessibility permission.

## Why Pastry exists

A clipboard history is a small, basic utility. It shouldn't cost a monthly fee.

Over the last few years, many popular clipboard managers have moved to subscriptions, and some people who paid for what they understood to be a one-time or "lifetime" purchase feel they ended up being pushed toward recurring payments anyway. I think charging a subscription for something this basic is wrong.

So Pastry is the opposite: **free, open source, no account, no subscription, no tracking.** Your history never leaves your Mac.

## What it does

<p align="center"><img src="docs/images/shelf.jpg" alt="The Pastry shelf" width="800"></p>

- **One shelf for everything you copy.** Text, links, images (with real thumbnails) and files each get a card, tinted by the app you copied from.
- **Paste in one keystroke.** ⇧⌘V opens the shelf over any app. ↩ pastes the selected card into the app you were in, ⇧↩ pastes as plain text, and ⌘1–9 pastes a card directly.
- **Search and pin.** Start typing to filter your history. ⌘P pins a card so it's never cleared, and Tab flips to your pinned cards.

<p align="center"><img src="docs/images/pin.jpg" alt="Search and pinned cards" width="800"></p>

- **Smart suggestions, on-device.** The three tiles on the right are picked for the app you're in: email text and sign-offs in Mail, code in Xcode, links and short replies in chat apps. A fast local ranker fills them instantly, and Apple's on-device model refines them when Apple Intelligence is available. ⇧→ (or ⌘→) jumps to them, and the ✦ button turns them off.

<p align="center"><img src="docs/images/suggestions.jpg" alt="Smart suggestions for Mail" width="800"></p>

- **Right-click any card** to paste, paste as plain text, copy, **edit the text**, pin, open, reveal in Finder, Quick Look, share or delete.
- **Private by design.** History is stored locally in a small SQLite file. Concealed clipboard items (password managers) are skipped, and you can add apps to ignore. Nothing is sent anywhere.

<p align="center"><img src="docs/images/private.jpg" alt="On your Mac. Private." width="800"></p>

- **Made for the keyboard.**

<p align="center"><img src="docs/images/keyboard.jpg" alt="Keyboard shortcuts" width="800"></p>

- **Settings you'd expect.** Change the shortcut, choose how long history is kept (a day to forever) and its maximum size, clear history, launch at login, sound on copy, plain-text paste by default, ignored apps, and replay the onboarding tour.
- **Lightweight.** Native Rust and AppKit, a 1.5 MB app. About 0% CPU when idle, no menu bar icon, no Dock icon. While the shelf is closed it only watches the clipboard. With smart suggestions on, it also ranks your history for the app you switch to, so the picks are ready when you open the shelf.

🎬 Watch the [launch video](https://github.com/mzc6101/pastry/releases/download/v1.0.0/pastry-launch.mp4).

## Install

1. **[Download Pastry.dmg](https://github.com/mzc6101/pastry/releases/latest/download/Pastry.dmg)**, open it and drag **Pastry** to **Applications**.
2. Pastry isn't notarized by Apple yet, so macOS blocks the first launch. Open **System Settings ▸ Privacy & Security**, scroll down and click **Open Anyway** next to Pastry (on macOS 14 you can instead right-click Pastry → **Open** → **Open**). Or run `xattr -dr com.apple.quarantine /Applications/Pastry.app`.
3. A short tour walks you through it. Grant Accessibility when asked (System Settings → Privacy & Security → Accessibility) so Pastry can paste for you. Then press ⇧⌘V anywhere.

---

## For developers

### Build and install
Pastry is written in Rust (AppKit through [objc2](https://github.com/madsmtm/objc2)). You need a Rust toolchain (`rustup`) and the Xcode Command Line Tools; full Xcode isn't required.

    ./build.sh               # cargo build --release, bundle + sign build/Pastry.app, quit any running Pastry, install /Applications/Pastry.app
    ./build.sh --no-install  # build only
    ./build.sh --dev         # build "build/Pastry Dev.app" (bundle id com.manavchordia.pastry.dev, separate settings), no install
    cargo test               # store, clipboard, prefs and suggestion-ranking tests
    open -a Pastry

The build also draws the app icon (`tools/make_icon.rs` -> iconset -> `iconutil`). The only Swift left is `helper/PastryModel.swift`, a ~50-line helper for Apple's on-device model (FoundationModels has no C or Objective-C API). The app runs it on demand only while smart suggestions are on, and the build skips it when `swiftc` is missing; suggestions then use the built-in ranker.

Code map: `src/shelf.rs` is the panel, keyboard handling and card virtualization; `src/card.rs` draws the cards and the selection ring; `src/clipboard.rs` handles capture and paste; `src/store.rs` is SQLite; `src/suggest.rs` ranks suggestions; `src/menu.rs` has the context menu, editor, Quick Look and Share; `src/settings.rs`, `src/onboarding.rs`; and `src/glass.rs` holds Liquid Glass surfaces and the Accessibility monitor.

### Use
- Cmd-Shift-V (changeable) opens the shelf. Return pastes, Shift-Return pastes plain/rich (inverse of your default), Cmd-1..9 paste a card, Cmd-P pins, Tab toggles Pinned, Space previews the selected card (Quick Look), Cmd-C copies it, Cmd-O opens it, Backspace (or Cmd-Backspace) deletes it, Home/End and Page Up/Down jump, Esc closes. Cmd-click picks several cards and Shift-click picks a range; Return pastes them in order. Right-click a card for Paste / Paste as Plain Text / Copy / Edit Text… / Pin / Open / Reveal in Finder / Quick Look / Share… / Delete.
- Smart suggestions: the right-most three tiles ("Suggested for <App>") are picked from your history for the app you are in, by a fast rule-based ranker that the on-device Apple Intelligence model refines when available (cached per app and history, nothing leaves the Mac). Shift-Right jumps to the first tile, Shift-Left returns to history; Cmd-Right also turns suggestions on if they are off; the sparkles button next to the gear (or Settings > General) turns it off. Clicking elsewhere or switching apps closes it.
- There is no menu bar item. Settings: gear button on the shelf, Cmd-, , or open Pastry again. Quit: Cmd-Q or Settings > General > Quit.
- Pasting into other apps needs Accessibility: System Settings > Privacy & Security > Accessibility > add /Applications/Pastry.app. The shelf shows a banner with a button until granted. `build.sh` signs with a self-signed "Pastry Dev" code-signing identity (login keychain) so the grant survives rebuilds; if it is missing it falls back to ad-hoc with a fixed designated requirement. The shelf and Settings poll the trust state live and offer "Relaunch Pastry" when a grant exists but this process predates it.
- Data: `~/Library/Application Support/Pastry/history.sqlite`; preferences in UserDefaults `com.manavchordia.pastry`.

### Debug
`PASTRY_DB=<path>` scratch database, `PASTRY_AUTOSHOW=1` show the shelf at launch, `PASTRY_APPEARANCE=dark|light` force appearance, `PASTRY_NO_GLASS=1` use the pre-macOS-26 material look, `PASTRY_AX_FORCE=missing|stale|trusted` fake the Accessibility banner state, `PASTRY_AUTOSETTINGS=<tab>` open Settings at launch, `PASTRY_AUTOMENU=menu|edit|editsave` open a card menu/editor at launch, `PASTRY_NO_AX_PROMPT=1` skip the one-time Accessibility prompt, `PASTRY_REDUCE_MOTION=1` / `PASTRY_SLOWMO=<factor>` check the animations, `PASTRY_BENCH=1` open and close the shelf six times and log `BENCH` timings (hotkey to first frame, settle, keystroke), `PASTRY_TRACE=1` log launch phases, `PASTRY_ONBOARDING=1` / `PASTRY_ONB_STEP=<0-5>` / `PASTRY_ONB_TOUR=<secs>` force, jump into or auto-walk the onboarding, `Pastry --dump` list stored items. Every paste logs `BENCH paste posted …ms after key`. With `open`, pass `--env VAR=x --stdout file` to see the log.

### Signing
Create the identity once: `openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj /CN=Pastry\ Dev -addext keyUsage=critical,digitalSignature -addext extendedKeyUsage=critical,codeSigning -keyout k.pem -out c.pem`, then `openssl pkcs12 -export -inkey k.pem -in c.pem -out p.p12 -passout pass:x` and `security import p.p12 -k ~/Library/Keychains/login.keychain-db -P x -T /usr/bin/codesign`.

### Launch video
`launch-video/` is a Remotion project (`npm install`, then `npx remotion render src/index.ts Pastry out/pastry-launch.mp4`). App icons are not checked in: export them from `/System/Applications/*.app` into `launch-video/public/apps/` (finder, mail, messages, notes, photos, preview, safari, terminal `.png`) before rendering.

## License

MIT. See [LICENSE](LICENSE).

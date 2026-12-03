<p align="center">
  <img src="docs/assets/images/logo.svg" alt="WhatZap Desktop logo" width="96" height="96">
</p>

<h1 align="center">WhatZap Desktop</h1>

<p align="center">
  A fast, native WhatsApp desktop client built in Rust — designed to match the official WhatsApp Desktop look, organization, and everyday flow as closely as possible, paired with native speed, low memory usage, a built-in PDF viewer, and optional power-user privacy tools.
</p>

<p align="center">
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Built_with-Rust-21C063?style=flat-square" alt="Built with Rust"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-161717?style=flat-square" alt="MIT license"></a>
  <a href="https://github.com/abdallahsaber065/zapfast-plus/releases"><img src="https://img.shields.io/github/v/release/abdallahsaber065/zapfast-plus?style=flat-square&color=21C063" alt="Latest release"></a>
</p>

---

## Philosophy & Goal

Official WhatsApp Desktop feels great to navigate, but web-wrapper desktop apps can be heavy on RAM and CPU. **WhatZap Desktop** aims to give you the **familiar official WhatsApp Desktop layout, Modern Dark theme, 2-pane Settings/Status/Files organization, and smooth UX**, while running as a **100% native Rust application** built on [egui](https://www.egui.rs), [fastframe](https://fastframe.dev), and [whatsapp-rust](https://github.com/oxidezap/whatsapp-rust) — with zero Electron or embedded browser engine.

It tracks core protocol and engine improvements from upstream [crmne/zapfast](https://github.com/crmne/zapfast) and retains the best privacy, media, and productivity tools originally introduced by [lucasapolinarioo/zapfast-plus](https://github.com/lucasapolinarioo/zapfast-plus), organized cleanly out of the way so the main interface stays calm and clutter-free.

> **Disclaimer**: WhatZap Desktop is an independent, unofficial client and is not affiliated with WhatsApp LLC, Meta, or upstream ZapFast.

---

## Key Features

### Official-Style Interface & Organization
- **Modern Dark default theme**: Neutral charcoal surfaces (`#161717` / `#242626`) with emerald accents (`#21C063`) and WCAG AA contrast — plus Classic Dark, Light, System, AMOLED Crimson, Messages, and custom themes.
- **Clean Navigation Rail**: `Chats` (unread badge), `Calls`, `Status` (unseen dot), and `Files` on top; compact `Plus privacy & tools` popover, `Starred`, `Archived`, `Locked`, `Settings`, and your profile avatar at the bottom.
- **2-Pane Tabbed Settings**: Category tabs (`General`, `Account`, `Privacy`, `Chats`, `Notifications`, `Storage & files`, `Keyboard shortcuts`, `Plus tools`, `Help & about`) open in place of the chat list with live cross-tab search.
- **Seamless 2-Pane Status**: Browse **My status**, **RECENT**, and **VIEWED** status updates in place of the chat list with an in-pane story viewer, anonymous viewing, quick reactions, direct replies, one-click downloads, and HD photo/video publishing.
- **Flexible Contact & Group Info**: Dock beside the chat or click **Expand to full view** to open Contact/Group Info full-width with generous space for large member lists, role filters, and media/links/docs tabs.
- **Streamlined Message Context Menu**: All standard WhatsApp actions (`Reply`, `Reply privately`, `Copy`, `Forward`, `Star`, `Pin`, `Edit`, `Select`, `Message info`, `Delete`) right at the top level, with advanced tools neatly tucked under **More actions ▸**.

### Files Overview & Pure-Rust Built-In PDF Viewer
- **Global Files Overview**: Dedicated 2-pane `Files` view across all unlocked chats with Grid (page-1 previews) and List layouts, search, category filters (`PDF`, `Documents`, `Spreadsheets`, `Presentations`, `Archives`, `Code & text`, `Downloaded`), and sorting.
- **Browser-Style Native PDF Viewer** (powered by pure-Rust `hayro`, zero external DLLs):
  - Continuous & single-page scrolling, smooth zoom (`Ctrl+Scroll`, Fit Width, Fit Page), 90° rotation, and night-reading paper tint
  - Collapsible **Pages** thumbnails & **Contents** (table of contents) sidebar
  - Live `Ctrl+F` search with exact word highlighting, active-match focus scrolling, and `Enter` / `F3` navigation
  - Reading-order text selection (drag or double-click a word), `Ctrl+C` / right-click Copy, `Ctrl+A` select all on page, clickable links, password-protected PDF unlock, **Print**, **Save As**, and **Open externally**
  - Built-in read-only previews for plain text/code files and ZIP archives
  - Automatic page-1 JPEG thumbnail & page count generation when sending PDFs

### Localization & RTL Support
- Pure **English** default with full **Arabic (`العربية`)** localization and automatic Unicode bidi/RTL shaping across settings, menus, chats, status, files, and dialogs.
- Also includes community catalogs for Chinese (Simplified & Traditional), Dutch, French, German, Indonesian, Italian, Javanese, Polish, Portuguese (Brazil & Portugal), Russian, Spanish, Sundanese, and Turkish.

### Privacy, Productivity & Media Tools (Optional)
- **Privacy**: Ghost mode, freeze last seen, hide second tick, anti-delete messages & statuses, view-once preservation, anonymous status viewing, privacy blur (`Ctrl+Shift+B`), per-chat privacy overrides, internal Do Not Disturb, call blocker, and Password / PIN / Pattern App Lock & Locked Chats.
- **Productivity & Media**: Scheduled messages, message reminders, inline translation, quick `/shortcut` templates, audio/video Sticker Maker, native in-app video playback with optional FFmpeg transcoding, SQLCipher-safe backups (`.zfbackup`), and multi-account switching.
- **Signed Auto-Updater**: Manual **Check for updates** in **Settings → Help & about**, live download spinner & progress bar (with background download tracking on the rail), and Ed25519 signature verification (`checksums.txt.sig` verified against `assets/update-public-key.hex`).

---

## Download & Installation

- **Windows x64 (MSI Installer & Portable ZIP)**: Download the latest signed release from the [Releases page](https://github.com/abdallahsaber065/zapfast-plus/releases).
- **Build from source** (Windows / Linux / macOS — requires Rust `1.98+`, edition `2024`, `cmake`):

```sh
cargo build --release --locked
```

To preview the interface without linking an account:

```sh
cargo run --features demo -- --demo
```

---

## Network & Privacy Transparency

Every outbound network connection maps directly to a user-facing feature (no telemetry, no hosted backend, no third-party analytics):

- **WhatsApp servers** (`whatsapp-rust`): messaging, calls, media, and status traffic.
- **GitHub Releases** (`github.com/abdallahsaber065/zapfast-plus`): update checks and Ed25519-signed release downloads.
- **FFmpeg** (only if missing locally and explicitly confirmed by the user): pinned release tags verified against SHA-256 digests.
- **Google Translate** (only when you click **Translate message**), **GIPHY** (GIF search), **jsDelivr CDN** (optional downloadable emoji packs), and **Signal CDN** (importing `signal.art` sticker packs).

---

## Credits & Contributors

WhatZap Desktop stands on the shoulders of great open-source work:

- **[Abdallah Saber](https://github.com/abdallahsaber065)** — **WhatZap Desktop** creator & maintainer (official WhatsApp Desktop UX alignment, Modern Dark theme, 2-pane Settings/Status/Files, pure-Rust built-in PDF viewer, Arabic & RTL localization, security hardening, and updater overhaul).
- **[Carmine Paolino](https://paolino.me)** & all upstream **[crmne/zapfast](https://github.com/crmne/zapfast)** contributors — original **ZapFast** native Rust WhatsApp client, core architecture, SQLCipher archive, calls, and `fastframe` framework.
- **[Lucas Apolinário](https://github.com/lucasapolinarioo)** & **[lucasapolinarioo/zapfast-plus](https://github.com/lucasapolinarioo/zapfast-plus)** contributors — original **ZapFast Plus** fork that pioneered the Ghost mode, privacy, sticker maker, status, and power-user modules adapted here.
- **[9M2PJU](https://github.com/9M2PJU)** — Arch Linux packaging contributions.
- **[oxidezap/whatsapp-rust](https://github.com/oxidezap/whatsapp-rust)** & **[LaurenzV/hayro](https://github.com/LaurenzV/hayro)** — underlying Rust WhatsApp protocol and pure-Rust PDF rendering engine.

---

## License

Licensed under the [MIT License](LICENSE). Original copyright notices and third-party attributions are preserved in [LICENSE](LICENSE) and [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

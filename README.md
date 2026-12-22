# AppVolumeToggle

A lightweight Windows utility for changing the focused application's audio volume with a configurable global keyboard shortcut.

- Reduce the current volume by a percentage or set a fixed level.
- Press the shortcut again to restore the original volume.
- Configure a keyboard-only global shortcut in the app.
- Double-click the notification-area tray icon to reopen the window.
- Choose whether closing the window minimizes to tray or exits; optionally remember the choice.

Settings are stored in `%APPDATA%\\AppVolumeToggle\\settings.ini`.

Build with Rust and the Windows MSVC build tools using `cargo build --release`.


<!-- CI rebuild after Windows compatibility fixes -->

<!-- rebuild -->


<!-- ci-trigger -->


<!-- caps-lock-ci -->

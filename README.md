# LightRec

A small, fast screen recorder for Windows 10/11.

- The window is the approved design (HTML/CSS/JS), drawn by WebView2, which ships with Windows 10 and 11.
- The recorder is written in Rust and uses the GPU for capture and encoding.
- Frosted glass comes from the Windows acrylic effect.

## Build

    cargo build --release

The exe is at `target\release\lightrec-app.exe`.

## Use

- Pick a capture mode and audio option, then press the record button or **Ctrl + Alt + R** from anywhere.
- Area and window modes ask you to pick the region or window. `Esc` cancels.
- The file is saved to the folder in Settings and copied to the clipboard.

## Settings

Saved to `%APPDATA%\LightRec\settings.ini`: `folder`, `max_fps`, `max_height` (0 = native).

## Files

- `assets/index.html`: the whole design, edit this to change the look.
- `src/main.rs`: the window, the glass, the hotkey and the bridge to the recorder.
- `src/recorder.rs` and friends: the capture and encoding engine.

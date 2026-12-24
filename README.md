# LightRec

A small, fast screen recorder for Windows 10/11, built with egui and a GPU capture pipeline.

## Build

    cargo build --release

The exe is at `target\release\lightrec-ui.exe`. GitHub Actions also builds it on every push (see `.github/workflows/build.yml`).

## Use

- Pick a capture mode (Selected area, Window, Full screen) and an audio option, then press the record button.
- Area and window modes ask you to pick the region or window on screen. `Esc` cancels.
- Press the record button again to stop. The MP4 is saved to the folder in Settings and copied to the clipboard.

## Settings

Settings are saved to `%APPDATA%\LightRec\settings.ini`:

    folder=C:\Users\you\Videos\LightRec
    max_fps=120
    max_height=0

`max_height=0` means native resolution.

## Not in this version yet

- The Ctrl+Alt+R global hotkey
- The decorative characters, corner doodles and About animation from the design preview
- Background installer and start-with-Windows

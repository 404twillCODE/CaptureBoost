<div align="center">

<img src="docs/img/logo.png" alt="CaptureBoost logo" width="96">

# CaptureBoost

**30 fps on your console, 60 or 120 on your screen.**

A small Windows capture card viewer with RTX frame generation, written in Rust. AI upscaling is optional.

[Website](https://404twillcode.github.io/CaptureBoost/) · [Download for Windows](https://github.com/404twillCODE/CaptureBoost/releases/latest/download/CaptureBoost.exe) · [Report a problem](https://github.com/404twillCODE/CaptureBoost/issues)

![CaptureBoost showing its built-in test pattern](docs/img/watch.png)

</div>

## Features

- **Frame generation** 2x, 3x or 4x (RTX 40 and 50 series)
- **Made for 30 fps games:** consoles send each frame twice, so repeats are dropped before generating
- **Presets:** 30 → 60, 30 → 90, 30 → 120, 60 → 120, lowest delay
- **Optional AI upscaling** with RTX Video Super Resolution up to 4K, plus denoise and sharpen
- **An island of controls** at the top of the picture: point at it and it drops down, move away and it goes. Live changes, fullscreen, before/after compare and frame pacing figures
- **Sound passthrough** delayed to match the picture
- **Automatic step-down** when the GPU can't keep up
- **In-app updates** with patch notes (it asks GitHub at start; can be switched off)

## Quick start

1. [Download CaptureBoost.exe](https://github.com/404twillCODE/CaptureBoost/releases/latest/download/CaptureBoost.exe) and run it. It is unsigned, so SmartScreen may warn: **More info > Run anyway** if you trust the source.
2. Press **Download and start**. NVIDIA's runtime (about 420 MB) is downloaded from NVIDIA once.
3. Close OBS or anything else using the card.
4. Point at the island at the top of the window, pick your card under the screen icon (**Source**), then choose a **Frame rate** such as **30 → 120**.

Keys: `Esc` or `S` opens the controls and goes back, `F` fullscreen, `C` compare, `M` mute, `P` keep the frame rate on screen.

## Frame rate settings

1080p capture, **upscaling off**, measured on an RTX 5080 with an Elgato 4K S:

| Game | Preset | On screen | Delay in the PC |
|---|---|---|---|
| 30 fps | 30 → 120 | 120 fps | not measured yet |
| 30 fps | 30 → 60 | 60 fps | not measured yet |
| 60 fps | 60 → 120 | 120 fps | 20 ms |
| 60 fps | Lowest delay | 60 fps | 11 ms |

- Expect more delay with a 30 fps game than a 60 fps one: the app must wait for the next game frame, and those are twice as far apart.
- Frame generation makes motion smoother, not controls faster: a 30 fps game still reacts at 30 fps.
- 120 fps needs a 120 Hz or faster monitor.

### Optional upscaling

With a 60 fps source: 1440p screen, 1.33x High, 16 ms alone or 23 ms with 2x. 4K screen, 2x Medium, about 19 ms or 26 ms.

Use an uncompressed capture mode (NV12 or YUY2, not MJPG) on a USB 3 port, and capture at 1080p unless you need more.

**About the delay figure:** it runs from the app receiving a frame to the app drawing it. The card's own delay, Windows' format conversion, screen refresh and the monitor come on top. Other apps may measure something different, so compare with a slow-motion video of the console's screen next to the app. No side-by-side comparison with other viewers has been done.

## Requirements

- Windows 10 or 11, 64-bit
- NVIDIA RTX GPU; frame generation needs RTX 40 or 50
- NVIDIA driver 570.65 or newer
- A capture card that Windows sees as a camera
- Microsoft Visual C++ 2015-2022 x64 runtime (most PCs have it)

Tested on an RTX 5080 with an Elgato 4K S. Other hardware has had little or no testing.

## If something goes wrong

Press **Copy log**, on the warning itself or in the island under Help, and paste it into your message. It lists your PC hardware, driver, device names, settings and what you did in the app (your Windows account name is removed), so read it before posting it publicly.

Uninstall by deleting the exe and `%LOCALAPPDATA%\CaptureBoost`.

## Build

```powershell
cd rust
cargo build --release
```

The exe is `rust\target\release\captureboost.exe`. To publish an update: raise `version` in `rust/Cargo.toml`, run `cargo build`, edit `RELEASE_NOTES.md`, commit, then push a matching tag such as `v0.3.2`. GitHub Actions builds the release, and installed copies offer it.

## Credits and legal

- NVIDIA function declarations follow the MIT-licensed headers of [Maxine-VFX-SDK](https://github.com/NVIDIA-Maxine/Maxine-VFX-SDK).
- No NVIDIA files are in this repository or the exe. Each user downloads them from NVIDIA under NVIDIA's license.
- Independent project, not affiliated with or endorsed by NVIDIA or Elgato.

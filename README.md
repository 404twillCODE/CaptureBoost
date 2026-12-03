<div align="center">

# CaptureBoost

**Your capture card, upscaled and frame-generated on your RTX GPU.**

A small Windows viewer written in Rust. Change anything while you watch.

[Website](https://404twillcode.github.io/CaptureBoost/) · [Download](https://github.com/404twillCODE/CaptureBoost/releases) · [Report a problem](https://github.com/404twillCODE/CaptureBoost/issues)

![CaptureBoost showing its built-in test pattern](docs/img/watch.png)

</div>

## Features

- **AI upscaling** with RTX Video Super Resolution, 1.33x to 4x, up to 4K, plus native-resolution denoise and sharpen
- **Frame generation** 2x, 3x or 4x (RTX 40 and 50 series)
- **Presets** for your screen: *Smooth* or *Lowest delay*
- **Live settings**, fullscreen, before/after compare and a performance overlay
- **Sound passthrough** delayed to match the picture
- **Automatic step-down** when the GPU can't keep up
- **In-app updates** with patch notes (it asks GitHub at start; can be switched off)

## Quick start

1. Download `CaptureBoost.exe` (0.3.0 or newer) from [Releases](https://github.com/404twillCODE/CaptureBoost/releases). It is unsigned, so SmartScreen may warn: **More info > Run anyway** if you trust the source.
2. Press **Download and start**. NVIDIA's runtime (about 420 MB) is downloaded from NVIDIA once.
3. Close OBS or anything else using the card.
4. Open **Settings**, pick your card, then press **Smooth** or **Lowest delay**.

Keys: `F` fullscreen, `S` settings, `P` performance, `C` compare, `M` mute, `Esc` back.

## Best settings

For a 1080p60 capture, measured on an RTX 5080 with an Elgato 4K S:

| Screen | Goal | Upscaling | Frame gen | Output | Delay in the PC |
|---|---|---|---|---|---|
| 1080p | Smooth | Off | 2x | 120 fps | 20 ms |
| 1080p | Lowest delay | Off | Off | 60 fps | 11 ms |
| 1440p | Smooth | 1.33x High | 2x | 120 fps | 23 ms |
| 1440p | Lowest delay | 1.33x High | Off | 60 fps | 16 ms |
| 4K | Smooth | 2x Medium | 2x | 120 fps | 26 ms |
| 4K | Lowest delay | 2x Medium | Off | 60 fps | about 19 ms |

- Console outputs 120 Hz: use the 1080p @ 120 mode with frame generation off (1440p output, 15 ms).
- Use an uncompressed capture mode (NV12 or YUY2, not MJPG) on a USB 3 port.
- Capture at 1080p unless you need more. On the same PC, 1440p60 capture gave 16 ms without frame generation and 25 ms with 2x; 4K60 capture gave 26 ms, and with 2x it could not hold 60 fps (53 ms).

**About the delay figure:** it runs from the app receiving a frame to the app drawing it. The card's own delay, Windows' format conversion, screen refresh and the monitor come on top. Other apps may measure something different, so compare with a slow-motion video of the console's screen next to the app. No side-by-side comparison with other viewers has been done.

## Requirements

- Windows 10 or 11, 64-bit
- NVIDIA RTX GPU; frame generation needs RTX 40 or 50
- NVIDIA driver 570.65 or newer
- A capture card that Windows sees as a camera
- Microsoft Visual C++ 2015-2022 x64 runtime (most PCs have it)

Tested on an RTX 5080 with an Elgato 4K S. Other hardware has had little or no testing.

## If something goes wrong

Press **Self-test** in Settings, then **Open log folder** and look at `captureboost.log`. It lists your device names, so read it before posting it publicly.

Uninstall by deleting the exe and `%LOCALAPPDATA%\CaptureBoost`.

## Build

```powershell
cd rust
cargo build --release
```

The exe is `rust\target\release\captureboost.exe`. To publish an update: raise `version` in `rust/Cargo.toml`, run `cargo build`, edit `RELEASE_NOTES.md`, commit, then push a matching tag such as `v0.3.1`. GitHub Actions builds the release, and installed copies offer it.

## Credits and legal

- NVIDIA function declarations follow the MIT-licensed headers of [Maxine-VFX-SDK](https://github.com/NVIDIA-Maxine/Maxine-VFX-SDK).
- No NVIDIA files are in this repository or the exe. Each user downloads them from NVIDIA under NVIDIA's license.
- Independent project, not affiliated with or endorsed by NVIDIA or Elgato.

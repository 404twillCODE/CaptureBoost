# CaptureBoost

Live capture card viewer with NVIDIA RTX Video Super Resolution (AI upscaling) and
NVIDIA Video Frame Generation, through NVIDIA's `nvidia-vfx` package (Video Effects SDK).

**Status: untested.** The app has not been run against a GPU or a capture card yet.
Run the self-test first.

## Requirements

- Windows 10 or 11, 64-bit
- NVIDIA RTX 40 or 50 series for frame generation (RTX 20/30 can only upscale)
- NVIDIA driver 570.65 or newer
- A capture card that shows up as a DirectShow device
- About 10 GB of free disk space and an internet connection for first-time setup

## Use

1. Download `CaptureBoost.exe` from Releases. It is unsigned, so Windows SmartScreen may
   warn: choose **More info > Run anyway** if you trust where you got it.
2. Run it and type `y` to let it download its components (one time, several GB).
3. Click **Self-test**. Both effects should say OK.
4. Pick your capture device, mode and audio, then **Start**. F11 is fullscreen, Esc quits.

Close OBS or anything else that is using the capture card.

## If something goes wrong

Send the file `%LOCALAPPDATA%\CaptureBoost\captureboost.log` (**Open log folder** button).
It lists your GPU, driver and capture device names, so read it before posting it publicly.

- Stutter: lower upscale or quality, use frame generation 2x, or tick
  "Generate frames before upscaling".
- Black screen or capture error: pick a different capture mode.

Frame generation holds back one source frame, so expect some added input lag.
For gaming, your capture card's HDMI passthrough has less lag.

To uninstall, delete the exe and `%LOCALAPPDATA%\CaptureBoost`.

## Build

```powershell
.\build.ps1
```

Pushing a tag such as `v0.1.0` makes GitHub Actions build the exe and create a Release.

## Third-party software

No NVIDIA or PyTorch files are included in this repository or the exe. Each user downloads
them from the publisher, under the publisher's license.

"""CaptureBoost: live capture card viewer with NVIDIA Video Super Resolution
and NVIDIA Video Frame Generation (nvidia-vfx)."""
import json
import logging
import os
import queue
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

DATA = Path(os.environ.get("LOCALAPPDATA", str(Path.home()))) / "CaptureBoost"
DATA.mkdir(parents=True, exist_ok=True)
LOG_FILE = DATA / "captureboost.log"
SETTINGS = DATA / "settings.json"
TEST_PATTERN = "(test pattern - no capture card)"
NONE = "(none)"
SCALES = {"Off": 1.0, "1.33x": 4 / 3, "1.5x": 1.5, "2x": 2.0, "3x": 3.0, "4x": 4.0}
log = logging.getLogger("captureboost")


# ---------------------------------------------------------------- devices

def _dshow_log(target, options):
    """FFmpeg only reports DirectShow devices and modes through its log."""
    import av
    av.logging.set_level(av.logging.VERBOSE)
    try:
        with av.logging.Capture() as entries:
            try:
                av.open(target, format="dshow", options=options).close()
            except Exception:
                pass  # listing always "fails" after printing
        return "".join(e[2] for e in entries)
    finally:
        av.logging.set_level(None)  # remove the Python log callback


def parse_devices(text):
    video, audio = [], []
    for name, kind in re.findall(r'"([^"\n]+)"\s*\((video|audio|audio, video|video, audio|none)\)', text):
        if "video" in kind or kind == "none":
            video.append(name)
        if "audio" in kind:
            audio.append(name)
    return video, audio


def parse_modes(text):
    """Return [(label, dshow_options)], best first."""
    pattern = (r"(vcodec|pixel_format)=(\S+)\s+min s=\d+x\d+ fps=[\d.]+"
               r"\s+max s=(\d+)x(\d+) fps=([\d.]+)")
    found = {}
    for key, fmt, w, h, fps in re.findall(pattern, text):
        w, h, fps = int(w), int(h), float(fps)
        label = f"{w}x{h} @ {fps:g} fps ({fmt})"
        found[label] = ((w * h, fps), {key: fmt, "video_size": f"{w}x{h}", "framerate": f"{fps:g}"})
    return [(k, v[1]) for k, v in sorted(found.items(), key=lambda i: i[1][0], reverse=True)]


def list_devices():
    return parse_devices(_dshow_log("dummy", {"list_devices": "true"}))


def list_modes(device):
    return parse_modes(_dshow_log(f"video={device}", {"list_options": "true"}))


# ---------------------------------------------------------------- capture

def put_latest(q, item):
    """Keep only the newest frame so latency never builds up."""
    while True:
        try:
            q.put_nowait(item)
            return
        except queue.Full:
            try:
                q.get_nowait()
            except queue.Empty:
                pass


def open_video(av, device, options):
    """Some cards reject the listed frame rate or size when passed back: relax and retry."""
    attempts = [options,
                {k: v for k, v in options.items() if k != "framerate"},
                {k: v for k, v in options.items() if k not in ("framerate", "video_size")}]
    for i, attempt in enumerate(attempts):
        try:
            container = av.open(f"video={device}", format="dshow", options=attempt)
            log.info("opened %s with %s", device, attempt)
            return container
        except Exception as exc:
            if i == len(attempts) - 1:
                raise
            log.warning("could not open with %s: %s", attempt, exc)


def video_thread(device, mode, frames, stop, errors):
    try:
        if device == TEST_PATTERN:
            import numpy as np
            x = np.linspace(0, 255, 1280, dtype=np.uint8)
            base = np.dstack([np.tile(x, (720, 1))] * 3)
            i = 0
            while not stop.is_set():
                img = base.copy()
                pos = (i * 12) % 1180
                img[260:460, pos:pos + 100] = (118, 185, 0)
                put_latest(frames, img)
                i += 1
                time.sleep(1 / 30)
            return
        import av
        options = dict(mode or {})
        options["rtbufsize"] = "256M"
        with open_video(av, device, options) as container:
            for frame in container.decode(video=0):
                if stop.is_set():
                    break
                put_latest(frames, frame.to_ndarray(format="rgb24"))
        if not stop.is_set():
            errors.append("Video capture ended (device unplugged or signal lost?)")
    except Exception as exc:
        log.exception("video capture failed")
        errors.append(f"Video capture failed: {exc}")
    finally:
        stop.set()


def audio_thread(device, stop, problems):
    try:
        import av
        import sounddevice as sd
        with av.open(f"audio={device}", format="dshow", options={"audio_buffer_size": "30"}) as container:
            resampler = av.AudioResampler(format="s16", layout="stereo", rate=48000)
            with sd.RawOutputStream(samplerate=48000, channels=2, dtype="int16", latency="low") as out:
                for frame in container.decode(audio=0):
                    if stop.is_set():
                        break
                    for chunk in resampler.resample(frame):
                        out.write(chunk.to_ndarray().tobytes())
    except Exception:
        log.exception("audio passthrough failed (video continues)")
        problems.append("audio OFF (see log)")


# ---------------------------------------------------------------- AI

class Pipeline:
    """Upscale and interpolate. Each effect disables itself if it fails."""

    def __init__(self, scale, quality, multiplier, fg_mode, fg_first):
        import torch
        self.torch = torch
        if not torch.cuda.is_available():
            raise RuntimeError("No CUDA GPU found. An NVIDIA RTX card and current driver are required.")
        torch.zeros(1, device="cuda")  # create the CUDA context before effects load
        self.scale, self.quality = scale, quality
        self.multiplier, self.fg_mode, self.fg_first = multiplier, fg_mode, fg_first
        self.sr = self.fg = None
        self.prev = None
        self.size = None
        self.notes = []

    def _setup(self, h, w):
        import nvvfx
        self.close()
        self.size, self.notes = (h, w), []
        out_w, out_h = w, h
        if self.scale > 1:
            try:
                out_w, out_h = round(w * self.scale), round(h * self.scale)
                if out_h > 4320:
                    raise RuntimeError("output would exceed 4320p")
                sr = nvvfx.VideoSuperRes(quality=nvvfx.VideoSuperRes.QualityLevel[self.quality])
                sr.input_width, sr.input_height = w, h
                sr.output_width, sr.output_height = out_w, out_h
                sr.load()
                self.sr = sr
            except Exception as exc:
                log.exception("super resolution unavailable")
                self.notes.append(f"upscaling OFF: {exc}")
                out_w, out_h = w, h
        if self.multiplier > 1:
            try:
                fg = nvvfx.VideoFrameGeneration(mode=nvvfx.VideoFrameGeneration.Mode[self.fg_mode])
                fg.input_width, fg.input_height = (w, h) if self.fg_first else (out_w, out_h)
                fg.frame_multiplier = self.multiplier
                fg.load()
                self.fg = fg
            except Exception as exc:
                log.exception("frame generation unavailable")
                self.notes.append(f"frame gen OFF (needs RTX 40/50): {exc}")
        log.info("pipeline %dx%d -> %dx%d, sr=%s, fg=x%s, %s", w, h, out_w, out_h,
                 bool(self.sr), self.multiplier if self.fg else 1, self.notes)

    @staticmethod
    def _release(effect):
        if effect:
            try:
                effect.close()
            except Exception:
                log.exception("closing an effect failed")

    def _take(self, output):
        # SDK output memory is reused on the next call: wait, then copy.
        self.torch.cuda.synchronize()
        image = self.torch.from_dlpack(output.image).clone()
        self.torch.cuda.synchronize()
        return image

    def _upscale(self, image):
        if self.sr:
            try:
                self.torch.cuda.synchronize()  # input must be written before the SDK reads it
                return self._take(self.sr.run(image))
            except Exception as exc:
                log.exception("super resolution failed")
                self.notes.append(f"upscaling OFF: {exc}")
                self._release(self.sr)
                self.sr = None
                self.prev = None
        return image

    def _between(self, current):
        previous, self.prev = self.prev, current
        if not self.fg or previous is None or previous.shape != current.shape:
            return []
        try:
            self.torch.cuda.synchronize()
            return [self._take(self.fg.run(previous, current, frame_index=i))
                    for i in range(1, self.multiplier)]
        except Exception as exc:
            log.exception("frame generation failed")
            self.notes.append(f"frame gen OFF: {exc}")
            self._release(self.fg)
            self.fg = None
            return []

    def process(self, rgb):
        """rgb: HxWx3 uint8. Returns the frames to show, in order, as uint8 arrays."""
        torch = self.torch
        if rgb.shape[:2] != self.size:
            self._setup(*rgb.shape[:2])
        image = torch.from_numpy(rgb.copy()).cuda().permute(2, 0, 1).contiguous().float().div_(255)
        if self.fg_first:
            outputs = [self._upscale(f) for f in self._between(image) + [image]]
        else:
            image = self._upscale(image)
            outputs = self._between(image) + [image]
        return [f.mul(255).add_(0.5).clamp_(0, 255).byte().permute(1, 2, 0).contiguous().cpu().numpy()
                for f in outputs]

    def close(self):
        for effect in (self.sr, self.fg):
            self._release(effect)
        self.sr = self.fg = self.prev = None


# ---------------------------------------------------------------- window

def play(cfg):
    import glfw
    from OpenGL import GL

    pipeline = Pipeline(SCALES[cfg["scale"]], cfg["quality"], int(cfg["multiplier"][0]),
                        cfg["fg_mode"], cfg["fg_first"])
    if not glfw.init():
        raise RuntimeError("Could not start the display window.")
    window = glfw.create_window(1280, 720, "CaptureBoost", None, None)
    if not window:
        glfw.terminate()
        raise RuntimeError("Could not open an OpenGL window.")
    glfw.make_context_current(window)
    glfw.swap_interval(1 if cfg["vsync"] else 0)
    windowed = [100, 100, 1280, 720]

    def on_key(win, key, _scan, action, _mods):
        if action != glfw.PRESS:
            return
        if key == glfw.KEY_ESCAPE:
            glfw.set_window_should_close(win, True)
        elif key == glfw.KEY_F11:
            if glfw.get_window_monitor(win):
                glfw.set_window_monitor(win, None, *windowed, 0)
            else:
                windowed[:] = [*glfw.get_window_pos(win), *glfw.get_window_size(win)]
                monitor = glfw.get_primary_monitor()
                mode = glfw.get_video_mode(monitor)
                glfw.set_window_monitor(win, monitor, 0, 0, mode.size.width, mode.size.height,
                                        mode.refresh_rate)
            glfw.swap_interval(1 if cfg["vsync"] else 0)

    glfw.set_key_callback(window, on_key)
    texture = GL.glGenTextures(1)
    GL.glBindTexture(GL.GL_TEXTURE_2D, texture)
    GL.glTexParameteri(GL.GL_TEXTURE_2D, GL.GL_TEXTURE_MIN_FILTER, GL.GL_LINEAR)
    GL.glTexParameteri(GL.GL_TEXTURE_2D, GL.GL_TEXTURE_MAG_FILTER, GL.GL_LINEAR)
    GL.glPixelStorei(GL.GL_UNPACK_ALIGNMENT, 1)
    GL.glEnable(GL.GL_TEXTURE_2D)

    def show(img):
        h, w = img.shape[:2]
        fw, fh = glfw.get_framebuffer_size(window)
        if fw == 0 or fh == 0:
            return
        k = min(fw / w, fh / h)
        vw, vh = int(w * k), int(h * k)
        GL.glViewport(0, 0, fw, fh)
        GL.glClear(GL.GL_COLOR_BUFFER_BIT)
        GL.glViewport((fw - vw) // 2, (fh - vh) // 2, vw, vh)
        GL.glTexImage2D(GL.GL_TEXTURE_2D, 0, GL.GL_RGB8, w, h, 0, GL.GL_RGB, GL.GL_UNSIGNED_BYTE, img)
        GL.glBegin(GL.GL_QUADS)
        for u, v, x, y in ((0, 1, -1, -1), (1, 1, 1, -1), (1, 0, 1, 1), (0, 0, -1, 1)):
            GL.glTexCoord2f(u, v)
            GL.glVertex2f(x, y)
        GL.glEnd()
        glfw.swap_buffers(window)

    frames, stop, errors = queue.Queue(maxsize=1), threading.Event(), []
    problems = []
    threads = [threading.Thread(target=video_thread, daemon=True,
                                args=(cfg["video"], cfg.get("mode_options"), frames, stop, errors))]
    if cfg["audio"] != NONE:
        threads.append(threading.Thread(target=audio_thread, args=(cfg["audio"], stop, problems), daemon=True))
    for thread in threads:
        thread.start()

    last_arrival, interval = None, 1 / 30
    shown, stats_at = 0, time.perf_counter()
    try:
        while not glfw.window_should_close(window) and not stop.is_set():
            glfw.poll_events()
            try:
                rgb = frames.get(timeout=0.05)
            except queue.Empty:
                continue
            now = time.perf_counter()
            if last_arrival is not None:
                interval = 0.9 * interval + 0.1 * min(now - last_arrival, 0.1)
            last_arrival = now
            outputs = pipeline.process(rgb)
            start = time.perf_counter()
            # Spread generated frames over what is left of the source interval.
            step = max(0.0, interval - (start - now)) / len(outputs)
            for i, img in enumerate(outputs):
                while time.perf_counter() < start + i * step:
                    time.sleep(0.0005)
                show(img)
                shown += 1
            elapsed = time.perf_counter() - stats_at
            if elapsed >= 1:
                title = f"CaptureBoost  in {1 / interval:.0f} fps  out {shown / elapsed:.0f} fps"
                for note in pipeline.notes[-1:] + problems:
                    title += "  |  " + note
                glfw.set_window_title(window, title + "  |  F11 fullscreen, Esc quit")
                shown, stats_at = 0, time.perf_counter()
    finally:
        stop.set()
        for thread in threads:
            thread.join(timeout=2)  # release the device before settings probes it again
        try:
            pipeline.close()
        finally:
            glfw.destroy_window(window)
            glfw.terminate()
    if errors:
        raise RuntimeError(errors[0])


# ---------------------------------------------------------------- self-test

def self_test():
    """Run both effects on synthetic frames. Works without a capture card."""
    import numpy as np
    log.info("--- self-test ---")
    try:
        log.info(subprocess.check_output(
            ["nvidia-smi", "--query-gpu=name,driver_version", "--format=csv,noheader"], text=True).strip())
    except Exception as exc:
        log.warning("nvidia-smi failed: %s", exc)
    try:
        pipeline = Pipeline(2.0, "HIGH", 2, "MEDIUM", False)
        a = np.zeros((720, 1280, 3), np.uint8)
        b = a.copy()
        a[200:400, 200:400] = 255
        b[200:400, 260:460] = 255
        pipeline.process(a)
        start = time.perf_counter()
        out = pipeline.process(b)
        ms = (time.perf_counter() - start) * 1000
        upscaled, generated = pipeline.sr is not None, pipeline.fg is not None and len(out) == 2
        notes = list(pipeline.notes)
        pipeline.close()
        result = (f"Super resolution: {'OK' if upscaled else 'FAILED'}\n"
                  f"Frame generation: {'OK' if generated else 'FAILED'}\n"
                  f"720p to 1440p, 2x, one source frame: {ms:.0f} ms\n" + "\n".join(notes))
    except Exception as exc:
        log.exception("self-test failed")
        result = f"Self-test failed: {exc}"
    log.info(result)
    return result


# ---------------------------------------------------------------- settings UI

def settings_dialog():
    import tkinter as tk
    from tkinter import messagebox, ttk

    try:
        saved = json.loads(SETTINGS.read_text())
    except Exception:
        saved = {}
    video, audio = list_devices()
    log.info("video devices: %s; audio devices: %s", video, audio)

    root = tk.Tk()
    root.title("CaptureBoost")
    root.resizable(False, False)
    result, modes = {}, {}

    def row(i, label, key, values, default):
        ttk.Label(root, text=label).grid(row=i, column=0, sticky="w", padx=8, pady=3)
        var = tk.StringVar(value=saved.get(key) if saved.get(key) in values else default)
        box = ttk.Combobox(root, textvariable=var, values=values, state="readonly", width=44)
        box.grid(row=i, column=1, padx=8, pady=3)
        return var, box

    videos = video + [TEST_PATTERN]
    v_video, b_video = row(0, "Capture device", "video", videos, videos[0])
    v_mode, b_mode = row(1, "Capture mode", "mode", [], "")
    v_audio, _ = row(2, "Capture audio", "audio", [NONE] + audio, NONE)
    v_scale, _ = row(3, "AI upscale", "scale", list(SCALES), "1.33x")
    v_quality, _ = row(4, "Upscale quality", "quality", ["LOW", "MEDIUM", "HIGH", "ULTRA"], "HIGH")
    v_mult, _ = row(5, "Frame generation", "multiplier", ["1x (off)", "2x", "3x", "4x"], "2x")
    v_fg, _ = row(6, "Frame gen quality", "fg_mode", ["LOW", "MEDIUM", "HIGH"], "MEDIUM")
    v_first = tk.BooleanVar(value=saved.get("fg_first", False))
    v_vsync = tk.BooleanVar(value=saved.get("vsync", False))
    ttk.Checkbutton(root, text="Generate frames before upscaling (try this if it stutters)",
                    variable=v_first).grid(row=7, column=1, sticky="w", padx=8)
    ttk.Checkbutton(root, text="VSync", variable=v_vsync).grid(row=8, column=1, sticky="w", padx=8)

    def refresh_modes(*_):
        modes.clear()
        if v_video.get() != TEST_PATTERN:
            modes.update(list_modes(v_video.get()))
        labels = ["(device default)"] + list(modes)
        b_mode["values"] = labels
        preferred = next((m for m in modes if m.startswith(("1920x1080 @ 60", "1920x1080 @ 59.9"))), labels[0])
        v_mode.set(saved.get("mode") if saved.get("mode") in labels else preferred)

    b_video.bind("<<ComboboxSelected>>", refresh_modes)
    refresh_modes()

    def start():
        result.update(video=v_video.get(), mode=v_mode.get(), mode_options=modes.get(v_mode.get()),
                      audio=v_audio.get(), scale=v_scale.get(), quality=v_quality.get(),
                      multiplier=v_mult.get(), fg_mode=v_fg.get(), fg_first=v_first.get(),
                      vsync=v_vsync.get())
        SETTINGS.write_text(json.dumps(result))
        root.destroy()

    def test():
        root.config(cursor="watch")
        root.update()
        text = self_test()
        root.config(cursor="")
        messagebox.showinfo("Self-test", f"{text}\n\nLog: {LOG_FILE}")

    buttons = ttk.Frame(root)
    buttons.grid(row=9, column=0, columnspan=2, pady=10)
    ttk.Button(buttons, text="Start", command=start).pack(side="left", padx=5)
    ttk.Button(buttons, text="Self-test", command=test).pack(side="left", padx=5)
    ttk.Button(buttons, text="Open log folder", command=lambda: os.startfile(DATA)).pack(side="left", padx=5)
    root.mainloop()
    return result or None


def main():
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s",
                        handlers=[logging.FileHandler(LOG_FILE, encoding="utf-8"), logging.StreamHandler()])
    if "--selftest" in sys.argv:
        self_test()
        return
    while True:
        cfg = None
        try:
            cfg = settings_dialog()
            if cfg is None:
                return
            play(cfg)
        except Exception as exc:
            log.exception("error")
            import tkinter as tk
            from tkinter import messagebox
            root = tk.Tk()
            root.withdraw()
            messagebox.showerror("CaptureBoost", f"{exc}\n\nLog: {LOG_FILE}")
            root.destroy()
            if cfg is None:
                return


if __name__ == "__main__":
    main()

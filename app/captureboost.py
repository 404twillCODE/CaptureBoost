"""CaptureBoost: live capture card viewer with NVIDIA Video Super Resolution
and NVIDIA Video Frame Generation (nvidia-vfx)."""
import json
import logging
import os
import re
import subprocess
import sys
import threading
import time
from collections import deque
from pathlib import Path

DATA = Path(os.environ.get("LOCALAPPDATA", str(Path.home()))) / "CaptureBoost"
DATA.mkdir(parents=True, exist_ok=True)
LOG_FILE = DATA / "captureboost.log"
SETTINGS = DATA / "settings.json"
TEST_PATTERN = "(test pattern - no capture card)"
NONE = "(none)"
AUTO = "(auto: match capture device)"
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
        self.close()
        self.size, self.notes = (h, w), []
        out_w, out_h = w, h
        if self.scale > 1:
            try:
                out_w, out_h = round(w * self.scale), round(h * self.scale)
                if out_h > 4320:
                    raise RuntimeError("output would exceed 4320p")
                import nvvfx
                sr = nvvfx.VideoSuperRes(quality=nvvfx.VideoSuperRes.QualityLevel[self.quality])
                sr.output_width, sr.output_height = out_w, out_h
                sr.load()
                self.sr = sr
            except Exception as exc:
                log.exception("super resolution unavailable")
                self.notes.append(f"upscaling OFF: {exc}")
                out_w, out_h = w, h
        if self.multiplier > 1:
            try:
                import nvvfx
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


# ---------------------------------------------------------------- timing

def lighter(cfg):
    """The next cheaper setting when the GPU cannot keep up, or None."""
    multiplier = int(cfg["multiplier"][0])
    if multiplier > 1 and cfg["fg_mode"] != "LOW":
        return {**cfg, "fg_mode": "LOW"}, "frame gen quality LOW"
    if multiplier > 2:
        return {**cfg, "multiplier": f"{multiplier - 1}x"}, f"frame gen {multiplier - 1}x"
    names = list(SCALES)
    index = names.index(cfg["scale"])
    if index > 0:
        return {**cfg, "scale": names[index - 1]}, f"upscale {names[index - 1]}"
    return None


class SourceClock:
    """Smooths frame arrival times, which jitter with USB and thread scheduling."""

    def __init__(self, period=1 / 60):
        self.period, self.t, self.gaps = period, None, deque(maxlen=9)

    def tick(self, arrival):
        if self.t is None:
            self.t = arrival
            return self.t
        expected = self.t + self.period
        self.last, previous = arrival, getattr(self, "last", arrival)
        error = arrival - expected
        if abs(error) > 2.5 * self.period:  # signal gap or wrong rate: start over
            self.gaps.append(arrival - previous)
            usual = sorted(self.gaps)[len(self.gaps) // 2]
            if len(self.gaps) == self.gaps.maxlen and 0 < usual < 0.1:
                self.period = usual  # the rate really is different, not a one-off hiccup
            self.t = arrival
        else:
            self.t = expected + 0.05 * error
            self.period += 0.002 * error
        return self.t


class AutoDelay:
    """Smallest playback delay that still lets almost every frame arrive on time."""

    def __init__(self):
        self.samples, self.value = deque(maxlen=120), 0.0

    def update(self, needed):
        self.samples.append(min(needed, 0.2))
        ordered = sorted(self.samples)
        target = ordered[int(0.95 * (len(ordered) - 1))] + 0.002
        if target > self.value:
            self.value = target  # rise at once
        else:
            self.value += 0.01 * (target - self.value)  # fall slowly
        return self.value


class AudioBuffer:
    """Holds a chosen amount of audio, so delay cannot creep upwards over time."""

    def __init__(self, rate=48000, frame_bytes=4):
        self.rate, self.frame_bytes = rate, frame_bytes
        self.data, self.lock, self.target, self.filling = bytearray(), threading.Lock(), 0.02, True

    def _bytes(self, seconds):
        return int(seconds * self.rate) * self.frame_bytes

    def seconds(self):
        return len(self.data) / (self.rate * self.frame_bytes)

    def write(self, chunk):
        with self.lock:
            self.data += chunk
            if len(self.data) > self._bytes(self.target + 0.04):
                del self.data[:len(self.data) - self._bytes(self.target + 0.01)]

    def read(self, size):
        with self.lock:
            if self.filling and len(self.data) < max(size, self._bytes(self.target)):
                return bytes(size)
            self.filling = len(self.data) < size
            if self.filling:
                return bytes(size)
            chunk = bytes(self.data[:size])
            del self.data[:size]
            return chunk


# ---------------------------------------------------------------- audio

def wasapi_inputs():
    """{name: portaudio index} for WASAPI recording devices (lowest latency in shared mode)."""
    import sounddevice as sd
    for api in sd.query_hostapis():
        if "WASAPI" in api["name"]:
            return {d["name"]: i for i in api["devices"]
                    for d in [sd.query_devices(i)] if d["max_input_channels"] > 0}
    return {}


def match_audio(video, names):
    """Find the sound input that belongs to a capture device, by shared words."""
    ignore = {"video", "audio", "camera", "capture", "device", "virtual", "hdmi"}
    words = set(re.findall(r"[a-z0-9]+", video.lower())) - ignore
    words = {w for w in words if len(w) >= 3 and not w.isdigit()}
    # Never pick a microphone automatically: it would feed back through the speakers.
    scored = [(len(words & set(re.findall(r"[a-z0-9]+", n.lower()))), n) for n in names
              if not re.search(r"\bmic(rophone)?\b", n.lower())]
    best = max(scored, default=(0, None))
    return best[1] if best[0] else None


class Audio:
    def __init__(self, name):
        import sounddevice as sd
        index = wasapi_inputs()[name]
        api = sd.query_hostapis(sd.query_devices(index)["hostapi"])
        channels = min(2, sd.query_devices(index)["max_input_channels"])
        self.buffer = AudioBuffer()
        self.volume = 1.0
        common = dict(samplerate=48000, dtype="int16", latency="low",
                      extra_settings=sd.WasapiSettings(auto_convert=True))

        def record(data, _frames, _time, _status):
            raw = bytes(data)
            if channels == 1:
                import numpy as np
                raw = np.repeat(np.frombuffer(raw, np.int16), 2).tobytes()
            self.buffer.write(raw)

        def playback(out, _frames, _time, _status):
            chunk = self.buffer.read(len(out))
            if self.volume != 1.0:
                import numpy as np
                scaled = np.frombuffer(chunk, np.int16) * self.volume
                chunk = np.clip(scaled, -32768, 32767).astype(np.int16).tobytes()
            out[:] = chunk

        self.input = sd.RawInputStream(device=index, channels=channels, callback=record, **common)
        try:
            self.output = sd.RawOutputStream(device=api["default_output_device"], channels=2,
                                             callback=playback, **common)
        except Exception:
            self.input.close()
            raise
        self.input.start()
        self.output.start()

    def device_latency(self):
        return self.input.latency + self.output.latency

    def set_delay(self, video_delay, offset):
        """Match sound to picture; offset is the user's manual correction."""
        self.buffer.target = max(0.01, video_delay - self.device_latency() + offset)

    def latency(self):
        return self.device_latency() + self.buffer.seconds()

    def close(self):
        for stream in (self.input, self.output):
            try:
                stream.close()
            except Exception:
                log.exception("closing audio failed")


# ---------------------------------------------------------------- engine

def open_video(av, device, options):
    """Some cards reject the listed frame rate or size when passed back: relax and retry."""
    attempts = [options,
                {k: v for k, v in options.items() if k != "framerate"},
                {k: v for k, v in options.items() if k not in ("framerate", "video_size")}]
    reason = ""
    for i, attempt in enumerate(attempts):
        # The exception only says "I/O error"; the real reason is in FFmpeg's log.
        av.logging.set_level(av.logging.VERBOSE)
        try:
            with av.logging.Capture() as entries:
                container = av.open(f"video={device}", format="dshow", options=attempt)
            log.info("opened %s with %s", device, attempt)
            return container
        except Exception as exc:
            reason = "".join(e[2] for e in entries).strip()
            log.warning("could not open with %s: %s | %s", attempt, exc, reason)
            if i == len(attempts) - 1:
                raise RuntimeError(
                    f"{exc}. "
                    "Check that no other app (OBS, Discord, Camera, the card's own software) is using "
                    "the card, and that Windows Settings > Privacy & security > Camera allows "
                    "desktop apps.") from exc
        finally:
            av.logging.set_level(None)


CAPTURE_KEYS = ("video", "mode_options")
AI_KEYS = ("scale", "quality", "multiplier", "fg_mode", "fg_first")


class Engine:
    """Capture, AI and display each run on their own thread; settings apply live."""

    stuck = []  # capture threads still waiting on a device that sends no frames

    def __init__(self, cfg):
        self.cfg = dict(cfg)
        self.quit = threading.Event()
        self.lock = threading.Lock()
        self.new_frame = threading.Event()
        self.latest = None  # (rgb, source time, source period)
        self.pending = deque()  # (due time, source time, image)
        self.audio = None
        self.status = {"capture": "", "ai": "", "audio": "", "display": ""}
        self.stats = {k: deque(maxlen=240) for k in ("in", "out", "ai", "latency", "late")}
        self.dropped_source = self.dropped_output = 0
        self.toggle_panel = threading.Event()
        self.toggle_fullscreen = threading.Event()
        self.refresh = 0
        self.capture_stop = None
        self.closing = []
        self.capture = None
        self.threads = [threading.Thread(target=f, daemon=True) for f in (self._process, self._display)]
        for thread in self.threads:
            thread.start()
        self._start_capture()
        self._start_audio()

    # -- settings

    def update(self, cfg):
        old, self.cfg = self.cfg, dict(cfg)
        capture = any(old.get(k) != cfg.get(k) for k in CAPTURE_KEYS)
        if capture:
            self._start_capture()
        if capture or old.get("audio") != cfg.get("audio"):
            self._start_audio()
        self._set_volume()

    def _set_volume(self):
        if self.audio:
            muted = self.cfg.get("mute", False)
            self.audio.volume = 0.0 if muted else self.cfg.get("volume", 100) / 100

    def stop(self):
        self.quit.set()
        self._stop_capture()
        for thread in self.threads:
            thread.join(timeout=120)  # model loading must finish before another starts
        if self.audio:
            self.audio.close()
            self.audio = None

    # -- capture and audio

    def _stop_capture(self):
        if self.capture:
            self.capture_stop.set()
            self.capture.join(timeout=2)
            if self.capture.is_alive():
                Engine.stuck.append(self.capture)
            self.capture = None

    def _start_capture(self):
        self._stop_capture()
        self.capture_stop = threading.Event()
        self.status["capture"] = "opening..."
        self.capture = threading.Thread(target=self._capture, daemon=True,
                                        args=(self.cfg["video"], self.cfg.get("mode_options"), self.capture_stop))
        self.capture.start()

    def _start_audio(self):
        if self.audio:
            self.audio.close()
            self.audio = None
        self.status["audio"] = ""
        try:
            name = self.cfg.get("audio", AUTO)
            if name == AUTO:
                name = match_audio(self.cfg["video"], list(wasapi_inputs()))
                if not name:
                    self.status["audio"] = "no matching sound input; pick one"
                    return
            if name != NONE:
                self.audio = Audio(name)
                self._set_volume()
                log.info("audio from %s", name)
        except Exception as exc:
            log.exception("audio passthrough failed (video continues)")
            self.status["audio"] = f"audio OFF: {exc}"

    def _publish(self, rgb, clock):
        now = time.perf_counter()
        stamp = clock.tick(now)
        self.stats["in"].append(now)
        with self.lock:
            if self.latest is not None:
                self.dropped_source += 1
            self.latest = (rgb, stamp, clock.period)
        self.new_frame.set()

    def _capture(self, device, mode, stop):
        try:
            if device == TEST_PATTERN:
                import numpy as np
                x = np.linspace(0, 255, 1280, dtype=np.uint8)
                base = np.dstack([np.tile(x, (720, 1))] * 3)
                clock, i, due = SourceClock(1 / 60), 0, time.perf_counter()
                self.status["capture"] = "test pattern"
                while not stop.is_set():
                    img = base.copy()
                    pos = (i * 6) % 1180
                    img[260:460, pos:pos + 100] = (118, 185, 0)
                    self._publish(img, clock)
                    i += 1
                    due += 1 / 60
                    time.sleep(max(0, due - time.perf_counter()))
                return
            while any(t.is_alive() for t in Engine.stuck):
                self.status["capture"] = "waiting for the device to be released (no signal?)"
                if stop.wait(0.2):
                    return
            import av
            options = dict(mode or {})
            options["rtbufsize"] = "64M"
            clock = SourceClock(1 / float(options.get("framerate", 60)))
            with open_video(av, device, options) as container:
                self.status["capture"] = "running"
                for frame in container.decode(video=0):
                    if stop.is_set():
                        return
                    self._publish(frame.to_ndarray(format="rgb24"), clock)
            if not stop.is_set():
                self.status["capture"] = "ended (device unplugged or signal lost?)"
        except Exception as exc:
            log.exception("video capture failed")
            self.status["capture"] = f"Video capture failed: {exc}"

    # -- AI

    def _process(self):
        pipeline, key, delay = None, None, AutoDelay()
        chosen_by_user, reduced, note, costs = None, None, "", deque(maxlen=90)
        while not self.quit.is_set():
            if not self.new_frame.wait(0.05):
                continue
            self.new_frame.clear()
            with self.lock:
                item, self.latest = self.latest, None
            if item is None:
                continue
            rgb, stamp, period = item
            cfg = self.cfg
            asked = tuple(cfg[k] for k in AI_KEYS) + (cfg.get("auto_reduce", True),)
            if asked != chosen_by_user:  # a new choice cancels earlier reductions
                chosen_by_user, reduced, note = asked, None, ""
                costs.clear()
            cfg = reduced or cfg
            try:
                wanted = tuple(cfg[k] for k in AI_KEYS)
                if wanted != key:
                    if pipeline:
                        pipeline.close()
                    pipeline, key, delay = None, wanted, AutoDelay()
                    self.status["ai"] = "loading AI effects..."
                    costs.clear()
                    self.dropped_source = self.dropped_output = 0
                    for values in self.stats.values():
                        values.clear()
                    with self.lock:
                        self.pending.clear()
                    pipeline = Pipeline(SCALES[cfg["scale"]], cfg["quality"], int(cfg["multiplier"][0]),
                                        cfg["fg_mode"], cfg["fg_first"])
                # Never show more frames than the screen can. This uses the capture mode's
                # nominal rate, and changing the count does not reload the models.
                capped, multiplier = "", int(cfg["multiplier"][0])
                if self.refresh and self.cfg.get("vsync", True):
                    nominal = float((self.cfg.get("mode_options") or {}).get("framerate", 60))
                    allowed = max(1, int(self.refresh / nominal * 1.03))
                    if multiplier > allowed:
                        multiplier = allowed
                        capped = f"frame gen limited to {allowed}x by the {self.refresh} Hz screen"
                pipeline.multiplier = multiplier
                if pipeline.fg and multiplier > 1:
                    pipeline.fg.frame_multiplier = multiplier
                loading = pipeline.size != rgb.shape[:2]
                start = time.perf_counter()
                outputs = pipeline.process(rgb)
                done = time.perf_counter()
                self.status["ai"] = "; ".join(pipeline.notes[-2:] + [n for n in (note, capped) if n])
                if loading:
                    continue  # model load time would distort the timing
                self.stats["ai"].append(done - start)
                costs.append(done - start)
                if self.cfg.get("auto_reduce", True) and len(costs) == costs.maxlen \
                        and sorted(costs)[len(costs) // 2] > 0.92 * period:
                    step = lighter(cfg)
                    if step:
                        reduced, note = step[0], f"GPU too slow, reduced to {step[1]}"
                        log.info(note)
                    costs.clear()
                wait = delay.update(done - stamp)
                with self.lock:
                    for i, img in enumerate(outputs):
                        self.pending.append((stamp + wait + i * period / len(outputs), stamp, img))
                    while len(self.pending) > 12:
                        self.pending.popleft()
                        self.dropped_output += 1
            except Exception as exc:
                log.exception("processing failed")
                self.status["ai"] = f"processing failed, showing video without AI: {exc}"
                if pipeline:
                    pipeline.close()
                pipeline, key = None, None
                step = lighter(cfg) if self.cfg.get("auto_reduce", True) else None
                reduced = step[0] if step else {**cfg, "scale": "Off", "multiplier": "1x (off)"}
                note = f"reduced after an error: {step[1] if step else 'AI off'}"
                with self.lock:
                    self.pending.append((stamp, stamp, rgb))
        if pipeline:
            pipeline.close()

    # -- display

    def _next_frame(self):
        """Newest frame that is due, or (None, seconds until the next one)."""
        now = time.perf_counter()
        chosen = None
        with self.lock:
            while self.pending and self.pending[0][0] <= now + 0.0003:
                if chosen:
                    self.dropped_output += 1
                chosen = self.pending.popleft()
            wait = self.pending[0][0] - now if self.pending else 0.002
        return chosen, wait

    def _display(self):
        try:
            try:
                self._display_loop()
            finally:
                import glfw
                glfw.terminate()  # also destroys the window, even after an error
        except Exception as exc:
            log.exception("display failed")
            self.status["display"] = f"display failed: {exc}"
        self.quit.set()

    def _display_loop(self):
        import glfw
        from OpenGL import GL

        if not glfw.init():
            raise RuntimeError("Could not start the display window.")
        window = glfw.create_window(1280, 720, "CaptureBoost", None, None)
        if not window:
            glfw.terminate()
            raise RuntimeError("Could not open an OpenGL window.")
        glfw.make_context_current(window)
        windowed = [100, 100, 1280, 720]

        def current_monitor():
            x, y = glfw.get_window_pos(window)
            w, h = glfw.get_window_size(window)
            for monitor in glfw.get_monitors():
                mx, my = glfw.get_monitor_pos(monitor)
                mode = glfw.get_video_mode(monitor)
                if mx <= x + w // 2 < mx + mode.size.width and my <= y + h // 2 < my + mode.size.height:
                    return monitor
            return glfw.get_primary_monitor()

        vsync = [None]
        checked = [0.0]
        clicked = [0.0]

        is_full = [False]

        def fullscreen():
            """Borderless window over the whole monitor: no mode switch, survives losing focus."""
            if is_full[0]:
                glfw.set_window_attrib(window, glfw.DECORATED, True)
                glfw.set_window_monitor(window, None, *windowed, 0)
            else:
                windowed[:] = [*glfw.get_window_pos(window), *glfw.get_window_size(window)]
                monitor = current_monitor()
                x, y = glfw.get_monitor_pos(monitor)
                mode = glfw.get_video_mode(monitor)
                glfw.set_window_attrib(window, glfw.DECORATED, False)
                glfw.set_window_monitor(window, None, x, y, mode.size.width, mode.size.height, 0)
            is_full[0] = not is_full[0]
            vsync[0] = None

        def on_mouse(_win, button, action, _mods):
            if button == glfw.MOUSE_BUTTON_LEFT and action == glfw.PRESS:
                now = time.perf_counter()
                if now - clicked[0] < 0.4:
                    self.toggle_fullscreen.set()
                    now = 0.0
                clicked[0] = now

        def on_key(win, key, _scan, action, _mods):
            if action != glfw.PRESS:
                return
            if key in (glfw.KEY_F11, glfw.KEY_F) or key == glfw.KEY_ESCAPE and is_full[0]:
                self.toggle_fullscreen.set()
            elif key == glfw.KEY_F1:
                if is_full[0]:
                    fullscreen()  # the panel would be hidden behind the video
                self.toggle_panel.set()

        glfw.set_key_callback(window, on_key)
        glfw.set_mouse_button_callback(window, on_mouse)
        texture = GL.glGenTextures(1)
        GL.glBindTexture(GL.GL_TEXTURE_2D, texture)
        GL.glTexParameteri(GL.GL_TEXTURE_2D, GL.GL_TEXTURE_MIN_FILTER, GL.GL_LINEAR)
        GL.glTexParameteri(GL.GL_TEXTURE_2D, GL.GL_TEXTURE_MAG_FILTER, GL.GL_LINEAR)
        GL.glPixelStorei(GL.GL_UNPACK_ALIGNMENT, 1)
        GL.glEnable(GL.GL_TEXTURE_2D)
        size = image = None
        drawn_for = None

        while not self.quit.is_set() and not glfw.window_should_close(window):
            glfw.poll_events()
            if self.toggle_fullscreen.is_set():
                self.toggle_fullscreen.clear()
                fullscreen()
            if time.perf_counter() - checked[0] > 1:
                checked[0] = time.perf_counter()
                self.refresh = glfw.get_video_mode(current_monitor()).refresh_rate
            if vsync[0] != self.cfg.get("vsync", True):
                vsync[0] = self.cfg.get("vsync", True)
                glfw.swap_interval(1 if vsync[0] else 0)
            chosen, wait = self._next_frame()
            framebuffer = glfw.get_framebuffer_size(window)
            if chosen is None and framebuffer == drawn_for:
                time.sleep(min(max(wait - 0.0002, 0.0002), 0.002))
                continue
            fw, fh = framebuffer
            if fw == 0 or fh == 0:
                time.sleep(0.01)
                continue
            if chosen:
                image = chosen[2]
                h, w = image.shape[:2]
                if size != (w, h):
                    size = (w, h)
                    GL.glTexImage2D(GL.GL_TEXTURE_2D, 0, GL.GL_RGB8, w, h, 0, GL.GL_RGB, GL.GL_UNSIGNED_BYTE, None)
                GL.glTexSubImage2D(GL.GL_TEXTURE_2D, 0, 0, 0, w, h, GL.GL_RGB, GL.GL_UNSIGNED_BYTE, image)
            GL.glViewport(0, 0, fw, fh)
            GL.glClear(GL.GL_COLOR_BUFFER_BIT)
            if image is not None:
                k = min(fw / size[0], fh / size[1])
                vw, vh = int(size[0] * k), int(size[1] * k)
                GL.glViewport((fw - vw) // 2, (fh - vh) // 2, vw, vh)
                GL.glBegin(GL.GL_QUADS)
                for u, v, x, y in ((0, 1, -1, -1), (1, 1, 1, -1), (1, 0, 1, 1), (0, 0, -1, 1)):
                    GL.glTexCoord2f(u, v)
                    GL.glVertex2f(x, y)
                GL.glEnd()
            glfw.swap_buffers(window)
            drawn_for = framebuffer
            if chosen:
                now = time.perf_counter()
                self.stats["out"].append(now)
                self.stats["latency"].append(now - chosen[1])
                self.stats["late"].append(now - chosen[0])
                audio, recent = self.audio, list(self.stats["latency"])[-60:]
                if audio and recent:
                    video = sum(recent) / len(recent) if self.cfg.get("av_sync", True) else 0
                    audio.set_delay(video, self.cfg.get("audio_offset", 0) / 1000)

    # -- numbers for the performance view

    def report(self):
        def rate(times):
            t = list(times)[-120:]
            if len(t) < 2 or time.perf_counter() - t[-1] > 1:
                return 0.0, 0.0, 0.0
            gaps = sorted(b - a for a, b in zip(t, t[1:]))
            mean = sum(gaps) / len(gaps)
            return 1 / mean, mean * 1000, gaps[int(0.99 * (len(gaps) - 1))] * 1000

        def ms(values):
            v = sorted(values)
            if not v:
                return 0.0, 0.0
            return sum(v) / len(v) * 1000, v[int(0.95 * (len(v) - 1))] * 1000

        fin, fout = rate(self.stats["in"]), rate(self.stats["out"])
        ai, latency, late = ms(self.stats["ai"]), ms(self.stats["latency"]), ms(self.stats["late"])
        lines = [f"Input              {fin[0]:6.1f} fps",
                 f"Output             {fout[0]:6.1f} fps",
                 f"Frame spacing      {fout[1]:6.1f} ms  (worst 1%: {fout[2]:.1f})",
                 f"AI processing      {ai[0]:6.1f} ms  (95%: {ai[1]:.1f})",
                 f"Video delay added  {latency[0]:6.1f} ms  (95%: {latency[1]:.1f})",
                 f"Shown late by      {late[0]:6.1f} ms  (95%: {late[1]:.1f})",
                 f"Frames skipped     {self.dropped_source} input, {self.dropped_output} output"]
        audio = self.audio
        if audio:
            lines.append(f"Audio delay        {audio.latency() * 1000:6.1f} ms  (estimate)")
        lines.append("Delay is measured inside this PC only, not console to screen.")
        return "\n".join(lines)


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


# ---------------------------------------------------------------- control panel

def control_panel():
    """Settings window that stays open beside the video; every change applies at once."""
    import tkinter as tk
    from tkinter import ttk

    try:
        saved = json.loads(SETTINGS.read_text())
    except Exception:
        saved = {}
    video, _ = list_devices()
    try:
        audio = list(wasapi_inputs())
    except Exception:
        log.exception("could not list sound inputs")
        audio = []
    log.info("video devices: %s; sound inputs: %s", video, audio)

    root = tk.Tk()
    root.title("CaptureBoost settings")
    root.resizable(False, False)
    modes, engine = {}, [None]

    def row(i, label, key, values, default):
        ttk.Label(root, text=label).grid(row=i, column=0, sticky="w", padx=8, pady=3)
        var = tk.StringVar(value=saved.get(key) if saved.get(key) in values else default)
        box = ttk.Combobox(root, textvariable=var, values=values, state="readonly", width=44)
        box.grid(row=i, column=1, padx=8, pady=3)
        box.bind("<<ComboboxSelected>>", lambda _e: apply())
        return var, box

    videos = video + [TEST_PATTERN]
    v_video, b_video = row(0, "Capture device", "video", videos, videos[0])
    v_mode, b_mode = row(1, "Capture mode", "mode", [], "")
    v_audio, _ = row(2, "Sound input", "audio", [AUTO, NONE] + audio, AUTO)
    v_scale, _ = row(3, "AI upscale", "scale", list(SCALES), "1.33x")
    v_quality, _ = row(4, "Upscale quality", "quality", ["LOW", "MEDIUM", "HIGH", "ULTRA"], "HIGH")
    v_mult, _ = row(5, "Frame generation", "multiplier", ["1x (off)", "2x", "3x", "4x"], "2x")
    v_fg, _ = row(6, "Frame gen quality", "fg_mode", ["LOW", "MEDIUM", "HIGH"], "MEDIUM")
    v_first = tk.BooleanVar(value=saved.get("fg_first", False))
    v_vsync = tk.BooleanVar(value=saved.get("vsync2", True))
    v_sync = tk.BooleanVar(value=saved.get("av_sync", True))
    v_offset = tk.IntVar(value=saved.get("audio_offset", 0))
    v_auto = tk.BooleanVar(value=saved.get("auto_reduce", True))
    v_mute = tk.BooleanVar(value=saved.get("mute", False))
    v_volume = tk.IntVar(value=saved.get("volume", 100))
    ttk.Label(root, text="Volume (%)").grid(row=13, column=0, sticky="w", padx=8)
    tk.Scale(root, from_=0, to=150, orient="horizontal", variable=v_volume, length=300,
             command=lambda _v: apply()).grid(row=13, column=1, sticky="w", padx=8)
    for i, text, var in ((14, "Mute", v_mute), (15, "Lower settings automatically if the GPU is too slow", v_auto)):
        ttk.Checkbutton(root, text=text, variable=var, command=lambda: apply()).grid(
            row=i, column=1, sticky="w", padx=8)
    for i, text, var in ((7, "Generate frames before upscaling (try this if it stutters)", v_first),
                         (8, "VSync (no tearing)", v_vsync),
                         (9, "Auto sync sound to picture", v_sync)):
        ttk.Checkbutton(root, text=text, variable=var, command=lambda: apply()).grid(
            row=i, column=1, sticky="w", padx=8)
    ttk.Label(root, text="Sound offset (ms)").grid(row=10, column=0, sticky="w", padx=8)
    tk.Scale(root, from_=-100, to=200, orient="horizontal", variable=v_offset, length=300,
             command=lambda _v: apply()).grid(row=10, column=1, sticky="w", padx=8)

    def config():
        return dict(video=v_video.get(), mode=v_mode.get(), mode_options=modes.get(v_mode.get()),
                    audio=v_audio.get(), scale=v_scale.get(), quality=v_quality.get(),
                    multiplier=v_mult.get(), fg_mode=v_fg.get(), fg_first=v_first.get(),
                    vsync=v_vsync.get(), vsync2=v_vsync.get(), av_sync=v_sync.get(),
                    audio_offset=v_offset.get(),
                    volume=v_volume.get(), mute=v_mute.get(), auto_reduce=v_auto.get(),
                    show_stats=show_stats.get())

    def apply():
        cfg = config()
        SETTINGS.write_text(json.dumps(cfg))
        if engine[0]:
            engine[0].update(cfg)

    def refresh_modes():
        modes.clear()
        if v_video.get() != TEST_PATTERN:
            modes.update(list_modes(v_video.get()))
        labels = ["(device default)"] + list(modes)
        b_mode["values"] = labels
        preferred = next((m for m in modes if m.startswith(("1920x1080 @ 60", "1920x1080 @ 59.9"))), labels[0])
        wanted = v_mode.get() or saved.get("mode")
        v_mode.set(wanted if wanted in labels else preferred)

    def device_changed(_event):
        # Stop first: listing modes needs the device to be free.
        running = engine[0] is not None
        if running:
            stop()
        v_mode.set("")
        refresh_modes()
        if running:
            start()
        apply()

    b_video.bind("<<ComboboxSelected>>", device_changed)
    refresh_modes()

    def start():
        if not engine[0]:
            apply()
            engine[0] = Engine(config())
            b_start.config(text="Stop")

    def stop():
        if engine[0]:
            engine[0].stop()
            engine[0] = None
            b_start.config(text="Start")

    def test():
        running = engine[0] is not None
        stop()
        status.set("Running self-test...")
        root.update()
        text = self_test()
        status.set(f"{text}\nLog: {LOG_FILE}")
        if running:
            start()

    show_stats = tk.BooleanVar(value=saved.get("show_stats", False))

    def toggle_stats():
        show_stats.set(not show_stats.get())
        if show_stats.get():
            stats_label.grid()
        else:
            stats_label.grid_remove()
        apply()

    def toggle_fullscreen():
        if not engine[0]:
            start()
        engine[0].toggle_fullscreen.set()

    buttons = ttk.Frame(root)
    buttons.grid(row=16, column=0, columnspan=2, pady=10)
    b_start = ttk.Button(buttons, text="Start", command=lambda: stop() if engine[0] else start())
    b_start.pack(side="left", padx=5)
    for text, command in (("Fullscreen", toggle_fullscreen), ("Performance", toggle_stats), ("Self-test", test),
                          ("Open log folder", lambda: os.startfile(DATA))):
        ttk.Button(buttons, text=text, command=command).pack(side="left", padx=5)

    status = tk.StringVar(value="Press Start. Video window: double-click, F or F11 for fullscreen; Esc leaves; F1 shows settings.")
    ttk.Label(root, textvariable=status, wraplength=440, justify="left").grid(
        row=17, column=0, columnspan=2, sticky="w", padx=8, pady=(0, 8))
    stats = tk.StringVar(value="Start the video to see numbers.")
    stats_label = ttk.Label(root, textvariable=stats, font=("Consolas", 9), justify="left")
    stats_label.grid(row=18, column=0, columnspan=2, sticky="w", padx=8, pady=(0, 8))
    if not show_stats.get():
        stats_label.grid_remove()

    def tick():
        current = engine[0]
        if current:
            if current.toggle_panel.is_set():
                current.toggle_panel.clear()
                root.deiconify()
                root.attributes("-topmost", True)
                root.after(200, lambda: root.attributes("-topmost", False))
                root.focus_force()
            if current.quit.is_set():  # video window closed
                problem = current.status["display"]
                stop()
                status.set(problem or "Stopped.")
            else:
                status.set("  |  ".join(v for v in current.status.values() if v) or "running")
                if show_stats.get():
                    stats.set(current.report())
        root.after(300, tick)

    def close():
        stop()
        root.destroy()

    root.protocol("WM_DELETE_WINDOW", close)
    tick()
    root.mainloop()


def main():
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s",
                        handlers=[logging.FileHandler(LOG_FILE, encoding="utf-8"), logging.StreamHandler()])
    if "--selftest" in sys.argv:
        result = self_test()
        sys.exit(1 if "FAILED" in result.upper() else 0)
    try:
        import ctypes
        ctypes.windll.winmm.timeBeginPeriod(1)  # 1 ms sleep accuracy
    except Exception:
        pass
    sys.setswitchinterval(0.001)  # let the display thread wake on time
    try:
        control_panel()
    except Exception as exc:
        log.exception("error")
        import tkinter as tk
        from tkinter import messagebox
        root = tk.Tk()
        root.withdraw()
        messagebox.showerror("CaptureBoost", f"{exc}\n\nLog: {LOG_FILE}")
        root.destroy()


if __name__ == "__main__":
    main()

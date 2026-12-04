//! Capture devices through Media Foundation, delivered as top-down RGBA.

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{GUID, PWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

#[derive(Clone, Debug)]
pub struct Mode {
    pub label: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    index: u32,
}

/// COM and Media Foundation for the calling thread. The window thread already has COM,
/// in which case CoInitializeEx just reports a different mode, which is fine.
fn start() -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    }
    Ok(())
}

fn activates() -> Result<Vec<(String, IMFActivate)>> {
    start()?;
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("no attributes")?;
        attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        MFEnumDeviceSources(&attributes, &mut list, &mut count)?;
        let mut found = Vec::new();
        for i in 0..count as usize {
            let Some(activate) = std::ptr::read(list.add(i)) else { continue };
            let mut name = PWSTR::null();
            let mut length = 0;
            if activate.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut name, &mut length).is_ok() {
                found.push((name.to_string().unwrap_or_default(), activate));
                CoTaskMemFree(Some(name.0 as *const _));
            }
        }
        CoTaskMemFree(Some(list as *const _));
        Ok(found)
    }
}

pub fn devices() -> Vec<String> {
    match activates() {
        Ok(v) => v.into_iter().map(|(n, _)| n).collect(),
        Err(e) => {
            log::error!("listing capture devices failed: {e:#}");
            Vec::new()
        }
    }
}

struct Open {
    source: IMFMediaSource,
    reader: IMFSourceReader,
}

impl Drop for Open {
    fn drop(&mut self) {
        // Releases the device for the next opener.
        unsafe {
            let _ = self.source.Shutdown();
        }
    }
}

fn open(device: &str) -> Result<Open> {
    let activate = activates()?
        .into_iter()
        .find(|(n, _)| n == device)
        .map(|(_, a)| a)
        .ok_or_else(|| anyhow!("\"{device}\" is not connected"))?;
    unsafe {
        let mut link = PWSTR::null();
        let mut length = 0;
        if activate.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, &mut link, &mut length).is_ok() {
            log::info!("capture hardware: {}", hardware_id(&link.to_string().unwrap_or_default()));
            CoTaskMemFree(Some(link.0 as *const _));
        }
        let source: IMFMediaSource = activate.ActivateObject().context("could not open the device")?;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("no attributes")?;
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &attributes)
            .context("could not read from the device (is another app using it?)")?;
        Ok(Open { source, reader })
    }
}

/// The bus, maker and product from a device path, without the unit's serial number.
fn hardware_id(link: &str) -> String {
    link.trim_start_matches(r"\\?\").split('#').take(2).collect::<Vec<_>>().join(" ")
}

fn pair(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

fn format_name(subtype: &GUID) -> String {
    let code = subtype.data1.to_le_bytes();
    if code.iter().all(|c| c.is_ascii_alphanumeric()) {
        String::from_utf8_lossy(&code).to_string()
    } else {
        "RGB".into()
    }
}

fn modes_of(reader: &IMFSourceReader) -> Vec<Mode> {
    let mut modes: Vec<Mode> = Vec::new();
    for index in 0.. {
        let Ok(kind) = (unsafe { reader.GetNativeMediaType(VIDEO, index) }) else { break };
        unsafe {
            let (Ok(size), Ok(rate), Ok(subtype)) =
                (kind.GetUINT64(&MF_MT_FRAME_SIZE), kind.GetUINT64(&MF_MT_FRAME_RATE), kind.GetGUID(&MF_MT_SUBTYPE))
            else {
                continue;
            };
            let (width, height) = pair(size);
            let (num, den) = pair(rate);
            let fps = num as f64 / den.max(1) as f64;
            let label = format!("{width}x{height} @ {} fps ({})", fps.round(), format_name(&subtype));
            if !modes.iter().any(|m| m.label == label) {
                modes.push(Mode { label, width, height, fps, index });
            }
        }
    }
    modes.sort_by(|a, b| (b.width * b.height, b.fps as u32).cmp(&(a.width * a.height, a.fps as u32)));
    modes
}

/// 1080p60 if offered, uncompressed first, else the best mode.
pub fn preferred(modes: &[Mode]) -> Option<&Mode> {
    let full_hd = |m: &&Mode| m.width == 1920 && m.height == 1080 && (m.fps - 60.0).abs() < 1.0;
    modes
        .iter()
        .find(|m| full_hd(m) && !m.label.contains("MJPG"))
        .or_else(|| modes.iter().find(full_hd))
        .or_else(|| modes.first())
}

/// Reads frames until `stopped` returns true. Blocks while the device sends nothing.
pub fn run(
    device: &str,
    mode: &str,
    listed: impl FnOnce(&[Mode]),
    stopped: impl Fn() -> bool,
    mut frame: impl FnMut(Vec<u8>, u32, u32, std::time::Instant, Option<f64>),
) -> Result<()> {
    let opened = open(device)?;
    let reader = &opened.reader;
    let modes = modes_of(reader);
    listed(&modes);
    let chosen = modes.iter().find(|m| m.label == mode).or_else(|| preferred(&modes));
    unsafe {
        if let Some(m) = chosen {
            // The label rounds the rate; 59.94 and 60 matter for stutter.
            log::info!("capture mode: {}, exactly {:.3} fps", m.label, m.fps);
            let native = reader.GetNativeMediaType(VIDEO, m.index)?;
            reader.SetCurrentMediaType(VIDEO, None, &native).context("the device refused this capture mode")?;
        }
        let rgb = MFCreateMediaType()?;
        rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(VIDEO, None, &rgb).context("this capture format cannot be converted")?;
        let layout = || -> Result<(u32, u32, i32)> {
            let current = reader.GetCurrentMediaType(VIDEO)?;
            let (width, height) = pair(current.GetUINT64(&MF_MT_FRAME_SIZE)?);
            let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(width as i32 * 4);
            log::info!("opened {device} {width}x{height} stride {stride} (asked for {mode:?})");
            Ok((width, height, stride))
        };
        let (mut width, mut height, mut stride) = layout()?;
        let mut short = 0;
        while !stopped() {
            let mut flags = 0;
            let mut sample = None;
            reader
                .ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))
                .context("reading from the device failed")?;
            if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
                bail!("the device stopped sending video (unplugged or no signal?)");
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                (width, height, stride) = layout()?;
            }
            let Some(sample) = sample else { continue };
            let arrived = std::time::Instant::now();
            // How old the picture already is, by the time the driver put on it. For the log.
            let age = sample
                .GetUINT64(&MFSampleExtension_DeviceTimestamp)
                .ok()
                .and_then(|t| i64::try_from(t).ok())
                .map(|t| (MFGetSystemTime() - t) as f64 / 10_000.0)
                .filter(|ms| (0.0..1000.0).contains(ms));
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = std::ptr::null_mut();
            let mut length = 0;
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let row = width as usize * 4;
            let pitch = stride.unsigned_abs() as usize;
            let complete = pitch >= row && length as usize >= pitch * height as usize;
            let mut rgba = Vec::new();
            if complete {
                let bytes = std::slice::from_raw_parts(data, length as usize);
                rgba = convert(bytes, row, height as usize, pitch, stride < 0);
            }
            buffer.Unlock()?;
            if complete {
                short = 0;
                frame(rgba, width, height, arrived, age);
            } else {
                short += 1;
                if short > 120 {
                    bail!("the device keeps sending incomplete frames");
                }
            }
        }
        Ok(())
    }
}

/// Rows of BGRX, possibly bottom-up and padded, to tight top-down RGBA. Split over a few
/// threads, as this is time added to every frame.
fn convert(bytes: &[u8], row: usize, height: usize, pitch: usize, bottom_up: bool) -> Vec<u8> {
    let mut rgba = vec![0u8; row * height];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
    let rows = height.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (n, part) in rgba.chunks_mut(rows * row.max(1)).enumerate() {
            scope.spawn(move || {
                for (i, out) in part.chunks_exact_mut(row).enumerate() {
                    let y = n * rows + i;
                    let from = if bottom_up { height - 1 - y } else { y } * pitch;
                    out.copy_from_slice(&bytes[from..from + row]);
                    bgrx_to_rgba(out);
                }
            });
        }
    });
    rgba
}

fn bgrx_to_rgba(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
        let swapped = (v & 0x0000_ff00) | ((v >> 16) & 0xff) | ((v & 0xff) << 16) | 0xff00_0000;
        px.copy_from_slice(&swapped.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hardware_id_leaves_out_the_serial_number() {
        let id = super::hardware_id(r"\\?\usb#vid_0fd9&pid_008b&mi_00#7&serial&0&0000#{e5323777}\global");
        assert_eq!(id, "usb vid_0fd9&pid_008b&mi_00");
    }

    #[test]
    fn converts_padded_bottom_up_rows() {
        // Seven rows of one pixel, two bytes of padding each.
        let bytes: Vec<u8> = (0..7u8).flat_map(|y| [y, 0, 100, 0, 9, 9]).collect();
        let out = super::convert(&bytes, 4, 7, 6, true);
        let expected: Vec<u8> = (0..7u8).rev().flat_map(|y| [100, 0, y, 255]).collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn swaps_red_and_blue_and_makes_opaque() {
        let mut p = vec![1, 2, 3, 0, 10, 20, 30, 40];
        super::bgrx_to_rgba(&mut p);
        assert_eq!(p, vec![3, 2, 1, 255, 30, 20, 10, 255]);
    }
}

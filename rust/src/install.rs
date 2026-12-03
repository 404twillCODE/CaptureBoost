//! Finds NVIDIA's runtime, or downloads it from NVIDIA. It is never shipped with this program.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const WHEEL: &str = "https://pypi.nvidia.com/nvidia-vfx/nvidia_vfx-0.2.0.0-cp312-abi3-win_amd64.whl";
const SHA256: &str = "cebaa12411f7e22b39293205c5c4d07b8073d14ca1e0e7727ee4375207a36445";

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("CaptureBoost")
}

fn complete(libs: &Path) -> bool {
    ["NVVideoEffects.dll", "NVCVImage.dll", "nvVFXVideoSuperRes.dll", "nvVFXVideoFrameGeneration.dll", "nvngx_vsr.dll", "cudart64_12.dll"]
        .iter()
        .all(|f| libs.join(f).is_file())
}

/// The folder with NVIDIA's DLLs, if it is already on this PC.
pub fn find() -> Option<PathBuf> {
    let data = data_dir();
    // The second one is where the earlier Python version installed it.
    [data.join(r"nvvfx\libs"), data.join(r"env\Lib\site-packages\nvvfx\libs")]
        .into_iter()
        .find(|d| complete(d))
}

/// NVIDIA's DLLs need Microsoft's C++ runtime, which most PCs already have.
pub fn missing_vc_runtime() -> bool {
    ["msvcp140.dll", "vcruntime140.dll"]
        .iter()
        .any(|name| {
            use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
            unsafe { Library::load_with_flags(name, LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_err()
        })
}

/// Downloads and unpacks the runtime. `progress` receives (bytes done, total, step).
pub fn install(progress: impl Fn(u64, u64, &str)) -> Result<PathBuf> {
    let data = data_dir();
    std::fs::create_dir_all(&data)?;
    let part = data.join("nvvfx.download");
    // Without these a stalled connection would wait for ever.
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .build();
    let response = agent.get(WHEEL).call().context("could not download from pypi.nvidia.com")?;
    let total: u64 = response.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut reader = response.into_reader();
    let mut file = std::fs::File::create(&part)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    let mut done = 0;
    loop {
        let n = reader.read(&mut buffer).context("the download was interrupted")?;
        if n == 0 {
            break;
        }
        file.write_all(&buffer[..n])?;
        hash.update(&buffer[..n]);
        done += n as u64;
        progress(done, total, "Downloading from NVIDIA");
    }
    drop(file);
    let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if digest != SHA256 {
        let _ = std::fs::remove_file(&part);
        bail!("the download failed its checksum, please try again");
    }

    let target = data.join("nvvfx");
    let staging = data.join("nvvfx.new");
    let _ = std::fs::remove_dir_all(&staging);
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&part)?)?;
    let count = archive.len() as u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        let folder = if name.starts_with("nvvfx/libs/") {
            "libs"
        } else if name.contains("/licenses/") {
            "licenses"
        } else {
            continue;
        };
        let Some(file_name) = Path::new(&name).file_name() else { continue };
        let out = staging.join(folder);
        std::fs::create_dir_all(&out)?;
        std::io::copy(&mut entry, &mut std::fs::File::create(out.join(file_name))?)?;
        progress(i as u64 + 1, count, "Unpacking");
    }
    let _ = std::fs::remove_dir_all(&target);
    // A virus scanner can hold new files for a moment.
    let mut moved = std::fs::rename(&staging, &target);
    for _ in 0..20 {
        if moved.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
        let _ = std::fs::remove_dir_all(&target);
        moved = std::fs::rename(&staging, &target);
    }
    moved.context("could not move the unpacked files into place")?;
    let _ = std::fs::remove_file(&part);
    find().context("NVIDIA's files are incomplete after unpacking")
}

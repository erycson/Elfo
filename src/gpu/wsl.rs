//! NVIDIA's own Linux libraries, as a container has them under Docker on WSL2: `libdxcore.so`
//! of Microsoft, `libcuda`, NVML and `nvidia-smi` of the driver, all talking to `/dev/dxg`
//! (see [`super::dxg`]). They are read from this host, where the driver and WSL put them, and
//! mapped, so what the program does not touch costs nothing.

use std::path::{Path, PathBuf};

const LIB: &str = "/usr/lib/wsl/lib";
const DRIVERS: &str = "/usr/lib/wsl/drivers";

/// The files of `folder` that `wanted` picks, with their names.
fn files(folder: &Path, wanted: fn(&str) -> bool) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            (wanted(&name) && e.path().is_file()).then(|| (name, e.path()))
        })
        .collect()
}

fn linux(name: &str) -> bool {
    name.contains(".so") || name == "nvidia-smi"
}

/// What the Linux libraries read from the folder of their driver: anything that is not a Windows
/// binary, such as the kernels CUDA has ready (`nvcubins.bin`).
fn not_windows(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ![".dll", ".sys", ".exe"]
        .iter()
        .any(|end| name.ends_with(end))
}

fn put(path: &str, host: &Path) -> Result<(), String> {
    if crate::files::present(path) {
        return Ok(());
    }
    let data = crate::sandbox::map_file(host)?;
    crate::files::seed_mapped(path, 0o100555, 0, 0, data)
}

/// Gives the container the card through `/dev/dxg`. `false` if it cannot: a host without the
/// Linux libraries (no NVIDIA driver, or no WSL, which brings `libdxcore.so`), or an image
/// without glibc, which they need.
pub fn install() -> Result<bool, String> {
    let glibc = [
        "/usr/lib/x86_64-linux-gnu",
        "/lib64/ld-linux-x86-64.so.2",
        "/usr/lib64/ld-linux-x86-64.so.2",
    ];
    if !glibc.iter().any(|p| crate::files::present(p)) {
        return Ok(false);
    }
    let Some(windows) = std::env::var_os("SystemRoot").map(PathBuf::from) else {
        return Ok(false);
    };
    let lxss = windows.join("System32/lxss/lib");
    let wsl = std::env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("WSL/lib"));
    let mut libraries = files(&lxss, linux);
    libraries.extend(wsl.iter().flat_map(|f| files(f, linux)));
    let has = |name: &str| libraries.iter().any(|l| l.0 == name);
    if !has("libdxcore.so") || !has("libcuda.so.1") {
        return Ok(false);
    }
    super::seed_folders(&["/usr", "/usr/lib", "/usr/bin", "/usr/lib/wsl", LIB, DRIVERS])?;
    // Where the loader of the image looks without being told: it has no cache of these.
    let folder = ["/usr/lib/x86_64-linux-gnu", "/usr/lib64"]
        .into_iter()
        .find(|f| crate::files::present(f))
        .unwrap_or("/usr/lib");
    for (name, host) in &libraries {
        put(&format!("{LIB}/{name}"), host)?;
        let link = if name == "nvidia-smi" {
            format!("/usr/bin/{name}")
        } else {
            format!("{folder}/{name}")
        };
        if !crate::files::present(&link) {
            let target = format!("{LIB}/{name}");
            crate::files::seed(&link, 0o120777, 0, 0, &[], Some(&target))?;
        }
    }
    // The driver proper, in the folder of its package as Windows keeps it: `libdxcore.so` asks
    // the card where that is and looks for the same name under `DRIVERS`.
    let store = windows.join("System32/DriverStore/FileRepository");
    for package in std::fs::read_dir(store).into_iter().flatten().flatten() {
        let files = files(&package.path(), not_windows);
        let Ok(name) = package.file_name().into_string() else {
            continue;
        };
        if !files.iter().any(|f| f.0.starts_with("libcuda.so")) {
            continue;
        }
        let guest = format!("{DRIVERS}/{name}");
        super::seed_folders(&[&guest])?;
        for (file, host) in &files {
            put(&format!("{guest}/{file}"), host)?;
        }
    }
    crate::limits::put("dxg", "1");
    Ok(true)
}

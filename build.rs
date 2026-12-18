use std::{env, fs, path::PathBuf};

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let libs = manifest.join("libs");

    // mpv.lib (import kütüphanesi) libs/ klasöründe aranır
    println!("cargo:rustc-link-search=native={}", libs.display());
    println!("cargo:rerun-if-changed=libs");

    // libmpv-2.dll GitHub'ın 100 MB dosya sınırına takıldığı için repoda
    // zip olarak duruyor (libs/libmpv-2.zip). DLL yoksa derlemeden önce
    // Windows'un kendi PowerShell'iyle zipten çıkarılır.
    let dll = libs.join("libmpv-2.dll");
    let zip = libs.join("libmpv-2.zip");
    if !dll.exists() && zip.exists() {
        let q = |p: &PathBuf| p.display().to_string().replace('\'', "''");
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!(
                "Expand-Archive -Force -LiteralPath '{}' -DestinationPath '{}'",
                q(&zip),
                q(&libs)
            ))
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            println!("cargo:warning=libs/libmpv-2.zip acilamadi; libmpv-2.dll dosyasini elle libs klasorune cikarin");
        }
    }

    // libs/*.dll dosyalarını exe'nin yanına (target/debug veya target/release) kopyala
    if let Ok(out_dir) = env::var("OUT_DIR") {
        let target_dir = PathBuf::from(out_dir).ancestors().nth(3).map(|p| p.to_path_buf());
        if let (Some(target_dir), Ok(entries)) = (target_dir, fs::read_dir(&libs)) {
            for entry in entries.flatten() {
                let path = entry.path();
                let is_dll = path
                    .extension()
                    .map_or(false, |e| e.eq_ignore_ascii_case("dll"));
                if is_dll {
                    if let Some(name) = path.file_name() {
                        let _ = fs::copy(&path, target_dir.join(name));
                    }
                }
            }
        }
    }

    // Program simgesi ve açıklaması (Gezgin'de exe'nin simgesi, "Birlikte aç"
    // listesindeki ad). Windows SDK'nın kaynak derleyicisi (rc.exe)
    // bulunamazsa yalnızca uyarı basılır; program yine çalışır.
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let icon = manifest.join("assets").join("icon.ico");
        if icon.exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon(icon.to_string_lossy().as_ref());
            res.set("FileDescription", "Rusty Crab Media Player");
            res.set("ProductName", "Rusty Crab Media Player");
            res.set("OriginalFilename", "RustyCrab.exe");
            if let Err(e) = res.compile() {
                println!(
                    "cargo:warning=Program simgesi gömülemedi ({e}); program yine çalışır, sadece exe'nin dosya simgesi varsayılan kalır."
                );
            }
        }
    }
}

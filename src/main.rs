// Release modunda Windows'ta konsol penceresi açılmasın
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Exe adı RustyCrab (Cargo.toml [[bin]]); Rust'ın "crate adı snake_case
// olmalı" uyarısı gereksiz
#![allow(non_snake_case)]

use eframe::egui;
use libmpv2::Mpv;
use lofty::prelude::*;
use raw_window_handle::HasWindowHandle;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::HashMap,
    fs,
    iter::Peekable,
    path::PathBuf,
    str::Chars,
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MEDIA_EXTENSIONS: &[&str] = &[
    // ses
    "mp3", "flac", "wav", "ogg", "opus", "m4a", "aac", "wma", "ape",
    // video
    "mp4", "mkv", "avi", "mov", "webm", "wmv", "flv", "m4v", "ts", "mpg", "mpeg", "m2ts",
];

/// Özel ekran üstü kontrol paneli (mpv penceresindeki alt çubuk). Derlemeye gömülür.
const OSC_LUA: &str = include_str!("../assets/rmp_osc.lua");

// ------------------------------------------------------------------
// Sistem tepsisi (Windows araç çubuğunun sağındaki bildirim alanı)
// ------------------------------------------------------------------
//
// eframe/egui'nin kendi "pencereyi gizle" komutu (ViewportCommand::Visible)
// pencere gizliyken olay döngüsünü durdurduğu için geri gösterilemiyor
// (bilinen bir egui kısıtı). Bunun yerine pencerenin ham Windows tanıtıcısını
// (HWND) saklayıp doğrudan Win32 ShowWindow çağrısıyla gizleyip gösteriyoruz.

static MAIN_HWND: std::sync::OnceLock<isize> = std::sync::OnceLock::new();

fn main_hwnd() -> Option<windows::Win32::Foundation::HWND> {
    MAIN_HWND
        .get()
        .map(|&raw| windows::Win32::Foundation::HWND(raw as *mut core::ffi::c_void))
}

/// Basit bir günlük dosyası (%APPDATA%\rust-player\debug.log). Ekranda
/// hiçbir şey görünmese bile arka planda ne olduğunu görebilmek için;
/// başarısız olursa sessizce yok sayılır.
fn debug_log(msg: &str) {
    use std::io::Write;
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("debug.log"))
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

/// Kullanıcı liste penceresini bir kez kendisi açtıysa (tepsiden "Göster",
/// ya da mpv menüsünden "Altyazı Ayarları") true olur. Tek dosya modunda
/// açılışta pencereyi gizleme ve oynatma bitince otomatik çıkma bu durumda
/// iptal edilir.
static USER_WANTS_WINDOW: AtomicBool = AtomicBool::new(false);
/// Arka plan iş parçacığına "pencereyi göster" isteği (kilit tutulurken
/// pencere API'si çağırmamak için bayrakla iletilir).
static SHOW_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Tepsiden "Çıkış" seçildi: arka plan iş parçacığı konumu kaydedip çıkar.
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Ayarlar penceresi açık: açılışta gizleme ve otomatik çıkış bekler.
static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);
/// Arka plan iş parçacığı, kilit dışındayken pencereyi öne alsın.
static FOCUS_REQUESTED: AtomicBool = AtomicBool::new(false);

// ------------------------------------------------------------------
// Arayüz dili (Türkçe / İngilizce)
// ------------------------------------------------------------------

/// false = Türkçe (varsayılan), true = İngilizce. Ayarlar → Genel → Dil.
static LANG_EN: AtomicBool = AtomicBool::new(false);

fn is_en() -> bool {
    LANG_EN.load(AtomicOrdering::Relaxed)
}

/// Türkçe ve İngilizce metinden geçerli dile uygun olanı döndürür.
fn txt(tr: &'static str, en: &'static str) -> &'static str {
    if is_en() {
        en
    } else {
        tr
    }
}

/// `format!` in iki dilli hali: txtf!("Türkçe {x}", "English {x}", ...)
macro_rules! txtf {
    ($tr:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if is_en() {
            format!($en $(, $arg)*)
        } else {
            format!($tr $(, $arg)*)
        }
    };
}

thread_local! {
    /// Tepsi menüsü öğeleri; dil değişince yazıları güncellemek için tutulur
    /// (muda öğeleri yalnızca oluşturuldukları iş parçacığında kullanılabilir).
    static TRAY_ITEMS: std::cell::RefCell<Option<(tray_icon::menu::MenuItem, tray_icon::menu::MenuItem)>> =
        std::cell::RefCell::new(None);
}

fn update_tray_texts() {
    TRAY_ITEMS.with(|t| {
        if let Some((show, quit)) = &*t.borrow() {
            show.set_text(txt("Göster", "Show"));
            quit.set_text(txt("Çıkış", "Quit"));
        }
    });
}

/// Dili uygular: bayrağı ayarlar, mpv'deki Lua panelinin okuması için
/// lang.txt'yi yazar ve tepsi menüsünü günceller.
fn apply_ui_language(code: &str) {
    let en = code == "en";
    LANG_EN.store(en, AtomicOrdering::Relaxed);
    let _ = fs::create_dir_all(data_dir());
    let _ = fs::write(data_dir().join("lang.txt"), if en { "en" } else { "tr" });
    update_tray_texts();
}

/// Pencereyi gizler; yalnızca sistem tepsisindeki simge görünür kalır.
/// ShowWindowAsync kullanılıyor: başka bir iş parçacığından çağrıldığında
/// arayüz iş parçacığını beklemez (kilitlenme riski yok).
fn hide_to_tray() {
    let hwnd = main_hwnd();
    debug_log(&format!("hide_to_tray() çağrıldı, hwnd={:?}", hwnd.map(|h| h.0)));
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
            );
        }
    }
}

/// Sistem tepsisinden pencereyi geri getirir ve öne alır.
fn show_from_tray() {
    USER_WANTS_WINDOW.store(true, AtomicOrdering::SeqCst);
    let hwnd = main_hwnd();
    debug_log(&format!("show_from_tray() çağrıldı, hwnd={:?}", hwnd.map(|h| h.0)));
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
            );
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
        }
    }
}

/// Uygulama durumunu kilitliyken pencereyi göstermek yerine istek bırakır;
/// arka plan iş parçacığı kilidi bıraktıktan sonra gösterir.
fn request_show_window() {
    USER_WANTS_WINDOW.store(true, AtomicOrdering::SeqCst);
    SHOW_REQUESTED.store(true, AtomicOrdering::SeqCst);
}

/// (sol, üst, sağ, alt) — fiziksel piksel
type WinRect = (i32, i32, i32, i32);

fn window_rect(hwnd: windows::Win32::Foundation::HWND) -> Option<WinRect> {
    let mut r = windows::Win32::Foundation::RECT::default();
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r).ok()?;
    }
    Some((r.left, r.top, r.right, r.bottom))
}

/// EnumWindows geri çağrısı: sürecimize ait, görünür, liste penceresi
/// olmayan üst düzey pencereler (pratikte mpv'nin oynatma penceresi).
unsafe extern "system" fn collect_own_windows(
    hwnd: windows::Win32::Foundation::HWND,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::BOOL {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindowVisible};
    let out = &mut *(lparam.0 as *mut Vec<isize>);
    let raw = hwnd.0 as isize;
    let is_main = MAIN_HWND.get().map_or(false, |&m| m == raw);
    if !is_main && IsWindowVisible(hwnd).as_bool() {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
        if pid == std::process::id() {
            out.push(raw);
        }
    }
    windows::Win32::Foundation::BOOL(1)
}

/// mpv'nin oynatma penceresi: sürecimizdeki en büyük görünür diğer pencere.
fn find_player_window() -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    let mut found: Vec<isize> = Vec::new();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(
            Some(collect_own_windows),
            LPARAM(&mut found as *mut Vec<isize> as isize),
        );
    }
    found
        .into_iter()
        .map(|raw| HWND(raw as *mut core::ffi::c_void))
        .filter_map(|h| window_rect(h).map(|r| (h, (r.2 - r.0) as i64 * (r.3 - r.1) as i64)))
        .max_by_key(|(_, area)| *area)
        .map(|(h, _)| h)
}

/// Ayarlar penceresinin boyutu (mantıksal nokta; DPI'a göre ölçeklenir)
const DIALOG_SIZE: (f32, f32) = (660.0, 560.0);

/// Liste penceresini ayar penceresi boyutuna getirip oynatma penceresinin
/// ortasına, en üste yerleştirir ve gösterir. Async bayrakla: başka iş
/// parçacığından çağrılınca arayüz iş parçacığını beklemez.
fn place_dialog_over_player() {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SetWindowPos, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN,
        SWP_ASYNCWINDOWPOS, SWP_SHOWWINDOW,
    };
    let Some(main) = main_hwnd() else {
        return;
    };
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(main) };
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let w = (DIALOG_SIZE.0 * scale) as i32;
    let h = (DIALOG_SIZE.1 * scale) as i32;
    let (x, y) = match find_player_window().and_then(window_rect) {
        Some((l, t, r, b)) => (l + (r - l - w) / 2, t + (b - t - h) / 2),
        None => unsafe {
            (
                (GetSystemMetrics(SM_CXSCREEN) - w) / 2,
                (GetSystemMetrics(SM_CYSCREEN) - h) / 2,
            )
        },
    };
    debug_log(&format!("ayarlar penceresi: {w}x{h} @ {x},{y}"));
    unsafe {
        let _ = SetWindowPos(
            main,
            HWND_TOPMOST,
            x.max(0),
            y.max(0),
            w,
            h,
            SWP_ASYNCWINDOWPOS | SWP_SHOWWINDOW,
        );
    }
    FOCUS_REQUESTED.store(true, AtomicOrdering::SeqCst);
}

/// Ayar penceresi kapanınca liste penceresini eski yerine/boyutuna döndürür;
/// liste önceden gizliyse önce gizler (liste bir an bile görünmesin diye).
fn restore_main_window(rect: Option<WinRect>, keep_visible: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_NOTOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    };
    let Some(main) = main_hwnd() else {
        return;
    };
    if !keep_visible {
        hide_to_tray();
    }
    unsafe {
        let _ = match rect {
            Some((l, t, r, b)) => SetWindowPos(
                main,
                HWND_NOTOPMOST,
                l,
                t,
                r - l,
                b - t,
                SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE,
            ),
            None => SetWindowPos(
                main,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            ),
        };
    }
}

fn main_window_visible() -> bool {
    match main_hwnd() {
        Some(hwnd) => unsafe {
            windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool()
        },
        None => false,
    }
}

/// Yenge programın kendi simgesi (assets/icon.png). Derlemeye gömülür.
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// Gömülü ikonu istenen piksel boyutuna küçültüp ham RGBA baytlarına çevirir.
fn load_app_icon_rgba(size: u32) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?;
    let img = img.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
    let rgba = img.into_rgba8();
    let (w, h) = rgba.dimensions();
    Some((rgba.into_raw(), w, h))
}

/// Resim yüklenemezse (beklenmez ama olursa) kullanılacak sade yedek ikon.
fn build_fallback_circle_icon() -> tray_icon::Icon {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    let center = (SIZE as f32 - 1.0) / 2.0;
    let radius = SIZE as f32 / 2.0 - 1.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let i = ((y * SIZE + x) * 4) as usize;
            if dx * dx + dy * dy <= radius * radius {
                // mavimsi mor daire (uygulamanın vurgu rengiyle uyumlu)
                rgba[i] = 0x6a;
                rgba[i + 1] = 0x5a;
                rgba[i + 2] = 0xe0;
                rgba[i + 3] = 0xff;
            }
        }
    }
    tray_icon::Icon::from_rgba(rgba, SIZE, SIZE).expect("tepsi ikonu oluşturulamadı")
}

/// Sistem tepsisinde gösterilecek ikon: yengeç resmi, olmazsa sade daire.
fn build_tray_icon() -> tray_icon::Icon {
    if let Some((rgba, w, h)) = load_app_icon_rgba(32) {
        if let Ok(icon) = tray_icon::Icon::from_rgba(rgba, w, h) {
            return icon;
        }
    }
    build_fallback_circle_icon()
}

/// Sistem tepsisi simgesini kurar; tıklama ve menü olaylarını bağlar.
/// `_tray` çağıranın elinde tutulmalı (bırakılırsa simge kaybolur), bu yüzden
/// kasıtlı olarak `mem::forget` ile süresiz yaşatıyoruz.
fn setup_tray_icon() {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let menu = Menu::new();
    let show_item = MenuItem::new(txt("Göster", "Show"), true, None);
    let quit_item = MenuItem::new(txt("Çıkış", "Quit"), true, None);
    let show_id = show_item.id().clone();
    let quit_id = quit_item.id().clone();
    let _ = menu.append(&show_item);
    let _ = menu.append(&quit_item);
    TRAY_ITEMS.with(|t| *t.borrow_mut() = Some((show_item.clone(), quit_item.clone())));

    let tray = TrayIconBuilder::new()
        .with_icon(build_tray_icon())
        .with_menu(Box::new(menu))
        .with_tooltip("Rusty Crab Media Player")
        .build();

    match tray {
        Ok(tray) => std::mem::forget(tray),
        Err(e) => eprintln!("Sistem tepsisi simgesi oluşturulamadı: {e:?}"),
    }

    TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            show_from_tray();
        }
    }));

    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if event.id == show_id {
            show_from_tray();
        } else if event.id == quit_id {
            QUIT_REQUESTED.store(true, AtomicOrdering::SeqCst);
        }
    }));
}

// ------------------------------------------------------------------
// "Birlikte aç" menüsüne kaydolma
// ------------------------------------------------------------------
//
// Sadece diske çıkmak (build) programı Windows'a tanıtmaz; bir dosyaya sağ
// tıklandığında "Birlikte aç" listesinde çıkması için Windows'a "bu program
// şu uzantıları açabilir" denmesi gerekir. Bunu, yönetici hakkı istemeyen
// kullanıcıya özel (HKEY_CURRENT_USER) kayıt defteri anahtarlarıyla, program
// her açıldığında sessizce yapıyoruz. Bir kayıt defteri değişikliği
// başarısız olursa (örn. kısıtlı bir ortamda) sadece atlanır, program yine
// normal çalışır.
/// Dosya simgesi olarak kullanılan çok boyutlu .ico (assets/icon.ico).
const APP_ICON_ICO: &[u8] = include_bytes!("../assets/icon.ico");

/// Dosya simgesini exe'den bağımsız, sabit bir yere koyar ve yolunu döndürür.
/// Exe'nin kendisini göstermiyoruz: `cargo build` exe'yi yeniden yazarken
/// Explorer simgeyi okuyamayınca genel video simgesini önbelleğe alıyordu.
fn install_file_icon() -> Option<String> {
    let path = data_dir().join("file_icon.ico");
    let up_to_date = fs::read(&path).map(|b| b == APP_ICON_ICO).unwrap_or(false);
    if !up_to_date {
        fs::create_dir_all(data_dir()).ok()?;
        fs::write(&path, APP_ICON_ICO).ok()?;
    }
    Some(path.to_string_lossy().to_string())
}

/// Kayıt defteri değerini yalnızca farklıysa yazar; değiştiyse true döner.
fn reg_set_if_changed(key: &winreg::RegKey, name: &str, value: &str) -> bool {
    let current: Option<String> = key.get_value(name).ok();
    if current.as_deref() == Some(value) {
        return false;
    }
    key.set_value(name, &value.to_string()).is_ok()
}

fn register_open_with() {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let mut changed = false;

    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let exe_path_str = exe_path.to_string_lossy().to_string();
    let exe_name = exe_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "RustyCrab.exe".to_string());

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok((classes, _)) = hkcu.create_subkey("Software\\Classes") else {
        return;
    };

    // Applications\<exe>\shell\open\command: Windows'a programı nasıl
    // çalıştıracağını (dosya yolu argüman olarak) ve görünür adını söyler.
    if let Ok((app_key, _)) = classes.create_subkey(format!("Applications\\{exe_name}")) {
        changed |= reg_set_if_changed(&app_key, "FriendlyAppName", "Rusty Crab Media Player");
        if let Ok((shell, _)) = app_key.create_subkey("shell\\open\\command") {
            changed |= reg_set_if_changed(&shell, "", &format!("\"{exe_path_str}\" \"%1\""));
        }
        // Bu programla açılan dosyaların Explorer'daki simgesi (yengeç)
        if let Some(icon) = install_file_icon() {
            if let Ok((icon_key, _)) = app_key.create_subkey("DefaultIcon") {
                changed |= reg_set_if_changed(&icon_key, "", &format!("\"{icon}\",0"));
            }
        }
    }

    // Her uzantı için kendi dosya türü kaydı (ProgID, örn. "RustyCrab.mp4"):
    // simgesi yengeç, açma komutu bu exe. Windows bir uzantının varsayılan
    // uygulaması seçilince simgeyi bu kayıttan okur (VLC'nin "VLC.mp4"ü gibi).
    // Ayrıca uzantının OpenWithProgids ve OpenWithList listelerine eklenir;
    // böylece sağ tık -> "Birlikte aç" altında doğrudan görünür.
    let icon_path = install_file_icon();
    for ext in MEDIA_EXTENSIONS {
        let prog_id = format!("RustyCrab.{ext}");
        if let Ok((pk, _)) = classes.create_subkey(&prog_id) {
            changed |= reg_set_if_changed(&pk, "", &txtf!("{} dosyası", "{} file", ext.to_uppercase()));
            if let Some(icon) = &icon_path {
                if let Ok((ik, _)) = pk.create_subkey("DefaultIcon") {
                    changed |= reg_set_if_changed(&ik, "", &format!("\"{icon}\",0"));
                }
            }
            if let Ok((ck, _)) = pk.create_subkey("shell\\open\\command") {
                changed |= reg_set_if_changed(&ck, "", &format!("\"{exe_path_str}\" \"%1\""));
            }
        }
        if let Ok((ow, _)) = classes.create_subkey(format!(".{ext}\\OpenWithProgids")) {
            if ow.get_raw_value(&prog_id).is_err() {
                changed |= ow.set_value(&prog_id, &String::new()).is_ok();
            }
        }
        let _ = classes.create_subkey(format!(".{ext}\\OpenWithList\\{exe_name}"));
    }

    // Ayarlar → Varsayılan uygulamalar listesinde görünmek için uygulama
    // yetenekleri (Capabilities) ve RegisteredApplications kaydı. Kurulumdaki
    // "Varsayılan oynatıcı yap" kutusu Windows'un bu uygulamaya ait sayfasını açar.
    if let Ok((caps, _)) = hkcu.create_subkey(APP_CAPS_KEY) {
        changed |= reg_set_if_changed(&caps, "ApplicationName", APP_REG_NAME);
        changed |= reg_set_if_changed(
            &caps,
            "ApplicationDescription",
            txt("Video ve müzik oynatıcı", "Video and music player"),
        );
        changed |= reg_set_if_changed(&caps, "ApplicationIcon", &format!("\"{exe_path_str}\",0"));
        if let Ok((fa, _)) = caps.create_subkey("FileAssociations") {
            for ext in MEDIA_EXTENSIONS {
                changed |= reg_set_if_changed(&fa, &format!(".{ext}"), &format!("RustyCrab.{ext}"));
            }
        }
    }
    if let Ok((ra, _)) = hkcu.create_subkey("Software\\RegisteredApplications") {
        changed |= reg_set_if_changed(&ra, APP_REG_NAME, APP_CAPS_KEY);
    }

    // Exe'nin eski adı (rust-mpv-player.exe) "Birlikte aç"ta ikinci bir
    // girdi olarak kalmasın
    const OLD_EXE: &str = "rust-mpv-player.exe";
    if !exe_name.eq_ignore_ascii_case(OLD_EXE) {
        if classes.delete_subkey_all(format!("Applications\\{OLD_EXE}")).is_ok() {
            changed = true;
            debug_log("eski exe adının kaydı silindi");
        }
        for ext in MEDIA_EXTENSIONS {
            let _ = classes.delete_subkey(format!(".{ext}\\OpenWithList\\{OLD_EXE}"));
        }
    }

    // Kayıt değiştiyse Explorer'a haber ver: simgeleri yeniden okusun.
    // (Her açılışta değil, sadece bir şey değiştiğinde; yoksa masaüstü kırpışır.)
    if changed {
        debug_log("dosya ilişkisi güncellendi, Explorer simgeleri yenileniyor");
        unsafe {
            windows::Win32::UI::Shell::SHChangeNotify(
                windows::Win32::UI::Shell::SHCNE_ASSOCCHANGED,
                windows::Win32::UI::Shell::SHCNF_IDLIST,
                None,
                None,
            );
        }
    }
}

/// Ayarlar → Hakkında sekmesindeki proje bağlantısı
const ABOUT_REPO_URL: &str = "https://github.com/berkay-yuksel/rusty-crab-media-player";

/// Varsayılan uygulamalar listesindeki adı ve yetenek kaydının yeri (HKCU altında)
const APP_REG_NAME: &str = "Rusty Crab Media Player";
const APP_CAPS_KEY: &str = "Software\\RustyCrab\\Capabilities";

/// Kaldırıcının çağırdığı temizlik (`RustyCrab.exe --unregister`):
/// register_open_with'in HKCU'ya yazdığı her şeyi geri alır.
fn unregister_open_with() {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_ALL_ACCESS};
    use winreg::RegKey;

    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "RustyCrab.exe".to_string());
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(classes) = hkcu.open_subkey_with_flags("Software\\Classes", KEY_ALL_ACCESS) else {
        return;
    };
    let _ = classes.delete_subkey_all(format!("Applications\\{exe_name}"));
    for ext in MEDIA_EXTENSIONS {
        let prog_id = format!("RustyCrab.{ext}");
        let _ = classes.delete_subkey_all(&prog_id);
        if let Ok(ow) =
            classes.open_subkey_with_flags(format!(".{ext}\\OpenWithProgids"), KEY_ALL_ACCESS)
        {
            let _ = ow.delete_value(&prog_id);
        }
        let _ = classes.delete_subkey_all(format!(".{ext}\\OpenWithList\\{exe_name}"));
    }
    let _ = hkcu.delete_subkey_all("Software\\RustyCrab");
    if let Ok(ra) = hkcu.open_subkey_with_flags("Software\\RegisteredApplications", KEY_ALL_ACCESS) {
        let _ = ra.delete_value(APP_REG_NAME);
    }
    let _ = fs::remove_file(data_dir().join("file_icon.ico"));
    unsafe {
        windows::Win32::UI::Shell::SHChangeNotify(
            windows::Win32::UI::Shell::SHCNE_ASSOCCHANGED,
            windows::Win32::UI::Shell::SHCNF_IDLIST,
            None,
            None,
        );
    }
}

/// Kurulumda seçilen dil: kurulum programı "install_lang.txt" bırakır
/// ("tr" / "en"). Bir kez okunup ayarlara yazılır ve dosya silinir.
fn take_installer_language() {
    let path = data_dir().join("install_lang.txt");
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    let code = raw.trim().trim_start_matches('\u{feff}').to_lowercase();
    if code == "tr" || code == "en" {
        let mut settings = Settings::load();
        settings.language = code;
        settings.save();
    }
    let _ = fs::remove_file(&path);
}

fn data_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("rust-player")
}

// ------------------------------------------------------------------
// Tek örnek (single instance) + gelen kutusu
// ------------------------------------------------------------------
//
// Explorer'da birden çok video seçip Enter'a basınca Windows programı her
// dosya için ayrı ayrı başlatır. İlk açılan süreç "ana örnek" olur: kilit
// dosyasını paylaşımsız açar ve kapanana kadar tutar. Sonradan açılanlar
// kilidi alamayınca dosya yollarını gelen kutusu klasörüne yazıp kapanır;
// ana örnek bunları listeye ekler.

/// Gelen kutusu dosyaları bu süreden eskiyse (çökmüş bir oturumdan kalma)
/// oynatılmaz, silinir.
const INBOX_STALE: Duration = Duration::from_secs(15);

fn instance_lock_path() -> PathBuf {
    data_dir().join("instance.lock")
}

fn inbox_dir() -> PathBuf {
    data_dir().join("inbox")
}

/// Kilidi almayı dener. true: bu süreç ana örnek (ya da kilit hiç
/// açılamadı, o zaman bağımsız çalışırız). false: başka bir örnek açık.
fn try_become_primary() -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    let _ = fs::create_dir_all(data_dir());
    match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(0)
        .open(instance_lock_path())
    {
        Ok(f) => {
            // Süreç kapanana kadar açık kalsın; Windows kapanışta kendisi bırakır
            std::mem::forget(f);
            true
        }
        // 32: ERROR_SHARING_VIOLATION, 33: ERROR_LOCK_VIOLATION -> başka örnek açık
        Err(e) if matches!(e.raw_os_error(), Some(32) | Some(33)) => false,
        Err(e) => {
            debug_log(&format!("kilit dosyası açılamadı ({e}), bağımsız çalışılıyor"));
            true
        }
    }
}

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|d| d.join(&p)).unwrap_or(p)
    }
}

/// Ana örneğe dosya yollarını gönderir. Boş liste "pencereyi göster" demek.
/// Yazılan gelen kutusu dosyasının yolunu döndürür.
fn send_to_primary(paths: &[PathBuf]) -> Option<PathBuf> {
    let dir = inbox_dir();
    fs::create_dir_all(&dir).ok()?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!("{nanos:024}_{}", std::process::id());
    let tmp = dir.join(format!("{name}.tmp"));
    let fin = dir.join(format!("{name}.txt"));
    let body: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
    fs::write(&tmp, body.join("\n")).ok()?;
    fs::rename(&tmp, &fin).ok()?;
    Some(fin)
}

/// Gelen kutusunu boşaltır: (dosya yolları, pencereyi göster isteği var mı).
fn drain_inbox() -> (Vec<PathBuf>, bool) {
    let mut paths = Vec::new();
    let mut show = false;
    let Ok(rd) = fs::read_dir(inbox_dir()) else {
        return (paths, show);
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map_or(false, |e| e == "txt"))
        .collect();
    files.sort(); // ad zaman damgasıyla başlıyor: geliş sırası
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for f in files {
        let content = fs::read_to_string(&f).unwrap_or_default();
        let _ = fs::remove_file(&f);
        let stamp: u128 = f
            .file_stem()
            .and_then(|n| n.to_str())
            .and_then(|n| n.split('_').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        if now.saturating_sub(stamp) > INBOX_STALE.as_nanos() {
            debug_log(&format!("eski gelen kutusu dosyası atlandı: {}", f.display()));
            continue;
        }
        let lines: Vec<&str> = content.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if lines.is_empty() {
            show = true;
        }
        paths.extend(lines.into_iter().map(PathBuf::from));
    }
    (paths, show)
}

/// Başka bir örnek açıksa dosyaları ona teslim eder ve true döner (bu süreç
/// kapanmalı). Ana örnek bizsek ya da teslim edilemediyse false döner.
fn hand_off_to_running_instance(args: &[PathBuf]) -> bool {
    if try_become_primary() {
        return false;
    }
    let Some(sent) = send_to_primary(args) else {
        debug_log("gelen kutusuna yazılamadı, bağımsız açılıyor");
        return false;
    };
    debug_log(&format!("dosyalar açık olan örneğe gönderildi: {}", sent.display()));
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        if !sent.exists() {
            return true; // ana örnek aldı
        }
        // Ana örnek tam o sırada kapanıyor olabilir: kilit boşaldıysa biz devralırız
        if try_become_primary() {
            let _ = fs::remove_file(&sent);
            debug_log("ana örnek kapanmış, bu süreç devraldı");
            return false;
        }
        if start.elapsed() > Duration::from_secs(5) {
            return true; // ana örnek açık ama meşgul; dosyayı sonra alacak
        }
    }
}

/// Ana örnek, dosyayla açıldıysa toplu seçimin diğer dosyalarının gelmesini
/// bekler: 0,5 sn boyunca yeni dosya gelmeyene kadar (en fazla 3 sn).
fn collect_startup_batch(mut args: Vec<PathBuf>) -> Vec<PathBuf> {
    let (early, _) = drain_inbox();
    args.extend(early);
    if args.is_empty() {
        return args;
    }
    let start = Instant::now();
    let mut last_new = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let (more, _) = drain_inbox();
        if !more.is_empty() {
            args.extend(more);
            last_new = Instant::now();
        }
        if last_new.elapsed() >= Duration::from_millis(500)
            || start.elapsed() >= Duration::from_secs(3)
        {
            break;
        }
    }
    args
}

/// Lua betiğini veri klasörüne yazar ve yolunu döndürür.
fn install_osc_script() -> Option<String> {
    let dir = data_dir();
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join("rmp_osc.lua");
    fs::write(&path, OSC_LUA).ok()?;
    Some(path.to_string_lossy().to_string())
}

// --- "Kaldığım yerden devam et" ayarları ---
/// Bu süreden (sn) kısa dosyalar için konum hatırlanmaz (şarkılar hep baştan başlasın diye).
/// 0.0 yaparsanız TÜM dosyalar için konum hatırlanır.
const MIN_RESUME_DURATION: f64 = 300.0;
/// İlk bu kadar saniye içindeyse konum kaydedilmez.
const RESUME_HEAD: f64 = 5.0;
/// Bitmesine bu kadar saniye kaldıysa "izlendi" sayılır, konum silinir.
const RESUME_TAIL: f64 = 10.0;
/// Devam ederken kaç saniye geriden başlansın.
const RESUME_REWIND: f64 = 3.0;
/// Çalarken konumun diske yazılma aralığı.
const SAVE_INTERVAL: Duration = Duration::from_secs(5);

/// loadfile sonrası eski dosyanın verisini yanlışlıkla okumamak için bekleme.
const LOAD_GRACE: Duration = Duration::from_millis(250);

// ------------------------------------------------------------------
// Kalıcı ayarlar (%APPDATA%\rust-player\state.json)
// ------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    resume_enabled: bool,
    repeat_all: bool,
    volume: f64,
    /// dosya yolu -> kaldığı saniye
    positions: HashMap<String, f64>,
    /// Son oturumun listesi (yalnızca devam etme açıkken güncellenir)
    playlist: Vec<String>,
    last_index: Option<usize>,

    /// Kısayol tuşu ata­maları: eylem kimliği -> mpv tuş adı (örn. "seek_fwd" -> "RIGHT").
    /// Burada olmayan eylemler DEFAULT_KEYMAP'teki varsayılanı kullanır.
    keymap: HashMap<String, String>,

    /// Altyazı görünümü
    sub_scale: f64,
    sub_bg_enabled: bool,
    sub_bg_opacity: f64,
    sub_color: [u8; 3],

    /// OpenSubtitles.com API anahtarı (opensubtitles.com/consumers)
    os_api_key: String,
    /// Çevrimiçi altyazı aramasında seçili diller (OpenSubtitles kodları)
    sub_langs: Vec<String>,

    /// Arayüz dili: "tr" ya da "en"
    language: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            resume_enabled: true,
            repeat_all: false,
            volume: 80.0,
            positions: HashMap::new(),
            playlist: Vec::new(),
            last_index: None,
            keymap: HashMap::new(),
            sub_scale: 1.0,
            sub_bg_enabled: false,
            sub_bg_opacity: 0.6,
            sub_color: [255, 255, 255],
            os_api_key: String::new(),
            sub_langs: vec!["tr".to_string(), "en".to_string()],
            language: "tr".to_string(),
        }
    }
}

impl Settings {
    fn file() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("rust-player").join("state.json"))
    }

    fn load() -> Self {
        Self::file()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = Self::file() else { return };
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }
}

// ------------------------------------------------------------------
// Parça
// ------------------------------------------------------------------

struct Track {
    path: PathBuf,
    title: String,
    duration: Option<f64>,
}

impl Track {
    fn from_path(path: PathBuf) -> Self {
        let mut title = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| txt("Bilinmeyen", "Unknown").into());
        let mut duration = None;

        // Ses dosyalarında etiket/süre okunur; video ise sessizce atlanır
        if let Ok(tagged) = lofty::read_from_path(&path) {
            let d = tagged.properties().duration();
            if !d.is_zero() {
                duration = Some(d.as_secs_f64());
            }
            if let Some(tag) = tagged.primary_tag() {
                if let Some(t) = tag.title() {
                    title = match tag.artist() {
                        Some(a) => format!("{} - {}", a, t),
                        None => t.to_string(),
                    };
                }
            }
        }

        Track { path, title, duration }
    }

    fn key(&self) -> String {
        self.path.to_string_lossy().to_string()
    }

    fn name(&self) -> String {
        file_name_of(&self.path)
    }
}

fn is_media(path: &PathBuf) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| MEDIA_EXTENSIONS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

fn file_name_of(p: &PathBuf) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn take_number(it: &mut Peekable<Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(&c) = it.peek() {
        if c.is_ascii_digit() {
            s.push(c);
            it.next();
        } else {
            break;
        }
    }
    s
}

/// "Doğal" sıralama: 1, 2, 10 (10, 1, 2 değil). Büyük/küçük harf farkı yok sayılır.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x.is_ascii_digit() && y.is_ascii_digit() {
                    let na = take_number(&mut ai);
                    let nb = take_number(&mut bi);
                    let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                    let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let lx = x.to_lowercase().next().unwrap_or(x);
                    let ly = y.to_lowercase().next().unwrap_or(y);
                    if lx != ly {
                        return lx.cmp(&ly);
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}

/// Klasörleri içindeki dosyalara açar (alt klasörlere inmez).
fn expand_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            let mut files: Vec<PathBuf> = fs::read_dir(&p)
                .map(|rd| {
                    rd.filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|f| f.is_file())
                        .collect()
                })
                .unwrap_or_default();
            files.sort_by(|a, b| natural_cmp(&file_name_of(a), &file_name_of(b)));
            out.extend(files);
        } else {
            out.push(p);
        }
    }
    out
}

fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{}:{:02}:{:02}", h, m, s)
    } else {
        format!("{}:{:02}", m, s)
    }
}

/// Kısayol yeniden atarken yakalanan bir egui tuşunu mpv'nin anladığı tuş
/// adına çevirir (ok tuşları, F tuşları, boşluk vb. gibi "özel" tuşlar için;
/// harf/rakam/sembol tuşları egui::Event::Text ile ayrıca yakalanıyor).
fn egui_key_to_mpv_name(key: egui::Key) -> Option<&'static str> {
    use egui::Key;
    Some(match key {
        Key::ArrowUp => "UP",
        Key::ArrowDown => "DOWN",
        Key::ArrowLeft => "LEFT",
        Key::ArrowRight => "RIGHT",
        Key::Space => "SPACE",
        Key::Enter => "ENTER",
        Key::Tab => "TAB",
        Key::Backspace => "BS",
        Key::Home => "HOME",
        Key::End => "END",
        Key::PageUp => "PGUP",
        Key::PageDown => "PGDWN",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        _ => return None,
    })
}

// ------------------------------------------------------------------
// Görünüm: Rust'ın turuncusu (#CE422B) vurgu rengi olarak kullanılır
// ------------------------------------------------------------------

const RUST_ORANGE: egui::Color32 = egui::Color32::from_rgb(0xCE, 0x42, 0x2B);
const RUST_ORANGE_DARK: egui::Color32 = egui::Color32::from_rgb(0x9E, 0x30, 0x1E);

fn rust_theme() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.selection.bg_fill = RUST_ORANGE;
    v.selection.stroke.color = egui::Color32::WHITE;
    v.hyperlink_color = RUST_ORANGE;
    v.warn_fg_color = RUST_ORANGE;
    v.widgets.hovered.bg_stroke.color = RUST_ORANGE;
    v.widgets.hovered.fg_stroke.color = RUST_ORANGE;
    v.widgets.active.bg_fill = RUST_ORANGE_DARK;
    v.widgets.active.bg_stroke.color = RUST_ORANGE;
    v.widgets.active.fg_stroke.color = egui::Color32::WHITE;
    v
}

// ------------------------------------------------------------------
// mpv
// ------------------------------------------------------------------

fn init_mpv(volume: f64) -> Result<Mpv, libmpv2::Error> {
    let log_path = data_dir().join("mpv.log").to_string_lossy().to_string();
    let _ = fs::create_dir_all(data_dir());

    let mpv = Mpv::with_initializer(|init| {
        // mpv'nin kendi penceresi. Yerleşik ekran üstü panel (osc) kapalı;
        // yerine aşağıda yüklenen özel panel (assets/rmp_osc.lua) çalışır.
        init.set_option("osc", false)?;
        init.set_option("log-file", log_path.as_str())?;
        init.set_option("msg-level", "all=warn")?;
        init.set_option("input-default-bindings", true)?;
        init.set_option("input-vo-keyboard", true)?;
        init.set_option("input-media-keys", true)?;
        // Bitişte dur; sıradaki parçaya geçişi biz yönetiyoruz
        init.set_option("keep-open", "yes")?;
        // Ses dosyalarında kapak resmi penceresi açılmasın
        init.set_option("audio-display", "no")?;
        init.set_option("hwdec", "auto-safe")?;
        init.set_option("volume", volume)?;
        init.set_option("title", "${media-title}")?;
        Ok(())
    })?;

    // libmpv'de q / pencereyi kapatma çekirdeği tamamen kapatır.
    // Bunun yerine sadece oynatmayı durdursun (pencere kapanır, uygulama açık kalır).
    for key in ["q", "Q", "CLOSE_WIN", "Ctrl+c"] {
        let _ = mpv.command("keybind", &[key, "stop"]);
    }

    // Özel ekran üstü kontrol paneli ve klavye kısayolları (Lua)
    if let Some(script) = install_osc_script() {
        let _ = mpv.command("load-script", &[script.as_str()]);
    }
    Ok(mpv)
}

/// mpv'nin anlık durumu
struct Snap {
    time_pos: Option<f64>,
    duration: Option<f64>,
    eof: bool,
    idle: bool,
    paused: bool,
    volume: Option<f64>,
}

impl Snap {
    fn read(m: &Mpv) -> Snap {
        Snap {
            time_pos: m.get_property::<f64>("time-pos").ok(),
            duration: m.get_property::<f64>("duration").ok(),
            eof: m.get_property::<bool>("eof-reached").unwrap_or(false),
            idle: m.get_property::<bool>("idle-active").unwrap_or(false),
            paused: m.get_property::<bool>("pause").unwrap_or(false),
            volume: m.get_property::<f64>("volume").ok(),
        }
    }
}

// ------------------------------------------------------------------
// Çevrimiçi altyazı (OpenSubtitles.com REST API)
// ------------------------------------------------------------------
//
// Arama iki yoldan yapılır ve sonuçlar birleştirilir:
//  1) Dosya parmak izi (OpenSubtitles "moviehash"): aynı sürüme yüklenmiş,
//     senkronu tutan altyazıyı doğrudan bulur. BS.Player'ın yöntemi bu.
//  2) Dosya adından tahmin edilen film/dizi adı (+ yıl ya da sezon/bölüm).
// Arama sınırsız; indirme anonim kullanımda IP başına günde 5 ile sınırlı.

const OS_API: &str = "https://api.opensubtitles.com/api/v1";

/// Yerleşik OpenSubtitles API anahtarı. Seçenekler → Altyazı → Gelişmiş
/// bölümüne başka bir anahtar girilirse o kullanılır.
const DEFAULT_OS_API_KEY: &str = "mvajlcuEULPzV4f42ebU6jFkWkAYAAn6";

/// (OpenSubtitles dil kodu, Türkçe adı, İngilizce adı) — arama penceresindeki seçenekler
const SUB_LANGUAGES: &[(&str, &str, &str)] = &[
    ("tr", "Türkçe", "Turkish"),
    ("en", "İngilizce", "English"),
    ("de", "Almanca", "German"),
    ("fr", "Fransızca", "French"),
    ("es", "İspanyolca", "Spanish"),
    ("it", "İtalyanca", "Italian"),
    ("pt-br", "Portekizce (BR)", "Portuguese (BR)"),
    ("pt-pt", "Portekizce", "Portuguese"),
    ("ru", "Rusça", "Russian"),
    ("ar", "Arapça", "Arabic"),
    ("nl", "Felemenkçe", "Dutch"),
    ("pl", "Lehçe", "Polish"),
    ("el", "Yunanca", "Greek"),
    ("ja", "Japonca", "Japanese"),
    ("ko", "Korece", "Korean"),
    ("zh-cn", "Çince", "Chinese"),
];

fn lang_display(code: &str) -> String {
    SUB_LANGUAGES
        .iter()
        .find(|(c, _, _)| c.eq_ignore_ascii_case(code))
        .map(|(_, tr, en)| txt(*tr, *en).to_string())
        .unwrap_or_else(|| code.to_string())
}

#[derive(Clone)]
struct SubResult {
    file_id: u64,
    file_name: String,
    release: String,
    language: String,
    downloads: u64,
    hash_match: bool,
    hearing_impaired: bool,
    uploader: String,
}

enum SubMsg {
    SearchDone(Result<Vec<SubResult>, String>),
    DownloadDone {
        video_key: String,
        result: Result<(PathBuf, Option<i64>), String>,
    },
}

/// Arama penceresinin durumu
#[derive(Default)]
struct SubSearch {
    busy: bool,
    video_key: Option<String>,
    video_title: String,
    status: String,
    results: Vec<SubResult>,
    selected: Option<usize>,
}

// ------------------------------------------------------------------
// Güncelleme kontrolü (GitHub Releases)
// ------------------------------------------------------------------

const UPDATE_API_URL: &str =
    "https://api.github.com/repos/berkay-yuksel/rusty-crab-media-player/releases/latest";
/// Release'e eklenen Windows kurulum dosyasının ad sonu
const UPDATE_ASSET_SUFFIX: &str = "-Windows-x64-Setup.exe";

/// Güncelleme iş parçacığının liste penceresinin durum satırına yazdığı metin
/// (tick() alır ve gösterir).
static UPDATE_STATUS: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_update_status(ctx: &egui::Context, text: String) {
    if let Ok(mut g) = UPDATE_STATUS.lock() {
        *g = Some(text);
    }
    ctx.request_repaint();
}

/// "v1.2.3" / "1.2.3" → (1, 2, 3)
fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.trim().trim_start_matches(['v', 'V']).split('.');
    let a = it.next()?.trim().parse().ok()?;
    let b = it.next().unwrap_or("0").trim().parse().ok()?;
    let c = it.next().unwrap_or("0").trim().parse().ok()?;
    Some((a, b, c))
}

/// Windows'un kendi soru kutusu (liste penceresi gizliyken de görünür).
fn ask_yes_no(title: &str, text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONINFORMATION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
    };
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (t, c) = (wide(text), wide(title));
    unsafe {
        MessageBoxW(
            windows::Win32::Foundation::HWND::default(),
            windows::core::PCWSTR::from_raw(t.as_ptr()),
            windows::core::PCWSTR::from_raw(c.as_ptr()),
            MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
        ) == IDYES
    }
}

/// Açılıştan birkaç saniye sonra GitHub'daki son sürüme bakar. Daha yenisi
/// varsa sorar; "Evet" denirse kurulum dosyasını indirip sessizce çalıştırır
/// ve programı kapatır (kurulum bitince program yeniden açılır).
/// İnternet yoksa ya da bir şey ters giderse sessizce vazgeçer.
fn spawn_update_check(ctx: egui::Context) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        let current = env!("CARGO_PKG_VERSION");
        let Some(cur) = parse_version(current) else {
            return;
        };
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(30))
            .build();
        let Ok(resp) = agent
            .get(UPDATE_API_URL)
            .set("User-Agent", &os_user_agent())
            .set("Accept", "application/vnd.github+json")
            .call()
        else {
            return;
        };
        let Ok(v) = resp.into_json::<serde_json::Value>() else {
            return;
        };
        let tag = v["tag_name"].as_str().unwrap_or("");
        let Some(latest) = parse_version(tag) else {
            return;
        };
        if latest <= cur {
            return;
        }
        let Some(asset) = v["assets"].as_array().and_then(|a| {
            a.iter().find(|x| {
                x["name"].as_str().is_some_and(|n| n.ends_with(UPDATE_ASSET_SUFFIX))
            })
        }) else {
            return;
        };
        let Some(url) = asset["browser_download_url"].as_str().map(str::to_string) else {
            return;
        };
        let total = asset["size"].as_u64().unwrap_or(0);
        let new_ver = tag.trim_start_matches(['v', 'V']).to_string();

        let question = txtf!(
            "Rusty Crab Media Player {} yayınlandı (sende {} var).\n\nŞimdi güncellensin mi?",
            "Rusty Crab Media Player {} is available (you have {}).\n\nUpdate now?",
            new_ver,
            current
        );
        if !ask_yes_no(txt("Yeni sürüm var", "Update available"), &question) {
            return;
        }

        // İndir (ilerleme liste penceresinin durum satırında görünür)
        request_show_window();
        set_update_status(&ctx, txt("Güncelleme indiriliyor…", "Downloading update…").to_string());
        let dest = std::env::temp_dir().join(format!("RustyCrab-{new_ver}-Setup.exe"));
        let result = (|| -> Result<(), String> {
            use std::io::{Read, Write};
            let resp = agent
                .get(&url)
                .set("User-Agent", &os_user_agent())
                .call()
                .map_err(|e| e.to_string())?;
            let mut reader = resp.into_reader();
            let mut file = fs::File::create(&dest).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 256 * 1024];
            let (mut done, mut last_pct) = (0u64, u64::MAX);
            loop {
                let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                done += n as u64;
                if total > 0 {
                    let pct = done * 100 / total;
                    if pct != last_pct {
                        last_pct = pct;
                        set_update_status(
                            &ctx,
                            txtf!("Güncelleme indiriliyor… %{}", "Downloading update… {}%", pct),
                        );
                    }
                }
            }
            if total > 0 && done != total {
                return Err(txt("indirme yarıda kaldı", "download incomplete").to_string());
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&dest);
            set_update_status(&ctx, txtf!("Güncelleme indirilemedi: {}", "Update download failed: {}", e));
            return;
        }

        // Kurulumu sessizce başlat ve çık; kurulum bitince program yeniden açılır
        set_update_status(&ctx, txt("Güncelleme kuruluyor…", "Installing update…").to_string());
        let lang = if is_en() { "/LANG=en" } else { "/LANG=tr" };
        match std::process::Command::new(&dest)
            .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS", lang])
            .spawn()
        {
            Ok(_) => QUIT_REQUESTED.store(true, AtomicOrdering::SeqCst),
            Err(e) => set_update_status(
                &ctx,
                txtf!("Güncelleme başlatılamadı: {}", "Could not start the update: {}", e),
            ),
        }
    });
}

fn os_user_agent() -> String {
    format!("RustyCrabMediaPlayer v{}", env!("CARGO_PKG_VERSION"))
}

fn os_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .build()
}

/// OpenSubtitles parmak izi: dosya boyutu + ilk ve son 64 KB'ın 64 bitlik
/// parçalarının toplamı (taşmalı toplama), 16 haneli onaltılık.
fn opensubtitles_hash(path: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const CHUNK: u64 = 65536;
    let mut f = fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    if size < CHUNK * 2 {
        return None;
    }
    let mut hash: u64 = size;
    let mut buf = vec![0u8; CHUNK as usize];
    f.read_exact(&mut buf).ok()?;
    for c in buf.chunks_exact(8) {
        hash = hash.wrapping_add(u64::from_le_bytes(c.try_into().ok()?));
    }
    f.seek(SeekFrom::Start(size - CHUNK)).ok()?;
    f.read_exact(&mut buf).ok()?;
    for c in buf.chunks_exact(8) {
        hash = hash.wrapping_add(u64::from_le_bytes(c.try_into().ok()?));
    }
    Some(format!("{hash:016x}"))
}

/// "s01e02" -> (1, 2)
fn parse_sxxeyy(t: &str) -> Option<(u32, u32)> {
    let rest = t.strip_prefix('s')?;
    let epos = rest.find('e')?;
    let season = &rest[..epos];
    let ep: String = rest[epos + 1..].chars().take_while(|c| c.is_ascii_digit()).collect();
    if season.is_empty() || !season.chars().all(|c| c.is_ascii_digit()) || ep.is_empty() {
        return None;
    }
    Some((season.parse().ok()?, ep.parse().ok()?))
}

/// Dosya adından (ad, sezon, bölüm, yıl) tahmini.
/// "The.Excalibur.1981.1080p.BluRay" -> ("The Excalibur", -, -, 1981)
/// "Show.Name.S02E05.720p"           -> ("Show Name", 2, 5, -)
fn guess_query(path: &std::path::Path) -> (String, Option<u32>, Option<u32>, Option<u32>) {
    const STOP: &[&str] = &[
        "480p", "576p", "720p", "1080p", "1080i", "2160p", "4k", "uhd", "bluray", "blu-ray",
        "brrip", "bdrip", "webrip", "web-dl", "webdl", "web", "hdtv", "dvdrip", "hdrip", "remux",
        "x264", "x265", "h264", "h265", "hevc", "avc", "hdr", "hdr10", "dv", "10bit", "aac",
        "ac3", "dts", "proper", "repack", "extended", "unrated", "remastered", "multi",
    ];
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let cleaned: String = stem
        .chars()
        .map(|c| if matches!(c, '.' | '_' | '[' | ']' | '(' | ')' | '{' | '}') { ' ' } else { c })
        .collect();
    let mut words: Vec<String> = Vec::new();
    let (mut season, mut episode, mut year) = (None, None, None);
    for tok in cleaned.split_whitespace() {
        let low = tok.to_lowercase();
        if let Some((s, e)) = parse_sxxeyy(&low) {
            season = Some(s);
            episode = Some(e);
            break;
        }
        if low.len() == 4 && !words.is_empty() {
            if let Ok(y) = low.parse::<u32>() {
                if (1900..=2099).contains(&y) {
                    year = Some(y);
                    break;
                }
            }
        }
        if STOP.contains(&low.as_str()) {
            break;
        }
        words.push(tok.to_string());
    }
    (words.join(" "), season, episode, year)
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b',' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn os_error_message(body: &str) -> String {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    if let Some(v) = parsed {
        if let Some(m) = v["message"].as_str() {
            return m.to_string();
        }
        if let Some(errs) = v["errors"].as_array() {
            let list: Vec<String> = errs
                .iter()
                .filter_map(|e| e.as_str().map(String::from))
                .collect();
            if !list.is_empty() {
                return list.join(", ");
            }
        }
    }
    body.chars().take(200).collect()
}

fn os_handle(resp: Result<ureq::Response, ureq::Error>) -> Result<serde_json::Value, String> {
    match resp {
        Ok(r) => r
            .into_json::<serde_json::Value>()
            .map_err(|e| txtf!("Yanıt okunamadı: {e}", "Could not read response: {e}")),
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            let msg = os_error_message(&body);
            Err(match code {
                401 | 403 => txtf!("API anahtarı geçersiz ya da yetkisiz ({code}): {msg}", "API key invalid or unauthorized ({code}): {msg}"),
                406 | 429 => txtf!("Sınıra ulaşıldı ({code}): {msg}", "Limit reached ({code}): {msg}"),
                _ => txtf!("Sunucu hatası ({code}): {msg}", "Server error ({code}): {msg}"),
            })
        }
        Err(e) => Err(txtf!("Bağlantı hatası: {e}", "Connection error: {e}")),
    }
}

fn os_get(api_key: &str, url: &str) -> Result<serde_json::Value, String> {
    os_handle(
        os_agent()
            .get(url)
            .set("Api-Key", api_key)
            .set("User-Agent", &os_user_agent())
            .set("Accept", "application/json")
            .call(),
    )
}

fn os_parse_results(v: &serde_json::Value, from_hash: bool) -> Vec<SubResult> {
    let mut out = Vec::new();
    let Some(items) = v["data"].as_array() else {
        return out;
    };
    for item in items {
        let a = &item["attributes"];
        let Some(files) = a["files"].as_array() else {
            continue;
        };
        for f in files {
            let Some(file_id) = f["file_id"].as_u64() else {
                continue;
            };
            out.push(SubResult {
                file_id,
                file_name: f["file_name"].as_str().unwrap_or("").to_string(),
                release: a["release"].as_str().unwrap_or("").to_string(),
                language: a["language"].as_str().unwrap_or("?").to_string(),
                downloads: a["download_count"].as_u64().unwrap_or(0),
                hash_match: from_hash || a["moviehash_match"].as_bool().unwrap_or(false),
                hearing_impaired: a["hearing_impaired"].as_bool().unwrap_or(false),
                uploader: a["uploader"]["name"].as_str().unwrap_or("").to_string(),
            });
        }
    }
    out
}

/// Arka planda çalışır: parmak izi + ad ile arar, sonuçları birleştirir.
fn os_search_all(
    api_key: &str,
    langs: &[String],
    path: &std::path::Path,
) -> Result<Vec<SubResult>, String> {
    let mut codes: Vec<String> = langs.iter().map(|l| l.to_lowercase()).collect();
    codes.sort();
    codes.dedup();
    let languages = url_encode(&codes.join(","));

    let mut all: Vec<SubResult> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let merge = |all: &mut Vec<SubResult>, new: Vec<SubResult>| {
        for r in new {
            if let Some(e) = all.iter_mut().find(|x| x.file_id == r.file_id) {
                e.hash_match |= r.hash_match;
            } else {
                all.push(r);
            }
        }
    };

    // 1) Parmak izi (parametreler alfabetik sırada, API'nin önerisi)
    if let Some(hash) = opensubtitles_hash(path) {
        debug_log(&format!("altyazı: moviehash={hash}"));
        let url = format!("{OS_API}/subtitles?languages={languages}&moviehash={hash}");
        match os_get(api_key, &url) {
            Ok(v) => merge(&mut all, os_parse_results(&v, true)),
            Err(e) => errors.push(e),
        }
    }

    // 2) Dosya adından tahmin
    let (query, season, episode, year) = guess_query(path);
    if !query.is_empty() {
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(e) = episode {
            params.push(("episode_number", e.to_string()));
        }
        params.push(("languages", languages.clone()));
        params.push(("query", url_encode(&query.to_lowercase())));
        if let Some(s) = season {
            params.push(("season_number", s.to_string()));
        }
        if let Some(y) = year {
            params.push(("year", y.to_string()));
        }
        let qs: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let url = format!("{OS_API}/subtitles?{}", qs.join("&"));
        debug_log(&format!("altyazı: ad ile arama: {url}"));
        match os_get(api_key, &url) {
            Ok(v) => merge(&mut all, os_parse_results(&v, false)),
            Err(e) => errors.push(e),
        }
    }

    if all.is_empty() && !errors.is_empty() {
        return Err(errors.join(" / "));
    }
    // Tam eşleşenler önce, sonra en çok indirilenler
    all.sort_by(|a, b| {
        b.hash_match
            .cmp(&a.hash_match)
            .then(b.downloads.cmp(&a.downloads))
    });
    Ok(all)
}

/// Arka planda çalışır: altyazıyı indirip videonun yanına kaydeder
/// ("Film.tr.srt" gibi; mpv bir dahaki açılışta bunu kendiliğinden yükler).
/// Video klasörüne yazılamazsa %APPDATA%\rust-player\subtitles'a kaydeder.
fn os_download(
    api_key: &str,
    r: &SubResult,
    video_path: &std::path::Path,
) -> Result<(PathBuf, Option<i64>), String> {
    use std::io::Read;
    let agent = os_agent();
    let v = os_handle(
        agent
            .post(&format!("{OS_API}/download"))
            .set("Api-Key", api_key)
            .set("User-Agent", &os_user_agent())
            .set("Accept", "application/json")
            .send_json(serde_json::json!({ "file_id": r.file_id })),
    )?;
    let link = v["link"].as_str().ok_or_else(|| {
        txtf!(
            "İndirme bağlantısı alınamadı: {}",
            "Could not get download link: {}",
            v["message"].as_str().unwrap_or(txt("bilinmeyen hata", "unknown error"))
        )
    })?;
    let remaining = v["remaining"].as_i64();

    let resp = agent
        .get(link)
        .call()
        .map_err(|e| txtf!("Dosya indirilemedi: {e}", "Download failed: {e}"))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(20 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| txtf!("Dosya okunamadı: {e}", "Could not read file: {e}"))?;
    if bytes.is_empty() {
        return Err(txt("Boş dosya indirildi", "Downloaded file is empty").into());
    }

    let ext = std::path::Path::new(&r.file_name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .filter(|e| ["srt", "ass", "ssa", "vtt", "sub"].contains(&e.as_str()))
        .unwrap_or_else(|| "srt".to_string());
    let lang: String = r
        .language
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let stem = video_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "altyazi".into());
    let fname = format!("{stem}.{lang}.{ext}");

    if let Some(dir) = video_path.parent() {
        let p = dir.join(&fname);
        if fs::write(&p, &bytes).is_ok() {
            return Ok((p, remaining));
        }
    }
    let dir = data_dir().join("subtitles");
    let _ = fs::create_dir_all(&dir);
    let p = dir.join(&fname);
    fs::write(&p, &bytes).map_err(|e| txtf!("Altyazı kaydedilemedi: {e}", "Could not save subtitle: {e}"))?;
    Ok((p, remaining))
}

/// Ekran üstü panelin (Lua) Rust'a komut göndermek için yazdığı dosya.
/// mpv'nin "user-data" özelliği bazı libmpv sürümlerinde host tarafından
/// güvenilir okunamadığından asıl köprü olarak bu kullanılıyor.
fn osc_cmd_path() -> PathBuf {
    data_dir().join("cmd.txt")
}

fn osc_ready_path() -> PathBuf {
    data_dir().join("osc_ready.txt")
}

/// Son gönderilen komutu okur ("next#7" gibi); dosya yoksa ya da boşsa None.
fn read_osc_cmd() -> Option<String> {
    fs::read_to_string(osc_cmd_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ------------------------------------------------------------------
// Kısayol tuşları (mpv penceresi için) — Seçenekler → Kısayollar sekmesinde
// yeniden atanabilir. Rust bu haritayı bir dosyaya yazar, mpv penceresindeki
// Lua betiği bu dosyayı okuyup gerçek tuş bağlarını buna göre kurar.
// ------------------------------------------------------------------

/// (eylem kimliği, Türkçe etiket, İngilizce etiket, varsayılan mpv tuş adı)
const KEY_ACTIONS: &[(&str, &str, &str, &str)] = &[
    ("volume_up", "Ses artır", "Volume up", "UP"),
    ("volume_down", "Ses azalt", "Volume down", "DOWN"),
    ("seek_back", "10 sn geri sar", "Back 10 s", "LEFT"),
    ("seek_fwd", "10 sn ileri sar", "Forward 10 s", "RIGHT"),
    ("speed_up", "Hızı artır (0.25x)", "Speed up (0.25x)", "+"),
    ("speed_down", "Hızı azalt (0.25x)", "Slow down (0.25x)", "-"),
    ("next_track", "Sonraki parça", "Next track", ">"),
    ("prev_track", "Önceki parça", "Previous track", "<"),
];

fn keymap_path() -> PathBuf {
    data_dir().join("keymap.txt")
}

/// Bir eylemin şu anki tuşunu döndürür: ayarlarda varsa onu, yoksa varsayılanı.
fn keymap_key_for<'a>(settings: &'a Settings, action: &str) -> &'a str {
    if let Some(k) = settings.keymap.get(action) {
        return k;
    }
    KEY_ACTIONS
        .iter()
        .find(|(id, _, _, _)| *id == action)
        .map(|(_, _, _, def)| *def)
        .unwrap_or("")
}

/// Güncel kısayol haritasını mpv'nin okuyabileceği basit "eylem=TUŞ" satırları
/// halinde diske yazar.
fn write_keymap_file(settings: &Settings) {
    let mut out = String::new();
    for (id, _, _, _) in KEY_ACTIONS {
        out.push_str(id);
        out.push('=');
        out.push_str(keymap_key_for(settings, id));
        out.push('\n');
    }
    let _ = fs::create_dir_all(data_dir());
    let _ = fs::write(keymap_path(), out);
}

#[derive(Clone, Copy)]
enum PlayState {
    Stopped,
    Loading(Instant),
    Playing,
}

// ------------------------------------------------------------------
// Uygulama
// ------------------------------------------------------------------

/// Oynatma penceresinin üstünde açılan ayar penceresinin sekmeleri
#[derive(PartialEq, Clone, Copy)]
enum DialogTab {
    General,
    SubStyle,
    SubSearch,
    Keys,
    About,
}

struct DialogState {
    /// Liste penceresinin ayar penceresine dönüşmeden önceki yeri/boyutu
    restore_rect: Option<WinRect>,
    /// Liste penceresi o sırada görünür müydü (kapanınca ona göre gizlenir)
    list_was_visible: bool,
}

struct PlayerApp {
    mpv: Option<Mpv>,
    settings: Settings,

    playlist: Vec<Track>,
    current: Option<usize>,

    state: PlayState,
    pending_seek: Option<f64>,
    paused: bool,
    last_pos: f64,
    last_dur: Option<f64>,
    last_save: Instant,

    volume: f64,
    volume_dragging: bool,
    drag_pos: Option<f64>,

    last_osc_cmd: String,
    created: Instant,
    osc_checked: bool,

    /// Tek dosyayla açıldı: liste penceresi gizli başlar ve (kullanıcı
    /// pencereyi hiç açmadıysa) oynatma bitince program kapanır.
    single_file_mode: bool,
    /// En az bir kez oynatma başladı mı (otomatik çıkış için).
    ever_played: bool,
    /// Video sona erdi ve listede sıradaki yok: mpv son karede bekliyor
    ended: bool,

    /// Ayar ekranında seçili sekme (iki modda da ortak)
    settings_tab: DialogTab,
    /// Liste açıkken ayrı pencerede açılan ayarlar
    settings_popup_open: bool,
    /// Ayrı ayar penceresinin açılış konumu (bir kez hesaplanır)
    popup_pos: Option<egui::Pos2>,
    /// Ayrı pencerenin simgesi (PNG her karede yeniden çözülmesin diye önbellek)
    popup_icon: Option<Arc<egui::IconData>>,
    /// Kısayol yeniden atama modunda: hangi eylem için tuş bekleniyor.
    waiting_for_key: Option<String>,

    /// Çevrimiçi altyazı arama penceresi + arka plan iş kanalı
    sub: SubSearch,
    sub_tx: mpsc::Sender<SubMsg>,
    sub_rx: mpsc::Receiver<SubMsg>,

    /// Açıksa liste penceresi "ayar penceresi" olarak çiziliyor
    dialog: Option<DialogState>,
    title_is_dialog: bool,
    /// Pencere başlığı en son hangi dilde yazıldı (dil değişince yenilenir)
    title_is_en: bool,
    /// "Hakkında" sekmesindeki yengeç simgesi (ilk açılışta yüklenir)
    about_icon: Option<egui::TextureHandle>,

    status: String,
}

impl PlayerApp {
    fn new(args: Vec<PathBuf>) -> Self {
        debug_log("==== yeni oturum ====");
        debug_log(&format!("args.len() = {} -> {:?}", args.len(), args));

        // Önceki oturumdan kalmış olabilecek bir köprü komutunu temizle
        // (yoksa mpv penceresi henüz açılmadan, geçen seferki "sonraki
        // parça" ya da "altyazı ayarlarını göster" gibi bir komut yeni
        // oturumun ilk karesinde sanki az önce gelmiş gibi tekrar çalışır).
        let stale_cmd = fs::read_to_string(osc_cmd_path()).ok();
        debug_log(&format!("silinmeden önce cmd.txt içeriği: {:?}", stale_cmd));
        let _ = fs::remove_file(osc_cmd_path());

        let settings = Settings::load();
        apply_ui_language(&settings.language);
        let (mpv, status) = match init_mpv(settings.volume) {
            Ok(m) => (Some(m), String::from(txt("Hazır", "Ready"))),
            Err(e) => (None, txtf!("libmpv başlatılamadı: {e:?}", "libmpv failed to start: {e:?}")),
        };

        write_keymap_file(&settings);
        let (sub_tx, sub_rx) = mpsc::channel();

        let mut app = PlayerApp {
            mpv,
            volume: settings.volume,
            settings,
            playlist: Vec::new(),
            current: None,
            state: PlayState::Stopped,
            pending_seek: None,
            paused: false,
            last_pos: 0.0,
            last_dur: None,
            last_save: Instant::now(),
            volume_dragging: false,
            drag_pos: None,
            last_osc_cmd: String::new(),
            created: Instant::now(),
            osc_checked: false,
            single_file_mode: args.len() == 1,
            ever_played: false,
            ended: false,
            settings_tab: DialogTab::General,
            settings_popup_open: false,
            popup_pos: None,
            popup_icon: None,
            waiting_for_key: None,
            sub: SubSearch::default(),
            sub_tx,
            sub_rx,
            dialog: None,
            title_is_dialog: false,
            title_is_en: false,
            about_icon: None,
            status,
        };

        app.apply_subtitle_style();
        debug_log(&format!("single_file_mode = {}", app.single_file_mode));


        if !args.is_empty() {
            // "Birlikte aç" ile gelen dosyalar
            app.add_files(args);
            if !app.playlist.is_empty() {
                app.play(0);
            }
        } else if app.settings.resume_enabled && !app.settings.playlist.is_empty() {
            // Son oturumun listesini ve son parçayı geri yükle (otomatik başlatmaz)
            let last_path = app
                .settings
                .last_index
                .and_then(|i| app.settings.playlist.get(i))
                .cloned();
            let saved: Vec<PathBuf> = app
                .settings
                .playlist
                .iter()
                .map(PathBuf::from)
                .filter(|p| p.exists())
                .collect();
            for p in saved {
                app.playlist.push(Track::from_path(p));
            }
            app.current = last_path.and_then(|lp| {
                app.playlist
                    .iter()
                    .position(|t| t.path.to_string_lossy() == lp.as_str())
            });
            if let Some(i) = app.current {
                let t = &app.playlist[i];
                let extra = app
                    .settings
                    .positions
                    .get(&t.key())
                    .map(|p| txtf!(" ({} konumundan devam edecek)", " (will resume at {})", fmt_time(*p)))
                    .unwrap_or_default();
                app.status = txtf!("Son oturum yüklendi: {}{}", "Last session restored: {}{}", t.title, extra);
            }
        }
        app
    }

    // ---------- ayar / kayıt ----------

    fn sync_settings(&mut self) {
        self.settings.volume = self.volume;
        if self.settings.resume_enabled {
            self.settings.playlist = self.playlist.iter().map(|t| t.key()).collect();
            self.settings.last_index = self.current;
        }
    }

    fn save_settings(&mut self) {
        self.sync_settings();
        self.settings.save();
    }

    /// settings.keymap'teki tuş atamasını mpv'nin okuyacağı dosyaya yazar
    /// (mpv penceresi bunu periyodik olarak kontrol edip kendini günceller).
    fn save_keymap(&mut self) {
        write_keymap_file(&self.settings);
        self.save_settings();
    }

    /// `action` eylemine yeni bir tuş atar; boş verilirse varsayılana döner.
    fn set_key(&mut self, action: &str, key: Option<String>) {
        match key {
            Some(k) => {
                self.settings.keymap.insert(action.to_string(), k);
            }
            None => {
                self.settings.keymap.remove(action);
            }
        }
        self.save_keymap();
    }

    /// Kaydedilmiş altyazı boyutu/rengi/arkaplanını mpv'ye uygular.
    fn apply_subtitle_style(&mut self) {
        let Some(m) = &self.mpv else { return };
        let s = &self.settings;
        let _ = m.set_property("sub-scale", s.sub_scale);
        let [r, g, b] = s.sub_color;
        let _ = m.set_property("sub-color", format!("#{r:02X}{g:02X}{b:02X}"));
        let bg_alpha = if s.sub_bg_enabled {
            (s.sub_bg_opacity.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        };
        let _ = m.set_property(
            "sub-back-color",
            format!("#{bg_alpha:02X}000000"),
        );
    }

    /// Dosya seçtirip altyazı olarak mevcut videoya ekler.
    // ---------- çevrimiçi altyazı ----------

    /// Kullanılacak API anahtarı: ayarlarda girilmişse o, yoksa yerleşik olan.
    fn os_key(&self) -> String {
        let k = self.settings.os_api_key.trim();
        if k.is_empty() {
            DEFAULT_OS_API_KEY.to_string()
        } else {
            k.to_string()
        }
    }

    fn start_subtitle_search(&mut self) {
        if self.sub.busy {
            return;
        }
        let (path, vkey, title) = match self.current.and_then(|i| self.playlist.get(i)) {
            Some(t) => (t.path.clone(), t.key(), t.title.clone()),
            None => {
                self.sub.status = txt("Önce bir video aç.", "Open a video first.").into();
                return;
            }
        };
        let key = self.os_key();
        let langs = self.settings.sub_langs.clone();
        if langs.is_empty() {
            self.sub.status = txt("En az bir dil seç.", "Pick at least one language.").into();
            return;
        }
        self.sub.video_key = Some(vkey);
        self.sub.video_title = title;
        self.sub.results.clear();
        self.sub.selected = None;
        self.sub.busy = true;
        self.sub.status = txt("Aranıyor…", "Searching…").into();
        let tx = self.sub_tx.clone();
        std::thread::spawn(move || {
            let r = os_search_all(&key, &langs, &path);
            let _ = tx.send(SubMsg::SearchDone(r));
        });
    }

    fn start_subtitle_download(&mut self) {
        if self.sub.busy {
            return;
        }
        let Some(r) = self.sub.selected.and_then(|i| self.sub.results.get(i)).cloned() else {
            return;
        };
        let Some(vkey) = self.sub.video_key.clone() else {
            return;
        };
        let key = self.os_key();
        self.sub.busy = true;
        self.sub.status = txt("İndiriliyor…", "Downloading…").into();
        let tx = self.sub_tx.clone();
        std::thread::spawn(move || {
            let result = os_download(&key, &r, &PathBuf::from(&vkey));
            let _ = tx.send(SubMsg::DownloadDone { video_key: vkey, result });
        });
    }

    /// Arka plan aramalarının/indirmelerinin sonuçlarını işler (tick'ten).
    fn poll_subtitle_jobs(&mut self) {
        while let Ok(msg) = self.sub_rx.try_recv() {
            match msg {
                SubMsg::SearchDone(Ok(results)) => {
                    self.sub.busy = false;
                    let exact = results.iter().filter(|r| r.hash_match).count();
                    self.sub.status = if results.is_empty() {
                        txt("Altyazı bulunamadı. Başka dil seçip tekrar dene.", "No subtitles found. Try another language.").into()
                    } else if exact > 0 {
                        txtf!("{} altyazı bulundu, {} tanesi bu dosyayla tam eşleşiyor.", "{} subtitles found, {} exactly match this file.", results.len(), exact)
                    } else {
                        txtf!("{} altyazı bulundu (tam eşleşme yok, senkron kayabilir).", "{} subtitles found (no exact match, timing may be off).", results.len())
                    };
                    self.sub.selected = if results.is_empty() { None } else { Some(0) };
                    self.sub.results = results;
                }
                SubMsg::SearchDone(Err(e)) => {
                    self.sub.busy = false;
                    self.sub.status = txtf!("Arama başarısız: {e}", "Search failed: {e}");
                    debug_log(&format!("altyazı arama hatası: {e}"));
                }
                SubMsg::DownloadDone { video_key, result } => {
                    self.sub.busy = false;
                    match result {
                        Ok((path, remaining)) => {
                            let is_current = self
                                .current
                                .and_then(|i| self.playlist.get(i))
                                .map(|t| t.key())
                                == Some(video_key);
                            if is_current {
                                self.cmd("sub-add", &[path.to_string_lossy().as_ref(), "select"]);
                            }
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            let left = remaining
                                .map(|r| txtf!(" Bugün kalan indirme hakkı: {r}.", " Downloads left today: {r}."))
                                .unwrap_or_default();
                            self.sub.status = txtf!("İndirildi ve yüklendi: {name}.{left}", "Downloaded and loaded: {name}.{left}");
                        }
                        Err(e) => {
                            self.sub.status = txtf!("İndirme başarısız: {e}", "Download failed: {e}");
                            debug_log(&format!("altyazı indirme hatası: {e}"));
                        }
                    }
                }
            }
        }
    }

    fn run_sub_actions(&mut self, actions: (bool, bool)) {
        if actions.0 {
            self.start_subtitle_search();
        }
        if actions.1 {
            self.start_subtitle_download();
        }
    }

    /// Altyazı arama arayüzü (hem liste modundaki pencerede hem ayar
    /// penceresinin "Altyazı bul" sekmesinde kullanılır).
    /// Dönüş: (ara, indir) istekleri.
    fn subtitle_search_ui(&mut self, ui: &mut egui::Ui) -> (bool, bool) {
        let mut do_search = false;
        let mut do_download = false;
                if !self.sub.video_title.is_empty() {
                    ui.label(egui::RichText::new(&self.sub.video_title).strong());
                }

                ui.label(txt("Diller:", "Languages:"));
                let mut langs_changed = false;
                ui.horizontal_wrapped(|ui| {
                    for (code, name_tr, name_en) in SUB_LANGUAGES {
                        let mut on = self.settings.sub_langs.iter().any(|c| c == code);
                        if ui.checkbox(&mut on, txt(*name_tr, *name_en)).changed() {
                            if on {
                                self.settings.sub_langs.push(code.to_string());
                            } else {
                                self.settings.sub_langs.retain(|c| c != code);
                            }
                            langs_changed = true;
                        }
                    }
                });
                if langs_changed {
                    self.settings.save();
                }

                ui.horizontal(|ui| {
                    if ui.add_enabled(!self.sub.busy, egui::Button::new(txt("Ara", "Search"))).clicked() {
                        do_search = true;
                    }
                    if self.sub.busy {
                        ui.spinner();
                    }
                    ui.label(&self.sub.status);
                });
                ui.separator();

                let mut clicked: Option<usize> = None;
                let mut double: Option<usize> = None;
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        egui::Grid::new("sub_results")
                            .num_columns(5)
                            .striped(true)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                ui.strong(txt("Altyazı", "Subtitle"));
                                ui.strong(txt("Dil", "Language"));
                                ui.strong(txt("İndirme", "Downloads"));
                                ui.strong(txt("Eşleşme", "Match"));
                                ui.strong(txt("Yükleyen", "Uploader"));
                                ui.end_row();
                                for (i, r) in self.sub.results.iter().enumerate() {
                                    let mut name = if r.release.is_empty() {
                                        r.file_name.clone()
                                    } else {
                                        r.release.clone()
                                    };
                                    if r.hearing_impaired {
                                        name.push_str(txt("  [işitme engelli]", "  [hearing impaired]"));
                                    }
                                    let resp = ui.selectable_label(self.sub.selected == Some(i), name);
                                    if resp.clicked() {
                                        clicked = Some(i);
                                    }
                                    if resp.double_clicked() {
                                        double = Some(i);
                                    }
                                    ui.label(lang_display(&r.language));
                                    ui.label(r.downloads.to_string());
                                    if r.hash_match {
                                        ui.colored_label(
                                            egui::Color32::from_rgb(90, 200, 120),
                                            txt("✓ Tam eşleşme", "✓ Exact match"),
                                        );
                                    } else {
                                        ui.label("");
                                    }
                                    ui.label(&r.uploader);
                                    ui.end_row();
                                }
                            });
                    });
                if let Some(i) = clicked {
                    self.sub.selected = Some(i);
                }
                if let Some(i) = double {
                    self.sub.selected = Some(i);
                    do_download = true;
                }

                ui.separator();
                ui.horizontal(|ui| {
                    let can = !self.sub.busy && self.sub.selected.is_some();
                    if ui.add_enabled(can, egui::Button::new(txt("Seçileni indir", "Download selected"))).clicked() {
                        do_download = true;
                    }
                    ui.weak(txt("Çift tıklayarak da indirebilirsin.", "You can also double-click to download."));
                });
        (do_search, do_download)
    }

    // ---------- ayar penceresi (oynatma penceresinin üstünde) ----------

    fn open_dialog(&mut self, tab: DialogTab) {
        self.settings_tab = tab;
        // Liste modundaki ayrı ayar penceresi açıksa kapat (iki ayar ekranı olmasın)
        self.settings_popup_open = false;
        if self.dialog.is_some() {
            FOCUS_REQUESTED.store(true, AtomicOrdering::SeqCst);
            return;
        }
        let list_was_visible = main_window_visible();
        let restore_rect = main_hwnd().and_then(window_rect);
        debug_log(&format!(
            "ayarlar açılıyor (liste görünür müydü: {list_was_visible})"
        ));
        self.dialog = Some(DialogState {
            restore_rect,
            list_was_visible,
        });
        DIALOG_OPEN.store(true, AtomicOrdering::SeqCst);
        place_dialog_over_player();
    }

    fn close_dialog(&mut self) {
        let Some(d) = self.dialog.take() else {
            return;
        };
        self.waiting_for_key = None;
        DIALOG_OPEN.store(false, AtomicOrdering::SeqCst);
        restore_main_window(d.restore_rect, d.list_was_visible);
    }

    /// Sekmeli ayar ekranı. Hem mpv'den açılan ayar penceresinde hem liste
    /// modundaki ayrı pencerede kullanılır. Kapatma istendiyse true döner.
    fn settings_ui(&mut self, ctx: &egui::Context) -> bool {
        let mut close = false;
        let capturing = self.capture_key_if_waiting(ctx);
        if !capturing && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close = true;
        }

        egui::TopBottomPanel::bottom("settings_bottom").show(ctx, |ui| {
            ui.add_space(6.0);
            // ui.horizontal satırı tek satır yüksekliğine sabitler; doğrudan
            // with_layout kullanılınca panel tüm yüksekliği kaplayıp büyüyordu.
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(txt("Kapat", "Close")).clicked() {
                        close = true;
                    }
                    ui.weak(txt("Esc ile de kapanır", "Esc also closes"));
                });
            });
            ui.add_space(6.0);
        });

        let mut actions = (false, false);
        egui::CentralPanel::default().show(ctx, |ui| {
            let tab = self.settings_tab;
            let mut new_tab = tab;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut new_tab, DialogTab::General, txt("Genel", "General"));
                ui.selectable_value(&mut new_tab, DialogTab::SubStyle, txt("Altyazı", "Subtitles"));
                ui.selectable_value(&mut new_tab, DialogTab::SubSearch, txt("Altyazı bul", "Find subtitles"));
                ui.selectable_value(&mut new_tab, DialogTab::Keys, txt("Kısayollar", "Shortcuts"));
                ui.selectable_value(&mut new_tab, DialogTab::About, txt("Hakkında", "About"));
            });
            ui.separator();
            if new_tab != tab {
                self.settings_tab = new_tab;
                // "Altyazı bul" sekmesine ilk geçişte aramayı kendiliğinden başlat
                if new_tab == DialogTab::SubSearch && self.sub.results.is_empty() && !self.sub.busy {
                    actions.0 = true;
                }
            }
            match new_tab {
                DialogTab::SubSearch => {
                    let a = self.subtitle_search_ui(ui);
                    actions.0 |= a.0;
                    actions.1 |= a.1;
                }
                other => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| match other {
                            DialogTab::SubStyle => self.options_tab_subtitles(ui),
                            DialogTab::Keys => self.options_tab_keymap(ui),
                            DialogTab::About => self.options_tab_about(ui),
                            _ => self.options_tab_general(ui),
                        });
                }
            }
        });
        self.run_sub_actions(actions);
        close
    }

    /// mpv'den açılan ayarlar: liste penceresi ayar penceresine dönüşmüş durumda.
    fn dialog_ui(&mut self, ctx: &egui::Context) {
        if self.settings_ui(ctx) {
            self.close_dialog();
        }
    }

    fn open_settings_popup(&mut self, ctx: &egui::Context) {
        if self.settings_popup_open {
            return;
        }
        // Liste penceresinin ortasında aç (konum bir kez hesaplanır, sonra
        // kullanıcı pencereyi istediği yere taşıyabilir)
        let root = ctx.input(|i| i.viewport().outer_rect);
        self.popup_pos = root.map(|r| {
            egui::pos2(
                r.center().x - DIALOG_SIZE.0 / 2.0,
                (r.center().y - DIALOG_SIZE.1 / 2.0).max(r.top()),
            )
        });
        self.settings_popup_open = true;
    }

    /// Liste açıkken "⚙ Ayarlar" ile açılan, ayrı bir işletim sistemi penceresi.
    fn settings_popup(&mut self, ctx: &egui::Context) {
        if !self.settings_popup_open {
            return;
        }
        if self.popup_icon.is_none() {
            self.popup_icon = load_app_icon_rgba(64)
                .map(|(rgba, width, height)| Arc::new(egui::IconData { rgba, width, height }));
        }
        let mut builder = egui::ViewportBuilder::default()
            .with_title(txt("Ayarlar — Rusty Crab", "Settings — Rusty Crab"))
            .with_inner_size([DIALOG_SIZE.0, DIALOG_SIZE.1])
            .with_min_inner_size([480.0, 380.0])
            .with_always_on_top();
        if let Some(pos) = self.popup_pos {
            builder = builder.with_position(pos);
        }
        if let Some(icon) = &self.popup_icon {
            builder = builder.with_icon(icon.clone());
        }

        let close = ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("rusty_crab_settings"),
            builder,
            |ctx, _class| {
                let x_clicked = ctx.input(|i| i.viewport().close_requested());
                let close_btn = self.settings_ui(ctx);
                x_clicked || close_btn
            },
        );
        if close {
            self.settings_popup_open = false;
            self.waiting_for_key = None;
        }
    }

    fn options_tab_general(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Dil / Language:");
            let mut lang = if self.settings.language == "en" { "en" } else { "tr" };
            ui.selectable_value(&mut lang, "tr", "Türkçe");
            ui.selectable_value(&mut lang, "en", "English");
            if lang != self.settings.language {
                self.settings.language = lang.to_string();
                apply_ui_language(lang);
                self.settings.save();
            }
        });
        ui.add_space(8.0);
        let mut on = self.settings.resume_enabled;
        if ui
            .checkbox(&mut on, txt("Kaldığım yerden devam et", "Resume where I left off"))
            .on_hover_text(txt("5 dakikadan uzun dosyaların konumu hatırlanır.", "Position is remembered for files longer than 5 minutes."))
            .changed()
        {
            self.set_resume_enabled(on);
        }
        if ui.checkbox(&mut self.settings.repeat_all, txt("Listeyi tekrarla", "Repeat playlist")).changed() {
            self.settings.save();
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(txt("Ses", "Volume"));
            if ui
                .add(egui::Slider::new(&mut self.volume, 0.0..=130.0).show_value(true))
                .changed()
            {
                if let Some(m) = &self.mpv {
                    let _ = m.set_property("volume", self.volume);
                }
            }
        });

        ui.add_space(14.0);
        if self.dialog.is_some()
            && ui
            .button(txt("Oynatma listesini göster", "Show playlist"))
            .on_hover_text(txt("Ayarları kapatır, liste penceresini açık bırakır.", "Closes settings and leaves the playlist window open."))
            .clicked()
        {
            USER_WANTS_WINDOW.store(true, AtomicOrdering::SeqCst);
            if let Some(d) = &mut self.dialog {
                d.list_was_visible = true;
            }
            self.close_dialog();
        }
    }

    fn add_subtitle_file(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter(txt("Altyazı dosyaları", "Subtitle files"), &["srt", "ass", "ssa", "vtt", "sub"])
            .pick_file()
        {
            self.cmd("sub-add", &[path.to_string_lossy().as_ref(), "select"]);
            self.status = txtf!(
                "Altyazı eklendi: {}",
                "Subtitle added: {}",
                path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
            );
        }
    }

    fn set_resume_enabled(&mut self, on: bool) {
        self.settings.resume_enabled = on;
        self.status = if on {
            txt("Kaldığım yerden devam: AÇIK", "Resume: ON").into()
        } else {
            txt("Kaldığım yerden devam: KAPALI (konumlar kaydedilmiyor, dosyalar baştan başlar)", "Resume: OFF (positions are not saved, files start from the beginning)").into()
        };
        self.save_settings();
    }

    /// Çalan parçanın konumunu (kurallara uyuyorsa) kaydeder.
    fn persist_position(&mut self) {
        self.last_save = Instant::now();
        if !self.settings.resume_enabled || !matches!(self.state, PlayState::Playing) {
            return;
        }
        let Some(track) = self.current.and_then(|i| self.playlist.get(i)) else {
            return;
        };
        let key = track.key();
        let dur = self.last_dur.or(track.duration).unwrap_or(0.0);
        let pos = self.last_pos;

        if dur < MIN_RESUME_DURATION || pos < RESUME_HEAD || dur - pos < RESUME_TAIL {
            self.settings.positions.remove(&key);
        } else {
            self.settings.positions.insert(key, pos);
        }
        self.settings.save();
    }

    // ---------- yardımcılar ----------

    fn cmd(&mut self, name: &str, args: &[&str]) {
        if let Some(m) = &self.mpv {
            if let Err(e) = m.command(name, args) {
                self.status = txtf!("mpv komutu başarısız ({name}): {e:?}", "mpv command failed ({name}): {e:?}");
            }
        }
    }

    fn set_pause(&mut self, v: bool) {
        if let Some(m) = &self.mpv {
            let _ = m.set_property("pause", v);
        }
    }

    fn set_duration(&mut self, d: f64) {
        self.last_dur = Some(d);
        if let Some(t) = self.current.and_then(|i| self.playlist.get_mut(i)) {
            t.duration = Some(d);
        }
    }

    fn current_title(&self) -> String {
        self.current
            .and_then(|i| self.playlist.get(i))
            .map(|t| t.title.clone())
            .unwrap_or_default()
    }

    fn current_track_duration(&self) -> Option<f64> {
        self.current.and_then(|i| self.playlist.get(i)).and_then(|t| t.duration)
    }

    // ---------- liste ----------

    fn add_files(&mut self, paths: Vec<PathBuf>) {
        let mut batch: Vec<PathBuf> = expand_paths(paths).into_iter().filter(|p| is_media(p)).collect();
        // Eklenen grup, dosya adına göre doğal sırayla (1, 2, 10) eklenir
        batch.sort_by(|a, b| natural_cmp(&file_name_of(a), &file_name_of(b)));
        for p in batch {
            self.playlist.push(Track::from_path(p));
        }
    }

    /// Açık olan programa Explorer'dan (Enter / Birlikte aç) gelen dosyalar.
    /// `startup_batch`: açılıştan hemen sonra gelen toplu seçimin geç kalanları.
    fn enqueue_external(&mut self, paths: Vec<PathBuf>, startup_batch: bool) {
        let before = self.playlist.len();
        self.add_files(paths);
        let added = self.playlist.len() - before;
        if added == 0 {
            return;
        }
        debug_log(&format!("dışarıdan {added} dosya listeye eklendi"));
        let first_new = self.playlist.get(before).map(|t| t.key());

        // Not: single_file_mode'a dokunmuyoruz. Video bitince sıradakine zaten
        // geçiliyor (parçalar arasında "durdu" durumu olmuyor); liste penceresi
        // hiç açılmadıysa liste tamamen bitince program yine kendiliğinden kapanır.

        if startup_batch {
            // Toplu seçimin bir kısmı geç geldi: hepsini birlikte ad sırasına koy
            // ve liste penceresini göster (toplu seçimde liste görünür olur)
            self.reorder(|l| l.sort_by(|a, b| natural_cmp(&a.name(), &b.name())));
            request_show_window();
        }

        if matches!(self.state, PlayState::Stopped) {
            let idx = first_new
                .and_then(|k| self.playlist.iter().position(|t| t.key() == k))
                .unwrap_or(before);
            self.play(idx);
        } else {
            let msg = if added == 1 {
                txt("Listeye eklendi", "Added to playlist").to_string()
            } else {
                txtf!("Listeye {added} dosya eklendi", "{added} files added to playlist")
            };
            self.cmd("show-text", &[msg.as_str(), "2500"]);
        }
        self.save_settings();
    }

    fn add_and_maybe_play(&mut self, paths: Vec<PathBuf>) {
        let was_empty = self.playlist.is_empty();
        self.add_files(paths);
        if was_empty && !self.playlist.is_empty() && matches!(self.state, PlayState::Stopped) {
            self.play(0);
        }
        self.save_settings();
    }

    fn open_files_dialog(&mut self) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(txt("Medya dosyaları", "Media files"), MEDIA_EXTENSIONS)
            .pick_files()
        {
            self.add_and_maybe_play(files);
        }
    }

    fn open_folder_dialog(&mut self) {
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.add_and_maybe_play(vec![dir]);
        }
    }

    fn remove_track(&mut self, i: usize) {
        if i >= self.playlist.len() {
            return;
        }
        if self.current == Some(i) {
            self.stop();
            self.current = None;
        } else if let Some(c) = self.current {
            if i < c {
                self.current = Some(c - 1);
            }
        }
        self.playlist.remove(i);
        self.save_settings();
    }

    /// Listeyi değiştirir; çalan parçanın işaretini doğru yerde tutar.
    fn reorder(&mut self, f: impl FnOnce(&mut Vec<Track>)) {
        let cur_key = self.current.and_then(|i| self.playlist.get(i)).map(|t| t.key());
        f(&mut self.playlist);
        self.current = cur_key.and_then(|k| self.playlist.iter().position(|t| t.key() == k));
        self.save_settings();
    }

    fn shuffle_playlist(&mut self) {
        let mut seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(88172645463325252)
            | 1;
        self.reorder(|l| {
            for i in (1..l.len()).rev() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let j = (seed % (i as u64 + 1)) as usize;
                l.swap(i, j);
            }
        });
    }

    /// `from` numaralı parçayı, (eski listedeki) `to` numaralı ekleme noktasına taşır.
    fn move_track(&mut self, from: usize, to: usize) {
        let len = self.playlist.len();
        if from >= len {
            return;
        }
        let to = to.min(len);
        if to == from || to == from + 1 {
            return;
        }
        let track = self.playlist.remove(from);
        let dest = if to > from { to - 1 } else { to };
        self.playlist.insert(dest, track);

        self.current = self.current.map(|c| {
            if c == from {
                dest
            } else if from < c && dest >= c {
                c - 1
            } else if from > c && dest <= c {
                c + 1
            } else {
                c
            }
        });
        self.save_settings();
    }

    // ---------- oynatma kontrolü ----------

    fn play(&mut self, idx: usize) {
        if self.mpv.is_none() || idx >= self.playlist.len() {
            return;
        }
        self.ended = false;
        // Şu an çalan parçanın konumunu kaydet
        self.persist_position();

        let path = self.playlist[idx].key();
        let duration = self.playlist[idx].duration;
        let resume = if self.settings.resume_enabled {
            self.settings
                .positions
                .get(&path)
                .map(|p| (p - RESUME_REWIND).max(0.0))
        } else {
            None
        };

        let result = {
            let mpv = self.mpv.as_ref().unwrap();
            // Devam edilecekse, atlama yapılana kadar duraklatılmış başlat
            let _ = mpv.set_property("pause", resume.is_some());
            mpv.command("loadfile", &[path.as_str(), "replace"])
        };

        match result {
            Ok(()) => {
                self.current = Some(idx);
                self.state = PlayState::Loading(Instant::now());
                self.pending_seek = resume;
                self.paused = resume.is_some();
                self.last_pos = resume.unwrap_or(0.0);
                self.last_dur = duration;
                self.last_save = Instant::now();
                self.drag_pos = None;
                self.status = txt("Yükleniyor…", "Loading…").into();
            }
            Err(e) => {
                self.status = txtf!("Dosya yüklenemedi: {e:?}", "Could not load file: {e:?}");
            }
        }
    }

    fn stop(&mut self) {
        self.persist_position();
        self.cmd("stop", &[]);
        self.state = PlayState::Stopped;
        self.pending_seek = None;
        self.paused = false;
        self.last_pos = 0.0;
        self.drag_pos = None;
        self.status = txt("Durduruldu", "Stopped").into();
    }

    fn toggle_pause(&mut self) {
        match self.state {
            PlayState::Stopped => {
                if !self.playlist.is_empty() {
                    let i = self.current.unwrap_or(0);
                    self.play(i);
                }
            }
            _ if self.ended => {
                // Video bitmiş, son karede bekliyor: Oynat baştan başlatır
                self.ended = false;
                self.cmd("seek", &["0", "absolute"]);
                self.set_pause(false);
                self.paused = false;
            }
            _ => {
                let new = !self.paused;
                self.set_pause(new);
                self.paused = new;
                if new {
                    self.persist_position();
                }
            }
        }
    }

    fn seek_to(&mut self, secs: f64) {
        if matches!(self.state, PlayState::Playing) {
            let arg = format!("{secs:.2}");
            self.cmd("seek", &[arg.as_str(), "absolute"]);
            self.last_pos = secs;
        }
    }

    fn seek_relative(&mut self, delta: f64) {
        if matches!(self.state, PlayState::Playing) {
            let arg = format!("{delta:.1}");
            self.cmd("seek", &[arg.as_str(), "relative"]);
        }
    }

    fn next_track(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        let next = match self.current {
            Some(i) if i + 1 < self.playlist.len() => Some(i + 1),
            Some(_) if self.settings.repeat_all => Some(0),
            Some(_) => None,
            None => Some(0),
        };
        match next {
            Some(i) => self.play(i),
            // Listenin sonu: durdurma, oynatıcı penceresi son karede açık kalsın
            None => self.status = txt("Liste bitti", "End of playlist").into(),
        }
    }

    fn previous_track(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        // 3 saniyeden fazla çaldıysa parçayı başa sar
        if matches!(self.state, PlayState::Playing) && self.last_pos > 3.0 {
            self.seek_to(0.0);
            return;
        }
        let prev = match self.current {
            Some(i) if i > 0 => i - 1,
            _ => 0,
        };
        self.play(prev);
    }

    // ---------- periyodik durum okuma ----------

    fn tick(&mut self) {
        self.poll_subtitle_jobs();
        if let Some(msg) = UPDATE_STATUS.lock().ok().and_then(|mut g| g.take()) {
            self.status = msg;
        }
        let s = match &self.mpv {
            Some(m) => Snap::read(m),
            None => return,
        };

        if !matches!(self.state, PlayState::Stopped) {
            self.paused = s.paused;
        }
        // mpv penceresinden ses değiştirilirse arayüze yansıt
        if let Some(v) = s.volume {
            if !self.volume_dragging && (v - self.volume).abs() > 0.5 {
                self.volume = v;
            }
        }

        // Ekran üstü panelden (Lua) gelen komutlar (dosya tabanlı köprü)
        if let Some(c) = read_osc_cmd() {
            if c != self.last_osc_cmd {
                self.last_osc_cmd = c.clone();
                debug_log(&format!("köprü komutu işleniyor: {c:?}"));
                match c.split('#').next().unwrap_or("") {
                    "next" => self.next_track(),
                    "prev" => self.previous_track(),
                    "find_subtitles" => {
                        self.open_dialog(DialogTab::SubSearch);
                        self.start_subtitle_search();
                    }
                    "show_settings" => self.open_dialog(DialogTab::General),
                    "show_subtitle_options" => self.open_dialog(DialogTab::SubStyle),
                    _ => {}
                }
                return; // durum bir sonraki turda yeniden okunur
            }
        }
        if !self.osc_checked && self.created.elapsed() > Duration::from_secs(5) {
            self.osc_checked = true;
            if !osc_ready_path().exists() {
                self.status = txtf!(
                    "Özel kontrol paneli yüklenemedi. Günlük dosyası: {}",
                    "Custom control panel failed to load. Log file: {}",
                    data_dir().join("mpv.log").display()
                );
            }
        }

        match self.state {
            PlayState::Stopped => {}

            PlayState::Loading(since) => {
                let age = since.elapsed();
                if age > LOAD_GRACE && s.time_pos.is_some() {
                    self.state = PlayState::Playing;
                    self.ever_played = true;
                    if let Some(d) = s.duration {
                        self.set_duration(d);
                    }
                    if let Some(p) = self.pending_seek.take() {
                        let arg = format!("{p:.2}");
                        self.cmd("seek", &[arg.as_str(), "absolute"]);
                        self.set_pause(false);
                        self.paused = false;
                        self.last_pos = p;
                        self.status = txtf!("Kaldığı yerden devam ediliyor: {}", "Resuming at {}", fmt_time(p));
                    } else {
                        self.status = txtf!("Çalıyor: {}", "Playing: {}", self.current_title());
                    }
                } else if (age > Duration::from_millis(1500) && s.idle)
                    || age > Duration::from_secs(15)
                {
                    self.state = PlayState::Stopped;
                    self.pending_seek = None;
                    self.status = txt("Dosya açılamadı ya da desteklenmiyor", "File could not be opened or is not supported").into();
                    // Tek dosya modunda liste gizli; hatayı görebilsin diye göster
                    if self.single_file_mode {
                        request_show_window();
                    }
                }
            }

            PlayState::Playing => {
                if s.eof {
                    // Parça sonuna geldi (bir kez işlenir): konumu sil (persist
                    // kuralı sona yakın konumu siler), varsa sıradakine geç.
                    // Sıradaki yoksa mpv son karede duraklamış olarak bekler.
                    if !self.ended {
                        self.ended = true;
                        self.last_pos = self.last_dur.unwrap_or(self.last_pos);
                        self.persist_position();
                        self.next_track();
                    }
                } else if s.idle {
                    // Kullanıcı mpv penceresini kapattı / q'ya bastı
                    self.persist_position();
                    self.state = PlayState::Stopped;
                    self.status = txt("Durduruldu", "Stopped").into();
                } else {
                    // Sondan geri sarıldıysa normal oynatmaya dönülmüş demektir
                    self.ended = false;
                    if let Some(p) = s.time_pos {
                        self.last_pos = p;
                    }
                    if let Some(d) = s.duration {
                        if self.last_dur != Some(d) {
                            self.set_duration(d);
                        }
                    }
                    if !self.paused && self.last_save.elapsed() >= SAVE_INTERVAL {
                        self.persist_position();
                    }
                }
            }
        }

        // Tek dosya modu: kullanıcı liste penceresini hiç açmadıysa, oynatıcı
        // penceresini kapatınca program da kapanır. (Video bitince kapanmaz:
        // mpv son karede bekler.) Yoksa her "Birlikte aç" arkada gizli bir
        // süreç bırakırdı.
        if self.single_file_mode
            && self.ever_played
            && matches!(self.state, PlayState::Stopped)
            && !USER_WANTS_WINDOW.load(AtomicOrdering::SeqCst)
            && self.dialog.is_none()
        {
            debug_log("tek dosya modu: oynatma bitti, program kapanıyor");
            self.save_settings();
            std::process::exit(0);
        }
    }

    // ---------- arayüz ----------

    fn controls_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("controls").show(ctx, |ui| {
            ui.add_space(6.0);

            let active = !matches!(self.state, PlayState::Stopped);
            let total = self.last_dur.or_else(|| self.current_track_duration());

            // Konum çubuğu
            ui.horizontal(|ui| {
                let mut pos = self.drag_pos.unwrap_or(self.last_pos);
                ui.label(fmt_time(pos));

                let max = total.unwrap_or(1.0).max(1.0);
                ui.spacing_mut().slider_width = (ui.available_width() - 80.0).max(50.0);
                let resp = ui.add_enabled(
                    active && total.is_some(),
                    egui::Slider::new(&mut pos, 0.0..=max).show_value(false),
                );

                if resp.dragged() {
                    self.drag_pos = Some(pos);
                }
                if resp.drag_stopped() {
                    self.drag_pos = None;
                    self.seek_to(pos);
                } else if resp.changed() && !resp.dragged() {
                    self.seek_to(pos);
                }
                if resp.has_focus() {
                    resp.surrender_focus();
                }

                ui.label(total.map(fmt_time).unwrap_or_else(|| "--:--".into()));
            });

            // Düğmeler + ses
            ui.horizontal(|ui| {
                if ui.button(txt("Önceki", "Previous")).clicked() {
                    self.previous_track();
                }
                if ui.button("-10 sn").clicked() {
                    self.seek_relative(-10.0);
                }
                let label = if active && !self.paused { txt("Duraklat", "Pause") } else { txt("Oynat", "Play") };
                if ui.button(label).on_hover_text(txt("Boşluk", "Space")).clicked() {
                    self.toggle_pause();
                }
                if ui.button("+10 sn").clicked() {
                    self.seek_relative(10.0);
                }
                if ui.button(txt("Durdur", "Stop")).clicked() {
                    self.stop();
                }
                if ui.button(txt("Sonraki", "Next")).clicked() {
                    self.next_track();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().slider_width = 110.0;
                    let r = ui.add(egui::Slider::new(&mut self.volume, 0.0..=130.0).show_value(false));
                    self.volume_dragging = r.dragged();
                    if r.changed() {
                        let v = self.volume;
                        if let Some(m) = &self.mpv {
                            let _ = m.set_property("volume", v);
                        }
                    }
                    if r.has_focus() {
                        r.surrender_focus();
                    }
                    ui.label(txt("Ses", "Volume"));
                });
            });

            // Seçenekler
            ui.horizontal(|ui| {
                let mut on = self.settings.resume_enabled;
                let resp = ui
                    .checkbox(&mut on, txt("Kaldığım yerden devam et", "Resume where I left off"))
                    .on_hover_text(
                        txt(
                            "Açıkken: 5 dk'dan uzun dosyaların konumu hatırlanır ve son liste uygulama açılınca geri yüklenir.\nKapalıyken: hiçbir şey kaydedilmez, dosyalar baştan başlar.",
                            "When on: positions of files longer than 5 min are remembered and the last playlist is restored on start.\nWhen off: nothing is saved, files start from the beginning.",
                        ),
                    );
                if resp.changed() {
                    self.set_resume_enabled(on);
                }
                if ui.small_button(txt("Kayıtlı konumları sil", "Clear saved positions")).clicked() {
                    self.settings.positions.clear();
                    self.settings.save();
                    self.status = txt("Kayıtlı konumlar silindi", "Saved positions cleared").into();
                }
                ui.separator();
                if ui.checkbox(&mut self.settings.repeat_all, txt("Listeyi tekrarla", "Repeat playlist")).changed() {
                    self.settings.save();
                }
            });

            ui.add_space(2.0);
            ui.label(egui::RichText::new(&self.status).small().weak());
            ui.add_space(4.0);
        });
    }

    fn playlist_panel(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button(txt("⚙ Ayarlar", "⚙ Settings")).clicked() {
                    self.open_settings_popup(ui.ctx());
                }
                ui.separator();
                if ui.button(txt("Dosya ekle", "Add files")).clicked() {
                    self.open_files_dialog();
                }
                if ui.button(txt("Klasör ekle", "Add folder")).clicked() {
                    self.open_folder_dialog();
                }
                if ui.button(txt("Listeyi temizle", "Clear playlist")).clicked() {
                    self.stop();
                    self.playlist.clear();
                    self.current = None;
                    self.save_settings();
                }
                ui.weak(txtf!("{} parça", "{} tracks", self.playlist.len()));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button(txt("Simge durumuna küçült", "Minimize to tray"))
                        .on_hover_text(txt("Pencereyi gizler; sağ altta sistem tepsisinde simge olarak kalır", "Hides the window; it stays as an icon in the system tray"))
                        .clicked()
                    {
                        hide_to_tray();
                    }
                });
            });

            if !self.playlist.is_empty() {
                ui.horizontal(|ui| {
                    ui.weak(txt("Sırala:", "Sort:"));
                    if ui
                        .small_button("A → Z")
                        .on_hover_text(txt("Dosya adına göre (1, 2, 10 doğru sırada)", "By file name (1, 2, 10 in the right order)"))
                        .clicked()
                    {
                        self.reorder(|l| l.sort_by(|a, b| natural_cmp(&a.name(), &b.name())));
                    }
                    if ui.small_button("Z → A").clicked() {
                        self.reorder(|l| l.sort_by(|a, b| natural_cmp(&b.name(), &a.name())));
                    }
                    if ui.small_button(txt("Ters çevir", "Reverse")).clicked() {
                        self.reorder(|l| l.reverse());
                    }
                    if ui.small_button(txt("Karıştır", "Shuffle")).clicked() {
                        self.shuffle_playlist();
                    }
                    ui.weak(txt("   Satırları sürükleyip bırakarak yerini değiştirebilirsiniz", "   Drag and drop rows to reorder"));
                });
            }
            ui.separator();

            if self.playlist.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.weak(txt("Dosya ya da klasörleri buraya sürükleyin veya \"Dosya ekle\"ye tıklayın", "Drop files or folders here, or click \"Add files\""));
                });
                return;
            }

            let mut to_play: Option<usize> = None;
            let mut to_remove: Option<usize> = None;
            let mut to_forget: Option<String> = None;
            let mut to_move: Option<(usize, usize)> = None;

            let mut rects: Vec<egui::Rect> = Vec::new();
            let mut dragging_from: Option<usize> = None;
            let mut drag_stopped_from: Option<usize> = None;

            egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                    for (i, t) in self.playlist.iter().enumerate() {
                        let is_current = self.current == Some(i);
                        let dur = t.duration.map(fmt_time).unwrap_or_else(|| "--:--".into());
                        let prefix = if is_current { "> " } else { "   " };
                        let mark = if self.settings.resume_enabled {
                            self.settings
                                .positions
                                .get(&t.key())
                                .map(|p| txtf!("   (kaldığı yer: {})", "   (resume at: {})", fmt_time(*p)))
                                .unwrap_or_default()
                        } else {
                            String::new()
                        };
                        let text = format!("{}{}. {}   [{}]{}", prefix, i + 1, t.title, dur, mark);

                        let label = ui.selectable_label(is_current, text);
                        // Aynı alanın üstüne tıklama + sürükleme algılayan katman
                        let resp = ui.interact(label.rect, label.id.with("row"), egui::Sense::click_and_drag());
                        rects.push(label.rect);

                        if resp.double_clicked() {
                            to_play = Some(i);
                        }
                        if resp.dragged() {
                            dragging_from = Some(i);
                        }
                        if resp.drag_stopped() {
                            drag_stopped_from = Some(i);
                        }

                        resp.context_menu(|ui| {
                            if ui.button(txt("Başa taşı", "Move to top")).clicked() {
                                to_move = Some((i, 0));
                                ui.close_menu();
                            }
                            if ui.button(txt("Yukarı taşı", "Move up")).clicked() {
                                to_move = Some((i, i.saturating_sub(1)));
                                ui.close_menu();
                            }
                            if ui.button(txt("Aşağı taşı", "Move down")).clicked() {
                                to_move = Some((i, i + 2));
                                ui.close_menu();
                            }
                            if ui.button(txt("Sona taşı", "Move to bottom")).clicked() {
                                to_move = Some((i, usize::MAX));
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button(txt("Listeden kaldır", "Remove from playlist")).clicked() {
                                to_remove = Some(i);
                                ui.close_menu();
                            }
                            if ui.button(txt("Kayıtlı konumu sil", "Clear saved position")).clicked() {
                                to_forget = Some(t.key());
                                ui.close_menu();
                            }
                        });
                    }
                });
            });

            // Sürükleme: imlecin y konumuna göre ekleme noktasını bul
            let pointer = ctx.input(|i| i.pointer.latest_pos());
            let insertion_index = |p: egui::Pos2| -> usize {
                for (j, r) in rects.iter().enumerate() {
                    if p.y < r.center().y {
                        return j;
                    }
                }
                rects.len()
            };

            if let (Some(_), Some(p)) = (dragging_from, pointer) {
                if let (Some(first), Some(last)) = (rects.first(), rects.last()) {
                    let idx = insertion_index(p);
                    let y = if idx < rects.len() { rects[idx].top() } else { last.bottom() };
                    ui.painter().hline(
                        first.x_range(),
                        y,
                        egui::Stroke::new(2.0_f32, RUST_ORANGE),
                    );
                }
            }
            if let (Some(from), Some(p)) = (drag_stopped_from, pointer) {
                to_move = Some((from, insertion_index(p)));
            }

            if let Some(key) = to_forget {
                self.settings.positions.remove(&key);
                self.settings.save();
            }
            if let Some((from, to)) = to_move {
                self.move_track(from, to);
            }
            if let Some(i) = to_remove {
                self.remove_track(i);
            }
            if let Some(i) = to_play {
                self.play(i);
            }
        });
    }

    fn options_tab_about(&mut self, ui: &mut egui::Ui) {
        if self.about_icon.is_none() {
            if let Some((rgba, w, h)) = load_app_icon_rgba(96) {
                let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                self.about_icon = Some(ui.ctx().load_texture("about_icon", img, Default::default()));
            }
        }
        ui.add_space(12.0);
        ui.vertical_centered(|ui| {
            if let Some(tex) = &self.about_icon {
                ui.image((tex.id(), egui::vec2(96.0, 96.0)));
                ui.add_space(8.0);
            }
            ui.heading("Rusty Crab Media Player");
            ui.label(txtf!("Sürüm {}", "Version {}", env!("CARGO_PKG_VERSION")));
            ui.add_space(6.0);
            ui.weak(txt(
                "Rust ile yazılmış, mpv tabanlı video ve müzik oynatıcı",
                "A video and music player written in Rust, powered by mpv",
            ));
            ui.add_space(14.0);
            ui.hyperlink_to("GitHub", ABOUT_REPO_URL);
            ui.hyperlink_to(
                txt("Sürümler ve indirmeler", "Releases and downloads"),
                format!("{ABOUT_REPO_URL}/releases"),
            );
        });
    }

    fn options_tab_keymap(&mut self, ui: &mut egui::Ui) {
        ui.weak(txt(
            "Bu kısayollar oynatma (mpv) penceresinde çalışır. Değiştirmek için \"Değiştir\"e basıp istediğiniz tuşa basın; iptal için Esc.",
            "These shortcuts work in the playback (mpv) window. Click \"Change\" and press the key you want; Esc cancels.",
        ));
        ui.add_space(6.0);

        egui::Grid::new("keymap_grid")
            .num_columns(3)
            .spacing([12.0, 8.0])
            .striped(true)
            .show(ui, |ui| {
                for (id, label_tr, label_en, _default) in KEY_ACTIONS {
                    ui.label(txt(*label_tr, *label_en));

                    let waiting = self.waiting_for_key.as_deref() == Some(*id);
                    let current = keymap_key_for(&self.settings, id).to_string();
                    if waiting {
                        ui.colored_label(RUST_ORANGE, txt("Bir tuşa basın… (Esc: iptal)", "Press a key… (Esc: cancel)"));
                    } else {
                        ui.monospace(current);
                    }

                    ui.horizontal(|ui| {
                        let btn_label = if waiting { txt("İptal", "Cancel") } else { txt("Değiştir", "Change") };
                        if ui.button(btn_label).clicked() {
                            self.waiting_for_key = if waiting { None } else { Some(id.to_string()) };
                        }
                        if ui.small_button(txt("Sıfırla", "Reset")).clicked() {
                            self.waiting_for_key = None;
                            self.set_key(id, None);
                        }
                    });
                    ui.end_row();
                }
            });

        // Aynı tuş birden fazla eyleme atanmışsa uyar
        let mut seen: HashMap<String, Vec<&str>> = HashMap::new();
        for (id, label_tr, label_en, _) in KEY_ACTIONS {
            let key = keymap_key_for(&self.settings, id).to_string();
            seen.entry(key).or_default().push(txt(*label_tr, *label_en));
        }
        let conflicts: Vec<String> = seen
            .into_iter()
            .filter(|(_, labels)| labels.len() > 1)
            .map(|(key, labels)| format!("\"{}\" → {}", key, labels.join(", ")))
            .collect();
        if !conflicts.is_empty() {
            ui.add_space(6.0);
            ui.colored_label(
                RUST_ORANGE,
                txtf!("Aynı tuş birden fazla eyleme atanmış: {}", "Same key assigned to more than one action: {}", conflicts.join(" • ")),
            );
        }
    }

    fn options_tab_subtitles(&mut self, ui: &mut egui::Ui) {
        if ui.button(txt("Altyazı dosyası ekle…", "Add subtitle file…")).clicked() {
            self.add_subtitle_file();
        }
        ui.add_space(10.0);

        ui.strong(txt("Çevrimiçi altyazı (OpenSubtitles)", "Online subtitles (OpenSubtitles)"));
        if ui.button(txt("Çevrimiçi altyazı bul…", "Find subtitles online…")).clicked() {
            self.settings_tab = DialogTab::SubSearch;
            self.start_subtitle_search();
        }
        egui::CollapsingHeader::new(txt("Gelişmiş", "Advanced"))
            .default_open(false)
            .show(ui, |ui| {
                ui.weak(txt("Boş bırakırsan yerleşik anahtar kullanılır. Kendi anahtarını girersen indirme sınırı senin hesabına göre işler.", "Leave empty to use the built-in key. With your own key, download limits follow your account."));
                ui.horizontal(|ui| {
                    ui.label(txt("Özel API anahtarı:", "Custom API key:"));
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.settings.os_api_key)
                                .password(true)
                                .hint_text(txt("yerleşik anahtar", "built-in key"))
                                .desired_width(240.0),
                        )
                        .changed()
                    {
                        self.settings.save();
                    }
                    if ui.small_button(txt("Temizle", "Clear")).clicked() {
                        self.settings.os_api_key.clear();
                        self.settings.save();
                    }
                });
                ui.hyperlink_to(
                    txt("Anahtar almak için: opensubtitles.com/consumers", "Get a key: opensubtitles.com/consumers"),
                    "https://www.opensubtitles.com/en/consumers",
                );
            });
        ui.separator();
        ui.add_space(6.0);

        let mut changed = false;

        ui.label(txt("Boyut", "Size"));
        changed |= ui
            .add(egui::Slider::new(&mut self.settings.sub_scale, 0.5..=2.5).text("x"))
            .changed();

        ui.add_space(6.0);
        changed |= ui.checkbox(&mut self.settings.sub_bg_enabled, txt("Arkaplan kutusu", "Background box")).changed();
        if self.settings.sub_bg_enabled {
            ui.label(txt("Arkaplan şeffaflığı", "Background opacity"));
            changed |= ui
                .add(egui::Slider::new(&mut self.settings.sub_bg_opacity, 0.0..=1.0))
                .changed();
        }

        ui.add_space(6.0);
        ui.label(txt("Yazı rengi", "Text color"));
        let mut color = egui::Color32::from_rgb(
            self.settings.sub_color[0],
            self.settings.sub_color[1],
            self.settings.sub_color[2],
        );
        if ui.color_edit_button_srgba(&mut color).changed() {
            self.settings.sub_color = [color.r(), color.g(), color.b()];
            changed = true;
        }

        if changed {
            self.apply_subtitle_style();
            self.save_settings();
        }
    }
}

impl PlayerApp {
    /// Liste/kontrol penceresinin arayüzü. Oynatma takibi (tick) burada
    /// DEĞİL, arka plan iş parçacığında çalışır (bkz. spawn_watcher), çünkü
    /// pencere gizliyken Windows çizim mesajı göndermez ve bu fonksiyon hiç
    /// çağrılmaz.
    /// Kısayol atama modundaysa basılan tuşu yakalar; moddaysa true döner.
    fn capture_key_if_waiting(&mut self, ctx: &egui::Context) -> bool {
        let Some(action) = self.waiting_for_key.clone() else {
            return false;
        };
            let events = ctx.input(|i| i.events.clone());
            let mut assigned: Option<String> = None;
            for ev in &events {
                match ev {
                    egui::Event::Key { key, pressed: true, .. } => {
                        if *key == egui::Key::Escape {
                            assigned = Some(String::new()); // iptal
                            break;
                        }
                        if let Some(name) = egui_key_to_mpv_name(*key) {
                            assigned = Some(name.to_string());
                            break;
                        }
                    }
                    egui::Event::Text(t) => {
                        if let Some(c) = t.chars().next() {
                            if !c.is_control() {
                                assigned = Some(c.to_uppercase().to_string());
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Some(key) = assigned {
                self.waiting_for_key = None;
                if !key.is_empty() {
                    self.set_key(&action, Some(key));
                }
            }
        true
    }

    fn draw_ui(&mut self, ctx: &egui::Context) {
        ctx.request_repaint_after(Duration::from_millis(150));

        // Ayar penceresi modu: liste çizilmez, sadece ayarlar gösterilir.
        let in_dialog = self.dialog.is_some();
        if in_dialog != self.title_is_dialog || is_en() != self.title_is_en {
            self.title_is_dialog = in_dialog;
            self.title_is_en = is_en();
            let title = if in_dialog {
                txt("Ayarlar — Rusty Crab", "Settings — Rusty Crab")
            } else {
                "Rusty Crab Media Player"
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.to_string()));
        }
        if in_dialog {
            // Pencerenin X'i programı kapatmasın, sadece ayarları kapatsın
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.close_dialog();
                return;
            }
            self.dialog_ui(ctx);
            return;
        }

        // Sürükle-bırak
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            self.add_and_maybe_play(dropped);
        }

        // Kısayol yeniden atama: bir eylem "tuş bekliyor" durumundaysa,
        // sıradaki basılan tuşu/karakteri o eyleme ata.
        if self.capture_key_if_waiting(ctx) {
            // yeni kısayol tuşu bekleniyor; normal kısayollar devre dışı
        } else if ctx.memory(|m| m.focused().is_none()) {
            // Klavye kısayolları (bir düğme/kaydırıcı odaktayken ya da yeni
            // tuş atanırken devre dışı)
            let (space, left, right) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::Space),
                    i.key_pressed(egui::Key::ArrowLeft),
                    i.key_pressed(egui::Key::ArrowRight),
                )
            });
            if space {
                self.toggle_pause();
            }
            if left {
                self.seek_relative(-10.0);
            }
            if right {
                self.seek_relative(10.0);
            }
        }

        self.controls_panel(ctx);
        self.playlist_panel(ctx);
        self.settings_popup(ctx);
    }
}

// ------------------------------------------------------------------
// eframe kabuğu + arka plan takip iş parçacığı
// ------------------------------------------------------------------

/// Tek dosya modunda pencerenin gizli tutulmaya zorlandığı süre. eframe
/// ilk kare çizildikten sonra pencereyi kendisi görünür yapıyor
/// (EpiIntegration::post_rendering -> set_visible(true)); bu süre boyunca
/// pencere görünür olursa tekrar gizlenir.
const STARTUP_HIDE_WINDOW: Duration = Duration::from_secs(5);

fn lock_app(app: &Arc<Mutex<PlayerApp>>) -> std::sync::MutexGuard<'_, PlayerApp> {
    app.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Oynatmayı takip eden iş parçacığı: pencere gizli olsa bile çalışır.
fn spawn_watcher(app: Arc<Mutex<PlayerApp>>, ctx: egui::Context, hide_at_start: bool) {
    std::thread::spawn(move || {
        let started = Instant::now();
        let mut loops: u64 = 0;
        loop {
            std::thread::sleep(Duration::from_millis(100));
            loops += 1;

            // Explorer'dan sonradan açılan dosyalar (0,2 sn'de bir)
            if loops % 2 == 0 {
                let (paths, show) = drain_inbox();
                if !paths.is_empty() {
                    let startup_batch = started.elapsed() < Duration::from_secs(6);
                    lock_app(&app).enqueue_external(paths, startup_batch);
                }
                if show {
                    request_show_window();
                }
            }

            if QUIT_REQUESTED.load(AtomicOrdering::SeqCst) {
                {
                    let mut a = lock_app(&app);
                    a.persist_position();
                    a.save_settings();
                }
                debug_log("tepsiden çıkış");
                std::process::exit(0);
            }

            // Kilit bu blok bitince bırakılır
            {
                let mut a = lock_app(&app);
                a.tick();
            }

            // Pencere API çağrıları kilit dışında yapılır
            if SHOW_REQUESTED.swap(false, AtomicOrdering::SeqCst) {
                show_from_tray();
            }
            if FOCUS_REQUESTED.swap(false, AtomicOrdering::SeqCst) {
                if let Some(h) = main_hwnd() {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h);
                    }
                }
            }
            if hide_at_start
                && !USER_WANTS_WINDOW.load(AtomicOrdering::SeqCst)
                && started.elapsed() < STARTUP_HIDE_WINDOW
                && !DIALOG_OPEN.load(AtomicOrdering::SeqCst)
                && main_window_visible()
            {
                debug_log("watcher: açılışta görünür olan pencere gizleniyor");
                hide_to_tray();
            }

            ctx.request_repaint();
        }
    });
}

struct AppShell {
    app: Arc<Mutex<PlayerApp>>,
    hide_at_start: bool,
    frames: u64,
}

impl eframe::App for AppShell {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frames += 1;
        if self.hide_at_start && !USER_WANTS_WINDOW.load(AtomicOrdering::SeqCst) {
            if self.frames == 1 {
                // İlk kareden sonra eframe pencereyi gösterecek; hemen ikinci
                // bir kare iste ki orada gizleyebilelim (görünme süresi ~1 kare).
                ctx.request_repaint();
            } else if self.frames == 2 {
                debug_log("update: 2. kare, pencere gizleniyor");
                hide_to_tray();
            }
        }
        lock_app(&self.app).draw_ui(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let mut a = lock_app(&self.app);
        a.persist_position();
        a.save_settings();
    }
}

fn main() -> eframe::Result<()> {
    // Kaldırıcı: dosya ilişkilerini temizle ve çık
    if std::env::args().nth(1).as_deref() == Some("--unregister") {
        unregister_open_with();
        return Ok(());
    }
    take_installer_language();
    LANG_EN.store(Settings::load().language == "en", AtomicOrdering::Relaxed);
    // Kurulum: dosya ilişkilerini ve "Varsayılan uygulamalar" kaydını yap ve çık
    if std::env::args().nth(1).as_deref() == Some("--register") {
        register_open_with();
        return Ok(());
    }

    let args: Vec<PathBuf> = std::env::args()
        .skip(1)
        .map(|a| absolutize(PathBuf::from(a)))
        .collect();

    // Program zaten açıksa dosyaları ona ver ve çık (toplu seçim + Enter,
    // ya da çalışırken başka bir video açma)
    if hand_off_to_running_instance(&args) {
        return Ok(());
    }
    // Ana örnek: toplu seçimin diğer dosyaları birkaç yüz ms içinde gelir
    let args = collect_startup_batch(args);
    debug_log(&format!("açılış dosyaları: {}", args.len()));
    let single_file = args.len() == 1;
    // Tam olarak tek bir dosyayla açıldıysa ("Birlikte aç" ile tek dosya,
    // ya da exe'nin üstüne tek dosya sürükleme) liste/kontrol penceresi
    // ilk karede sistem tepsisine gizlenir (bkz. PlayerApp::update).
    // Oynatma mpv'nin kendi penceresinde olur; tepsiden istendiğinde
    // pencere geri getirilebilir.

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([760.0, 520.0])
        .with_min_inner_size([560.0, 340.0])
        .with_title("Rusty Crab Media Player");

    // Pencere/görev çubuğu simgesi (assets/icon.png). 128px yeterince keskin
    // görünür; başarısız olursa (olmamalı) Windows'un varsayılan simgesi kalır.
    if let Some((rgba, width, height)) = load_app_icon_rgba(128) {
        viewport = viewport.with_icon(egui::IconData { rgba, width, height });
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Rusty Crab Media Player",
        options,
        Box::new(move |cc| {
            // Rust turuncusu vurgu rengiyle özel tema
            cc.egui_ctx.set_visuals(rust_theme());

            // Pencerenin ham Windows tanıtıcısını (HWND) sakla; sistem tepsisine
            // gizleme/geri getirme bunu kullanır (bkz. "Sistem tepsisi" bölümü)
            if let Ok(handle) = cc.window_handle() {
                if let raw_window_handle::RawWindowHandle::Win32(h) = handle.as_raw() {
                    let raw_isize: isize = h.hwnd.into();
                    let _ = MAIN_HWND.set(raw_isize);
                    debug_log(&format!("HWND yakalandı: {raw_isize:#x}"));
                } else {
                    debug_log("HWND yakalanamadı: RawWindowHandle Win32 değil");
                }
            } else {
                debug_log("HWND yakalanamadı: cc.window_handle() Err döndü");
            }

            setup_tray_icon();
            register_open_with();

            let app = Arc::new(Mutex::new(PlayerApp::new(args)));
            spawn_watcher(app.clone(), cc.egui_ctx.clone(), single_file);
            spawn_update_check(cc.egui_ctx.clone());
            Ok(Box::new(AppShell {
                app,
                hide_at_start: single_file,
                frames: 0,
            }))
        }),
    )
}

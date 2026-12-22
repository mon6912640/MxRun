use crate::{Arc, Color32, Ordering, egui, exec, icon_source, log_line, pal, us_since_start};
use std::os::windows::ffi::OsStrExt;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::core::PCWSTR;

/// Both the placeholder and the loaded icon occupy this many logical points.
pub(crate) const ICON_SIZE: f32 = 32.0;

// ---------- E3: system icon extraction ----------

fn icon_display_px(pixels_per_point: f32) -> u32 {
    (ICON_SIZE * pixels_per_point).round().clamp(1.0, 256.0) as u32
}

// Keep the detailed small artwork at 100% and use larger sources on HiDPI.
fn icon_source_px(display: u32) -> u32 {
    match display {
        ..=32 => 48,
        33..=48 => 64,
        49..=64 => 96,
        65..=96 => 128,
        _ => 256,
    }
}

/// Shell imaging can run on the warm-up thread, icon worker or test thread.
pub(crate) fn com_init_thread() {
    thread_local! {
        static COM: () = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        };
    }
    COM.with(|_| ());
}

/// Read the shell's icon for `path` at `px` pixels square as premultiplied
/// RGBA. Kept separate from the texture upload so it can be exercised without
/// a GUI (see the tests at the bottom of this file).
pub(crate) fn icon_pixels(path: &std::path::Path, px: u32) -> Option<IconPixels> {
    use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
    };

    com_init_thread();
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        // Debug: UWP app entries (`shell:AppsFolder\<AUMID>`) are the one kind of
        // target with no file behind it, so say out loud how far the shell gets
        // with one.
        let app_entry = path.to_string_lossy().starts_with("shell:AppsFolder");
        let created: windows::core::Result<IShellItemImageFactory> =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None);
        if app_entry && created.is_err() {
            // Worth a line: the app entry failed to resolve, so this row will
            // keep its emoji placeholder.
            crate::log_line(&format!(
                "icons: app entry {:?} not resolvable ({:?})",
                path,
                created.as_ref().err().map(|e| e.code().0)
            ));
        }
        let item = created.ok()?;
        let hbmp: HBITMAP = item
            .GetImage(
                windows::Win32::Foundation::SIZE {
                    cx: px as i32,
                    cy: px as i32,
                },
                SIIGBF_ICONONLY,
            )
            .ok()?;

        let pixels = read_icon_bitmap(hbmp);
        let _ = DeleteObject(hbmp.into());
        pixels
    }
}

// BITMAP.bmHeight does not tell us the row order. Request top-down, 32-bit
// output explicitly. This also handles a DDB with no directly readable bmBits.
fn read_icon_bitmap(hbmp: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<IconPixels> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, GetObjectW,
        ReleaseDC,
    };
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            hbmp.into(),
            size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        )
    };
    let w = bm.bmWidth;
    let h = bm.bmHeight.checked_abs()?;
    if got == 0 || !(1..=1024).contains(&w) || !(1..=1024).contains(&h) {
        return None;
    }
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut data = vec![0u8; (w * h * 4) as usize];
    // SAFETY: the bitmap is live, 32-bit rows need no extra padding and
    // the buffer covers the requested scan lines. Release the DC on error too.
    let lines = unsafe {
        let dc = GetDC(None);
        if dc.is_invalid() {
            return None;
        }
        let lines = GetDIBits(
            dc,
            hbmp,
            0,
            h as u32,
            Some(data.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = ReleaseDC(None, dc);
        lines
    };
    if lines != h {
        return None;
    }
    for pixel in data.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some((w as usize, h as usize, data))
}

type IconPixels = (usize, usize, Vec<u8>);

fn scaled_icon(path: &std::path::Path, display: u32) -> Option<IconPixels> {
    use image::imageops::{FilterType, resize};
    let (w, h, data) =
        icon_pixels(path, icon_source_px(display)).or_else(|| icon_pixels(path, display))?;
    // Filter premultiplied channels together so transparent edges stay clean.
    let src = image::RgbaImage::from_raw(w as u32, h as u32, data)?;
    let mut out = resize(&src, display, display, FilterType::Lanczos3);
    for p in out.pixels_mut() {
        // Lanczos can overshoot along a sharp transparent edge.
        let alpha = p[3];
        for channel in &mut p.0[..3] {
            *channel = (*channel).min(alpha);
        }
    }
    Some((display as usize, display as usize, out.into_raw()))
}

/// Upload the worker's finished, display-sized bitmap.
/// Only called from the UI thread, with pixels prepared by the icon worker.
fn upload_icon(ctx: &egui::Context, key: &str, (w, h, rgba): IconPixels) -> egui::TextureHandle {
    let image = egui::ColorImage::from_rgba_premultiplied([w, h], &rgba);
    ctx.load_texture(format!("icon:{key}"), image, egui::TextureOptions::LINEAR)
}

struct IconJob {
    key: String,
    display: u32,
    generation: u64,
}

/// Shell icons, fetched on demand and kept in a bounded cache.
///
/// Prewarming every icon before the first frame cost ~0.6 s with 59 items and
/// scales linearly, so the window used to appear late and would only get worse
/// as the list grows. Now the row renderer *requests* what it is about to draw;
/// a worker thread does the shell call; the texture is uploaded when the pixels
/// arrive. Two debts paid at once: no startup stall, and a cache that cannot
/// grow without bound (which matters for file-search results later).
pub(crate) struct Icons {
    map: std::collections::HashMap<String, egui::TextureHandle>,
    order: std::collections::VecDeque<String>,
    /// Targets already asked for, so a row does not queue the same fetch twice.
    pending: std::collections::HashSet<String>,
    /// Targets that produced nothing (URLs, builtin verbs) — never ask again.
    missing: std::collections::HashSet<String>,
    display: u32,
    generation: Arc<std::sync::atomic::AtomicU64>,
    request: std::sync::mpsc::Sender<IconJob>,
    done: std::sync::mpsc::Receiver<(IconJob, Option<IconPixels>)>,
    hits: u64,
    misses: u64,
    /// One log line telling us how long the first icon took to arrive.
    first_logged: bool,
    /// …and one telling us the queue has drained.
    drained_logged: bool,
}

/// How many icons to keep. Visible rows are at most 8, so a few hundred covers
/// everything a session realistically scrolls through.
const ICON_CACHE_CAP: usize = 256;

impl Icons {
    pub(crate) fn new(ctx: &egui::Context) -> Self {
        let (request, jobs) = std::sync::mpsc::channel();
        let (results, done) = std::sync::mpsc::channel();
        let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
        spawn_icon_worker(ctx.clone(), jobs, results, generation.clone());
        Self {
            display: icon_display_px(ctx.pixels_per_point()),
            generation,
            map: std::collections::HashMap::new(),
            order: std::collections::VecDeque::new(),
            pending: std::collections::HashSet::new(),
            missing: std::collections::HashSet::new(),
            request,
            done,
            hits: 0,
            misses: 0,
            first_logged: false,
            drained_logged: false,
        }
    }

    /// The texture for `key`, queueing a fetch the first time it is asked for.
    pub(crate) fn get(&mut self, key: &str) -> Option<egui::TextureHandle> {
        if let Some(tex) = self.map.get(key) {
            self.hits += 1;
            return Some(tex.clone());
        }
        self.misses += 1;
        if !self.pending.contains(key) && !self.missing.contains(key) {
            let job = IconJob {
                key: key.to_owned(),
                display: self.display,
                generation: self.generation.load(Ordering::Relaxed),
            };
            if self.request.send(job).is_ok() {
                self.pending.insert(key.to_string());
            }
        }
        None
    }

    pub(crate) fn invalidate(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.map.clear();
        self.order.clear();
        self.missing.clear();
        self.pending.clear();
    }

    /// Upload whatever the worker finished since the last frame.
    pub(crate) fn drain(&mut self, ctx: &egui::Context) {
        let display = icon_display_px(ctx.pixels_per_point());
        if display != self.display {
            self.display = display;
            self.invalidate();
        }
        while let Ok((job, pixels)) = self.done.try_recv() {
            if job.generation != self.generation.load(Ordering::Relaxed) {
                continue;
            }
            let key = job.key;
            self.pending.remove(&key);
            match pixels {
                Some(px) => {
                    let tex = upload_icon(ctx, &key, px);
                    self.map.insert(key.clone(), tex);
                    self.order.push_back(key);
                    while self.order.len() > ICON_CACHE_CAP {
                        if let Some(old) = self.order.pop_front() {
                            self.map.remove(&old);
                        }
                    }
                    if !self.first_logged {
                        self.first_logged = true;
                        log_line(&format!(
                            "icons: first ready at {}us (cache={})",
                            us_since_start(),
                            self.len()
                        ));
                    }
                }
                None => {
                    // URLs and builtin verbs have no shell icon: remember that,
                    // so every repaint does not re-queue them.
                    self.missing.insert(key);
                }
            }
        }
        // One line per session telling us the worker has caught up — the cheap
        // way to see that on-demand loading really delivered.
        if self.first_logged && !self.drained_logged && self.pending.is_empty() {
            self.drained_logged = true;
            log_line(&format!(
                "icons: worker idle at {}us (cache={} missing={})",
                us_since_start(),
                self.map.len(),
                self.missing.len()
            ));
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

/// One thread, one COM apartment, shell calls only — never blocks the UI.
fn spawn_icon_worker(
    ctx: egui::Context,
    jobs: std::sync::mpsc::Receiver<IconJob>,
    results: std::sync::mpsc::Sender<(IconJob, Option<IconPixels>)>,
    generation: Arc<std::sync::atomic::AtomicU64>,
) {
    std::thread::spawn(move || {
        com_init_thread();
        let mut first = true;
        while let Ok(job) = jobs.recv() {
            if job.generation != generation.load(Ordering::Relaxed) {
                continue;
            }
            let started = std::time::Instant::now();
            // Targets carry %VAR% as often as not (`%WINDIR%`, `%PROGRAMFILES%`).
            let expanded = exec::expand_env(&job.key);
            let pixels = icon_source(&expanded).and_then(|src| scaled_icon(&src, job.display));
            if first {
                // The very first shell icon call is what costs: it initialises
                // the shell imaging machinery. Worth knowing when tuning start-up.
                first = false;
                log_line(&format!(
                    "icons: worker first fetch took {}ms (at {}us)",
                    started.elapsed().as_millis(),
                    us_since_start()
                ));
            }
            if results.send((job, pixels)).is_err() {
                break; // UI gone
            }
            // Wake the UI so the icon appears as soon as it exists.
            ctx.request_repaint();
        }
    });
}

/// Keep text in place while loading. Snap the texture to the physical pixel
/// grid even at fractional Windows scaling so the GPU need not resample it.
pub(crate) fn paint_row_icon(
    ui: &mut egui::Ui,
    icon: Option<&egui::TextureHandle>,
    category: &str,
) {
    use egui::{Rect, Stroke, StrokeKind, pos2, vec2};
    let (slot, _) = ui.allocate_exact_size(egui::Vec2::splat(ICON_SIZE), egui::Sense::hover());
    let painter = ui.painter();
    if let Some(icon) = icon {
        let scale = ui.ctx().pixels_per_point();
        let min = pos2((slot.left() * scale).round(), (slot.top() * scale).round()) / scale;
        let rect = Rect::from_min_size(min, icon.size_vec2() / scale);
        painter.image(
            icon.id(),
            rect,
            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
            Color32::WHITE,
        );
        return;
    }

    let center = slot.center();
    let stroke = Stroke::new(1.6, pal().text_dim);
    let at = |x, y| center + vec2(x, y);
    let line = |a, b| painter.line_segment([a, b], stroke);
    let outline =
        |a, b| painter.rect_stroke(Rect::from_min_max(a, b), 2, stroke, StrokeKind::Inside);
    match category {
        "网址" => {
            painter.circle_stroke(center, 10., stroke);
            painter.add(egui::Shape::ellipse_stroke(center, vec2(4.5, 10.), stroke));
            line(at(-10., 0.), at(10., 0.));
        }
        "目录" | "文件夹" | "定位" => {
            outline(at(-11., -6.), at(11., 9.));
            line(at(-10., -6.), at(-10., -9.));
            line(at(-10., -9.), at(-3., -9.));
            line(at(-3., -9.), at(0., -6.));
        }
        "文件" | "复制" => {
            outline(at(-8., -11.), at(8., 11.));
            line(at(-4., -3.), at(4., -3.));
            line(at(-4., 2.), at(2., 2.));
        }
        "命令" => {
            outline(at(-12., -9.), at(12., 9.));
            line(at(-7., -4.), at(-3., 0.));
            line(at(-3., 0.), at(-7., 4.));
            line(at(0., 4.), at(6., 4.));
        }
        _ => {
            for x in [-10., 2.] {
                for y in [-10., 2.] {
                    outline(at(x, y), at(x + 8., y + 8.));
                }
            }
        }
    }
}

// ---------- the app mark ----------
//
// The same icon reaches the user through four surfaces, and each one wants a
// different shape of the data (2026-10-17, artwork by 豆包):
//
//   1. the **exe resource** — Explorer, shortcuts, 发送到, the 属性 dialog. Baked
//      into the binary at build time (`resources/mxrun.rc` + `icon/mxrun.ico`, see
//      build.rs), and the only surface that exists while MxRun is not running.
//   2. the **window icon** — taskbar button and Alt+Tab. eframe sets both
//      `ICON_BIG` and `ICON_SMALL` for us, but only from
//      `ViewportBuilder::with_icon`; with no icon it installs *the egui logo*.
//   3. the **tray icon** — Explorer asks for `SM_CXSMICON` pixels (16/20/24/32 at
//      100/125/150/200% DPI) and resamples whatever it is handed, so the bitmaps
//      are pre-rendered per size instead of one 32px blob (that was the old blue
//      disc).
//   4. the **settings page**, where the mark sits next to the version.
//
// All of them are raw RGBA from `tools/derive-icon-assets.py`, not PNG: no decoder
// on the startup path, and `include_bytes!` costs nothing until the bytes are used.

/// 256×256: eframe Lanczos-scales it down to `SM_CXICON` / `SM_CXSMICON`, so the
/// source has to be large. 262 KB of `.rodata` is the price of a crisp taskbar.
const ICON_WINDOW_256: &[u8] = include_bytes!("../assets/window-256.rgba");
/// Tray bitmaps, one per Windows small-icon size (`SM_CXSMICON`).
const ICON_TRAY: &[(u32, &[u8])] = &[
    (16, include_bytes!("../assets/tray-16.rgba")),
    (20, include_bytes!("../assets/tray-20.rgba")),
    (24, include_bytes!("../assets/tray-24.rgba")),
    (32, include_bytes!("../assets/tray-32.rgba")),
    (48, include_bytes!("../assets/tray-48.rgba")),
];
/// 64×64 for the settings page (draws at ~30pt, so 64 covers 200% scaling).
pub(crate) const ICON_LOGO_64: &[u8] = include_bytes!("../assets/logo-64.rgba");

pub(crate) fn window_icon() -> Arc<egui::IconData> {
    Arc::new(egui::IconData {
        rgba: ICON_WINDOW_256.to_vec(),
        width: 256,
        height: 256,
    })
}

/// The notification-area icon, at the pixel size Windows itself uses.
pub(crate) fn build_tray_icon() -> tray_icon::Icon {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    // SAFETY: reads a system constant; no side effects, no handle.
    let want = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
    let (size, rgba) = ICON_TRAY
        .iter()
        .min_by_key(|(size, _)| (*size as i32 - want as i32).abs())
        .copied()
        .expect("ICON_TRAY is never empty");
    if rgba.len() != (size * size * 4) as usize {
        // A mis-derived asset should not take the tray down with it.
        return tray_icon::Icon::from_rgba(vec![0u8; 16 * 16 * 4], 16, 16)
            .expect("16x16 blank icon");
    }
    tray_icon::Icon::from_rgba(rgba.to_vec(), size, size).expect("invalid tray icon")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icon_sizes_follow_monitor_scale() {
        for (scale, display, source) in
            [(1.0, 32, 48), (1.25, 40, 64), (1.5, 48, 64), (2.0, 64, 96)]
        {
            assert_eq!(icon_display_px(scale), display);
            assert_eq!(icon_source_px(display), source);
        }
    }

    #[test]
    fn stale_icon_reply_cannot_replace_a_new_request() {
        let ctx = egui::Context::default();
        let mut icons = Icons::new(&ctx);
        let (tx, rx) = std::sync::mpsc::channel();
        icons.done = rx;
        let key = "test".to_string();
        let previous = IconJob {
            key: key.clone(),
            display: icons.display,
            generation: icons.generation.load(Ordering::Relaxed),
        };
        icons.pending.insert(key.clone());
        icons.display *= 2;
        icons.drain(&ctx);
        assert!(icons.pending.is_empty());
        icons.pending.insert(key.clone());
        tx.send((previous, None)).unwrap();
        icons.drain(&ctx);
        assert!(icons.pending.contains(&key));
        assert!(!icons.missing.contains(&key));
    }

    /// The shell must actually hand back pixels for the item kinds a launcher
    /// shows. (x86/x64 System32 is redirected for 32-bit builds, which these
    /// are not; the paths below are the 64-bit ones.)
    ///
    /// **`#[ignore]` on purpose** (2026-09-19): this is the only test that drives
    /// real shell imaging + GDI, and once in ~15 parallel runs the test process
    /// died with `STATUS_HEAP_CORRUPTION` right after it. The attribution is
    /// inferred from that (it is the only test doing such work), not proven — but
    /// a rare crash inside the suite would poison every later "96 passed", so it
    /// runs on demand instead:
    ///
    /// ```text
    /// cargo test -- --ignored icon_pixels
    /// ```
    #[test]
    #[ignore = "real shell/GDI work: run explicitly (see the doc comment)"]
    fn icon_pixels_works_for_real_targets() {
        // Own .bat rather than a system script: which ones ship varies by
        // Windows build and localization.
        let bat = std::env::temp_dir().join("mxrun-icon-test.bat");
        std::fs::write(&bat, "@echo off\r\necho mxrun icon test\r\n").expect("write test .bat");

        let mut required = vec![
            ("exe/abs", r"C:\Windows\System32\notepad.exe".to_string()),
            ("exe/PATH", "cmd.exe".to_string()),
            ("dir", r"C:\Windows".to_string()),
            ("bat", bat.to_string_lossy().into_owned()),
        ];
        // Optional, because the harness has to create it: a real .lnk.
        if let Some(p) = std::env::var_os("MXRUN_TEST_LNK") {
            required.push(("lnk", p.to_string_lossy().into_owned()));
        }

        let mut checked = Vec::new();
        for (label, target) in &required {
            let src = icon_source(target).unwrap_or_else(|| panic!("{label}: no source"));
            let (w, h, rgba) = icon_pixels(&src, 48)
                .unwrap_or_else(|| panic!("{label}: shell returned no image for {src:?}"));
            assert_eq!(rgba.len(), w * h * 4, "{label}: pixel buffer size");
            assert_eq!((w, h), (48, 48), "{label}: requested size not honoured");
            // An all-transparent icon means we read the wrong memory.
            assert!(
                rgba.chunks(4).any(|p| p[3] > 0),
                "{label}: icon is entirely transparent"
            );
            checked.push(*label);
        }
        // The upper white bar of the MxRun logo distinguishes top from bottom.
        // Supply the built EXE to exercise both embedded ICO and GDI decoding.
        if let Some(exe) = std::env::var_os("MXRUN_TEST_ICON_EXE") {
            for display in [32, 40, 48, 64] {
                let (w, h, pixels) = scaled_icon(std::path::Path::new(&exe), display).unwrap();
                assert_eq!((w as u32, h as u32), (display, display));
                let (top, bottom) = pixels.split_at(pixels.len() / 2);
                let white = |data: &[u8]| {
                    data.chunks_exact(4)
                        .filter(|p| p[0] > 200 && p[1] > 200 && p[2] > 200)
                        .count()
                };
                assert!(white(top) > white(bottom), "{display}px: upside down");
                assert!(
                    pixels
                        .chunks_exact(4)
                        .all(|p| p[..3].iter().all(|c| *c <= p[3]))
                );
            }
        }
        println!("verified icon types: {checked:?}");
    }
}

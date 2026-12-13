//! Windows system file-type icon lookup with in-memory extension/folder caching (`WP20`).
//!
//! Uses `SHGetFileInfoW` with `SHGFI_USEFILEATTRIBUTES` so icons come solely from the shell's
//! registered type associations without accessing workspace disk files (zero risk of following links
//! or touching `.LADONignore` targets). Pure pixel/key/cache logic runs cleanly on every target so
//! `ui-prototype` tests and coverage do not require Slint.

use std::{collections::HashMap, path::Path};

/// Straight non-premultiplied RGBA8 icon bitmap cached across folder rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconPixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Cache key distinguishing directories from extension groups (`""` for extensionless files).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IconKey {
    Directory,
    Extension(String),
}

impl IconKey {
    /// Derives the cache key for one file-list row without disk inspection.
    pub fn from_entry(name: &str, is_directory: bool) -> Self {
        if is_directory {
            return Self::Directory;
        }
        let ext = Path::new(name)
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        Self::Extension(ext)
    }

    /// Dummy synthetic filename and Win32 attributes passed to `SHGetFileInfoW`.
    pub fn shell_probe(&self) -> (String, u32) {
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
        const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
        match self {
            Self::Directory => ("folder".to_string(), FILE_ATTRIBUTE_DIRECTORY),
            Self::Extension(ext) if ext.is_empty() => {
                ("file".to_string(), FILE_ATTRIBUTE_NORMAL)
            }
            Self::Extension(ext) => (format!("file.{ext}"), FILE_ATTRIBUTE_NORMAL),
        }
    }
}

/// Abstracts system shell icon extraction for pure unit testing of caching and fallback.
pub trait IconLookup {
    fn fetch(&self, key: &IconKey) -> Option<IconPixels>;
}

/// Real OS icon fetcher (Windows Shell on Windows, empty stub elsewhere).
#[derive(Debug, Default, Copy, Clone)]
pub struct SystemIconLookup;

impl IconLookup for SystemIconLookup {
    fn fetch(&self, key: &IconKey) -> Option<IconPixels> {
        system_fetch_icon(key)
    }
}

/// Per-session cache mapping `IconKey` -> optional decoded bitmap (misses are also cached so unknown
/// or broken extensions do not re-query Shell on every folder refresh).
#[derive(Debug, Default)]
pub struct IconCache {
    entries: HashMap<IconKey, Option<IconPixels>>,
}

impl IconCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns a cached bitmap for `(name, is_directory)` or queries `SystemIconLookup` once.
    pub fn get_or_fetch(&mut self, name: &str, is_directory: bool) -> Option<&IconPixels> {
        self.get_or_fetch_with(name, is_directory, &SystemIconLookup)
    }

    /// Deterministic testable lookup accepting a custom [`IconLookup`].
    pub fn get_or_fetch_with<L: IconLookup>(
        &mut self,
        name: &str,
        is_directory: bool,
        lookup: &L,
    ) -> Option<&IconPixels> {
        let key = IconKey::from_entry(name, is_directory);
        self.entries
            .entry(key.clone())
            .or_insert_with(|| lookup.fetch(&key))
            .as_ref()
    }
}

/// Converts Windows BGRA DIB pixels to non-premultiplied RGBA8.
///
/// When all alpha bytes in the 32-bit DIB are zero (legacy 1-bit `hbm_mask` icons), opacity is
/// recovered from `and_mask` (`0` = opaque pixel, `1` = transparent pixel) if available, or treated
/// as opaque otherwise. When the bitmap carries premultiplied alpha (`premultiplied == true`), RGB
/// channels are un-premultiplied cleanly back to straight RGBA8.
pub fn bgra_to_rgba(
    bgra: &[u8],
    width: u32,
    height: u32,
    premultiplied: bool,
    and_mask_1bpp: Option<(&[u8], usize)>,
) -> Vec<u8> {
    let pixel_count = (width as usize).saturating_mul(height as usize);
    let expected = pixel_count.saturating_mul(4);
    if bgra.len() < expected || pixel_count == 0 {
        return Vec::new();
    }
    let slice = &bgra[..expected];
    let has_alpha = slice.chunks_exact(4).any(|px| px[3] != 0);

    let mut out = Vec::with_capacity(expected);
    for (idx, px) in slice.chunks_exact(4).enumerate() {
        let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
        if has_alpha {
            if premultiplied && a > 0 && a < 255 {
                let unp = |c: u8| -> u8 {
                    (((c as u16) * 255 + (a as u16) / 2) / (a as u16)).min(255) as u8
                };
                out.extend_from_slice(&[unp(r), unp(g), unp(b), a]);
            } else if premultiplied && a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                out.extend_from_slice(&[r, g, b, a]);
            }
        } else {
            let opaque = match and_mask_1bpp {
                Some((mask, stride)) => {
                    let x = idx % (width as usize);
                    let y = idx / (width as usize);
                    let byte_idx = y * stride + (x / 8);
                    let bit = 7 - (x % 8);
                    mask.get(byte_idx)
                        .map(|byte| ((byte >> bit) & 1) == 0)
                        .unwrap_or(true)
                }
                None => true,
            };
            let alpha = if opaque { 255 } else { 0 };
            out.extend_from_slice(&[r, g, b, alpha]);
        }
    }
    out
}

#[cfg(windows)]
fn system_fetch_icon(key: &IconKey) -> Option<IconPixels> {
    win_ffi::fetch_shell_icon(key)
}

#[cfg(not(windows))]
fn system_fetch_icon(_key: &IconKey) -> Option<IconPixels> {
    None
}

#[cfg(windows)]
mod win_ffi {
    use super::{bgra_to_rgba, IconKey, IconPixels};
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};

    const SHGFI_ICON: u32 = 0x0000_0100;
    const SHGFI_SMALLICON: u32 = 0x0000_0001;
    const SHGFI_USEFILEATTRIBUTES: u32 = 0x0000_0010;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const RPC_E_CHANGED_MODE: i32 = -2147417850_i32; // 0x80010106

    #[repr(C)]
    struct ShFileInfoW {
        h_icon: isize,
        i_icon: i32,
        dw_attributes: u32,
        sz_display_name: [u16; 260],
        sz_type_name: [u16; 80],
    }

    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: isize,
        hbm_color: isize,
    }

    #[repr(C)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut c_void,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 3],
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetFileInfoW(
            psz_path: *const u16,
            dw_file_attributes: u32,
            psfi: *mut ShFileInfoW,
            cb_file_info: u32,
            u_flags: u32,
        ) -> usize;
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
    }

    #[link(name = "user32")]
    extern "system" {
        fn DestroyIcon(h_icon: isize) -> i32;
        fn GetIconInfo(h_icon: isize, piconinfo: *mut IconInfo) -> i32;
        fn GetDC(hwnd: isize) -> isize;
        fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn GetObjectW(h: isize, c: i32, pv: *mut c_void) -> i32;
        fn GetDIBits(
            hdc: isize,
            hbm: isize,
            start: u32,
            c_lines: u32,
            lpv_bits: *mut c_void,
            lpbmi: *mut BitmapInfo,
            usage: u32,
        ) -> i32;
        fn DeleteObject(ho: isize) -> i32;
    }

    struct ComGuard(bool);
    impl ComGuard {
        fn enter() -> Self {
            let hr = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED) };
            // `0` (`S_OK`) and `1` (`S_FALSE`) incremented COM refcount; `RPC_E_CHANGED_MODE` did not.
            Self(hr == 0 || hr == 1 || (hr >= 0 && hr != RPC_E_CHANGED_MODE))
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct IconGuard(isize);
    impl Drop for IconGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { DestroyIcon(self.0) };
            }
        }
    }

    struct GdiObjGuard(isize);
    impl Drop for GdiObjGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { DeleteObject(self.0) };
            }
        }
    }

    struct DcGuard(isize);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { ReleaseDC(0, self.0) };
            }
        }
    }

    fn extract_mask_bits(hdc: isize, hbm_mask: isize, width: i32, height: i32) -> Option<(Vec<u8>, usize)> {
        if hbm_mask == 0 || width <= 0 || height <= 0 {
            return None;
        }
        // Monochrome masks align scanlines to 32-bit DWORD boundaries (`((w + 31) / 32) * 4`).
        let stride = (((width as usize) + 31) / 32) * 4;
        let mut bi: BitmapInfo = unsafe { zeroed() };
        bi.bmi_header.bi_size = size_of::<BitmapInfoHeader>() as u32;
        bi.bmi_header.bi_width = width;
        bi.bmi_header.bi_height = -height;
        bi.bmi_header.bi_planes = 1;
        bi.bmi_header.bi_bit_count = 1;
        bi.bmi_header.bi_compression = BI_RGB;
        let mut buf = vec![0u8; stride * (height as usize)];
        let lines = unsafe {
            GetDIBits(
                hdc,
                hbm_mask,
                0,
                height as u32,
                buf.as_mut_ptr().cast(),
                &mut bi,
                DIB_RGB_COLORS,
            )
        };
        if lines > 0 {
            Some((buf, stride))
        } else {
            None
        }
    }

    pub(super) fn fetch_shell_icon(key: &IconKey) -> Option<IconPixels> {
        let _com = ComGuard::enter();
        let (probe, attrs) = key.shell_probe();
        let wide: Vec<u16> = probe.encode_utf16().chain(std::iter::once(0)).collect();
        let mut info: ShFileInfoW = unsafe { zeroed() };
        let res = unsafe {
            SHGetFileInfoW(
                wide.as_ptr(),
                attrs,
                &mut info,
                size_of::<ShFileInfoW>() as u32,
                SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
            )
        };
        if res == 0 || info.h_icon == 0 {
            return None;
        }
        let icon = IconGuard(info.h_icon);

        let mut icon_info: IconInfo = unsafe { zeroed() };
        if unsafe { GetIconInfo(icon.0, &mut icon_info) } == 0 {
            return None;
        }
        let mask_guard = GdiObjGuard(icon_info.hbm_mask);
        let color_guard = GdiObjGuard(icon_info.hbm_color);

        let target_bm = if color_guard.0 != 0 {
            color_guard.0
        } else {
            mask_guard.0
        };
        if target_bm == 0 {
            return None;
        }

        let mut bm: Bitmap = unsafe { zeroed() };
        if unsafe { GetObjectW(target_bm, size_of::<Bitmap>() as i32, (&mut bm as *mut Bitmap).cast()) } == 0 {
            return None;
        }
        let width = bm.bm_width;
        let height = if color_guard.0 != 0 {
            bm.bm_height.abs()
        } else {
            (bm.bm_height.abs()) / 2
        };
        if width <= 0 || height <= 0 || width > 256 || height > 256 {
            return None;
        }

        let hdc = DcGuard(unsafe { GetDC(0) });
        if hdc.0 == 0 {
            return None;
        }

        let mut bi: BitmapInfo = unsafe { zeroed() };
        bi.bmi_header.bi_size = size_of::<BitmapInfoHeader>() as u32;
        bi.bmi_header.bi_width = width;
        bi.bmi_header.bi_height = -height;
        bi.bmi_header.bi_planes = 1;
        bi.bmi_header.bi_bit_count = 32;
        bi.bmi_header.bi_compression = BI_RGB;

        let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
        let lines = unsafe {
            GetDIBits(
                hdc.0,
                target_bm,
                0,
                height as u32,
                bgra.as_mut_ptr().cast(),
                &mut bi,
                DIB_RGB_COLORS,
            )
        };
        if lines == 0 {
            return None;
        }

        let mask = extract_mask_bits(hdc.0, mask_guard.0, width, height);
        let rgba = bgra_to_rgba(
            &bgra,
            width as u32,
            height as u32,
            false,
            mask.as_ref().map(|(b, s)| (b.as_slice(), *s)),
        );
        if rgba.is_empty() {
            return None;
        }
        Some(IconPixels {
            width: width as u32,
            height: height as u32,
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct CountingLookup {
        calls: Cell<usize>,
        result: Option<IconPixels>,
    }

    impl IconLookup for CountingLookup {
        fn fetch(&self, _key: &IconKey) -> Option<IconPixels> {
            self.calls.set(self.calls.get() + 1);
            self.result.clone()
        }
    }

    #[test]
    fn tc1004_icon_key_normalization_and_probe() {
        assert_eq!(IconKey::from_entry("docs", true), IconKey::Directory);
        assert_eq!(IconKey::from_entry("a.MD", false), IconKey::Extension("md".into()));
        assert_eq!(
            IconKey::from_entry(".LADONignore", false),
            IconKey::Extension(String::new())
        );
        assert_eq!(
            IconKey::from_entry("README", false),
            IconKey::Extension(String::new())
        );

        let (dir_p, dir_attr) = IconKey::Directory.shell_probe();
        assert_eq!(dir_p, "folder");
        assert_eq!(dir_attr, 0x10);

        let (noext_p, noext_attr) = IconKey::Extension(String::new()).shell_probe();
        assert_eq!(noext_p, "file");
        assert_eq!(noext_attr, 0x80);

        let (ext_p, ext_attr) = IconKey::Extension("txt".into()).shell_probe();
        assert_eq!(ext_p, "file.txt");
        assert_eq!(ext_attr, 0x80);
    }

    #[test]
    fn tc1005_cache_hits_and_caches_negative_misses() {
        let mut cache = IconCache::new();
        assert!(cache.is_empty());

        let sample = IconPixels {
            width: 2,
            height: 2,
            rgba: vec![255; 16],
        };
        let lookup = CountingLookup {
            calls: Cell::new(0),
            result: Some(sample.clone()),
        };

        assert_eq!(cache.get_or_fetch_with("one.MD", false, &lookup), Some(&sample));
        assert_eq!(cache.get_or_fetch_with("two.md", false, &lookup), Some(&sample));
        assert_eq!(lookup.calls.get(), 1, "case-folded extension must hit cache");
        assert_eq!(cache.len(), 1);

        let miss_lookup = CountingLookup {
            calls: Cell::new(0),
            result: None,
        };
        assert!(cache.get_or_fetch_with("none.xyz", false, &miss_lookup).is_none());
        assert!(cache.get_or_fetch_with("other.xyz", false, &miss_lookup).is_none());
        assert_eq!(miss_lookup.calls.get(), 1, "negative miss must also be cached");

        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn tc1006_bgra_to_rgba_straight_premultiplied_and_mask_fallback() {
        // Straight alpha preserved directly with B/R swap.
        let straight = bgra_to_rgba(&[10, 20, 30, 128], 1, 1, false, None);
        assert_eq!(straight, vec![30, 20, 10, 128]);

        // Premultiplied RGB recovers straight channels safely.
        let premult = bgra_to_rgba(&[64, 32, 128, 128, 0, 0, 0, 0], 2, 1, true, None);
        assert_eq!(&premult[0..4], &[255, 64, 128, 128]);
        assert_eq!(&premult[4..8], &[0, 0, 0, 0]);

        // Zero-alpha DIB uses 1bpp AND mask (`0` bit -> opaque, `1` bit -> transparent).
        let zero_alpha = vec![1, 2, 3, 0, 4, 5, 6, 0];
        let mask = [0b0100_0000_u8]; // pixel 0 bit=0 (opaque), pixel 1 bit=1 (transparent)
        let masked = bgra_to_rgba(&zero_alpha, 2, 1, false, Some((&mask, 4)));
        assert_eq!(masked, vec![3, 2, 1, 255, 6, 5, 4, 0]);

        // Zero-alpha without mask falls back to opaque.
        let opaque = bgra_to_rgba(&[9, 8, 7, 0], 1, 1, false, None);
        assert_eq!(opaque, vec![7, 8, 9, 255]);

        // Short/empty buffers return empty without panicking.
        assert!(bgra_to_rgba(&[], 4, 4, false, None).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn tc1007_windows_shell_returns_non_empty_icons_for_standard_types() {
        let mut cache = IconCache::new();
        for (name, is_dir) in [
            ("docs", true),
            ("notes.md", false),
            ("readme.txt", false),
            ("ladon.exe", false),
            ("unknown.ladon_unknown_ext_99", false),
        ] {
            let icon = cache
                .get_or_fetch(name, is_dir)
                .unwrap_or_else(|| panic!("expected shell icon for {name} (is_dir={is_dir})"));
            assert!(icon.width >= 16 && icon.height >= 16, "unexpected dims {:?}", (icon.width, icon.height));
            assert_eq!(icon.rgba.len(), (icon.width as usize) * (icon.height as usize) * 4);
        }
        assert_eq!(cache.len(), 5);
        // Repeat lookup hits cache cleanly.
        assert!(cache.get_or_fetch("other.MD", false).is_some());
        assert_eq!(cache.len(), 5);
    }

    #[cfg(not(windows))]
    #[test]
    fn tc1008_non_windows_stub_returns_none() {
        let mut cache = IconCache::new();
        assert!(cache.get_or_fetch("a.md", false).is_none());
    }
}

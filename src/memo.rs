//! 备忘录：岛上的「备忘录」页。可以随手写字，也可以直接粘贴截图。
//!
//! - 内容保存在本机 `memo.json`，图片放在同目录的 `memo/` 下，不联网。
//! - 文字停顿片刻自动保存；贴图、删图立即保存。
//! - 截图可以「存置物架」：另存一份放进置物架，之后删除备忘录里的图片不影响它。
//! - 剪贴板里只有图片时 egui 不会产生按键事件，所以页面打开期间定时查看 Ctrl+V。

use eframe::egui::{self, Color32, Pos2, Rect, Vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::app::{App, Cmd, Env, MEMO_PAGE};
use crate::paint::{self, capsule, Card, H};
use crate::theme::{self, size, W};

/// 备忘录页的高度（比普通页高一些，放得下文字和截图缩略图）。
pub const MEMO_H: f32 = 236.0;
pub const MAX_TEXT_CHARS: usize = 20_000;
pub const MAX_IMAGES: usize = 24;
/// 每页最多显示几张截图缩略图。
const THUMBS: usize = 4;
/// 文字改动后多久自动落盘（秒）。
const SAVE_DELAY: f64 = 0.6;
/// 页面打开时多久检查一次「按下 Ctrl+V」（秒）。
const PASTE_POLL: f64 = 0.12;
const MEMO_CARD_H: f32 = MEMO_H - 44.0;

/// 备忘页正文区域（页面本地坐标），滚轮落在这里时只滚动正文、不翻页。
pub(crate) const MEMO_AREA: Rect = Rect::from_min_max(Pos2::new(12.0, 34.0), Pos2::new(407.0, 34.0 + MEMO_CARD_H));

#[derive(Default)]
pub struct Memo {
    pub text: String,
    /// 图片文件名（相对 `memo/` 目录），不含路径。
    pub images: Vec<String>,
    /// 正文输入框是否持有键盘焦点（有焦点时岛仔不收起、不翻页）。
    pub input_focused: bool,
    dirty: bool,
    dirty_since: Option<f64>,
    path: Option<PathBuf>,
    dir: Option<PathBuf>,
    textures: HashMap<String, egui::TextureHandle>,
    paste_held: bool,
    img_page: usize,
    /// 下一帧放下正文输入框的焦点（Esc / 取消编辑时置位）。
    blur: bool,
}

fn store_path() -> PathBuf { crate::model::config_dir().join("memo.json") }
fn image_dir() -> PathBuf { crate::model::config_dir().join("memo") }

/// 图片名只允许普通文件名，避免旧数据里的 `..` 或路径分隔符。
fn safe_image_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 96
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !name.starts_with('.')
        && !name.contains("..")
}

impl Memo {
    pub fn load() -> Self { Self::load_from(store_path(), image_dir()) }

    pub(crate) fn load_from(path: PathBuf, dir: PathBuf) -> Self {
        let mut memo = Self::default();
        memo.path = Some(path.clone());
        memo.dir = Some(dir);
        let raw = std::fs::read(&path).unwrap_or_default();
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) {
            memo.text = value.get("text").and_then(|v| v.as_str()).unwrap_or("").chars().take(MAX_TEXT_CHARS).collect();
            memo.images = value.get("images").and_then(|v| v.as_array()).map(|list| {
                list.iter().filter_map(|v| v.as_str()).filter(|name| safe_image_name(name))
                    .map(str::to_owned).take(MAX_IMAGES).collect()
            }).unwrap_or_default();
        }
        memo
    }

    fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "text": self.text, "images": self.images })).unwrap_or_default()
    }

    pub fn save(&mut self) {
        self.dirty = false;
        self.dirty_since = None;
        let Some(path) = &self.path else { return; };
        if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
        let _ = crate::model::atomic_write(path, &self.to_json());
    }

    /// 有未保存的文字时，等停顿超过 `SAVE_DELAY` 再落盘。
    pub fn flush(&mut self, now: f64) {
        if self.dirty && self.dirty_since.is_some_and(|since| now - since >= SAVE_DELAY) { self.save(); }
    }

    pub(crate) fn touch(&mut self, now: f64) {
        self.dirty = true;
        if self.dirty_since.is_none() { self.dirty_since = Some(now); }
    }

    /// 还有未保存的文字时，返回距下一次自动保存还要等多久（用于安排重绘）。
    pub(crate) fn pending_save_delay(&self, now: f64) -> Option<Duration> {
        let since = if self.dirty { self.dirty_since? } else { return None; };
        Some(Duration::from_secs_f64((SAVE_DELAY - (now - since).max(0.0)).max(0.0)))
    }

    /// 立刻保存尚未落盘的改动（退出、失焦或切页时调用）。
    pub(crate) fn save_if_dirty(&mut self) {
        if self.dirty { self.save(); }
    }

    /// 取消正文焦点（Esc、失焦或切换页面时）。
    pub(crate) fn blur(&mut self) {
        self.input_focused = false;
        self.blur = true;
        self.save_if_dirty();
    }

    /// 是否还有一次放下输入框焦点的操作没执行。
    pub(crate) fn blur_pending(&self) -> bool { self.blur }

    pub fn image_path(&self, name: &str) -> PathBuf {
        self.dir.clone().unwrap_or_else(image_dir).join(name)
    }

    /// 把一张图片编码成 PNG 存进备忘录图片目录，挂在页面末尾。
    pub fn add_image(&mut self, image: &image::RgbaImage, now: f64) -> Result<String, String> {
        if self.images.len() >= MAX_IMAGES {
            return Err(crate::tr!("最多放 {n} 张截图，先移除几张再贴", "Up to {n} images. Remove some first."; n = MAX_IMAGES).into());
        }
        let dir = self.dir.clone().unwrap_or_else(image_dir);
        let _ = std::fs::create_dir_all(&dir);
        let stem = format!("img-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        let mut name = format!("{stem}.png");
        let mut n = 1;
        while dir.join(&name).exists() {
            name = format!("{stem}-{n}.png");
            n += 1;
        }
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image.clone()).write_to(&mut png, image::ImageFormat::Png)
            .map_err(|error| crate::tr!("图片保存失败：{}", "Could not save the image: {}"; error))?;
        crate::model::atomic_write(&dir.join(&name), png.get_ref())
            .map_err(|error| crate::tr!("图片保存失败：{}", "Could not save the image: {}"; error))?;
        self.images.push(name.clone());
        // 新贴的图翻到能看到的那一页。
        self.img_page = self.images.len().saturating_sub(1) / THUMBS;
        self.touch(now);
        self.save();
        Ok(name)
    }

    pub fn remove_image(&mut self, name: &str) {
        if let Some(index) = self.images.iter().position(|item| item == name) {
            self.images.remove(index);
            if let Some(dir) = &self.dir { let _ = std::fs::remove_file(dir.join(name)); }
            self.textures.remove(name);
            let pages = self.images.len().div_ceil(THUMBS);
            self.img_page = self.img_page.min(pages.saturating_sub(1));
            self.save();
        }
    }
}

/// 把备忘录图片另存一份并加入置物架，之后删除备忘录里的图片也不影响置物架里的文件。
pub fn add_to_shelf(memo: &Memo, shelf: &mut crate::model::Shelf, name: &str) -> Result<PathBuf, String> {
    let source = memo.image_path(name);
    let dir = crate::model::config_dir().join("pasted");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let mut target = dir.join(name);
    let mut n = 1;
    while target.exists() && std::fs::read(&target).ok() != std::fs::read(&source).ok() {
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let ext = name.rsplit_once('.').map_or("png", |(_, ext)| ext);
        target = dir.join(format!("{stem}-{n}.{ext}"));
        n += 1;
    }
    if !target.exists() {
        std::fs::copy(&source, &target).map_err(|error| error.to_string())?;
    }
    shelf.add(&target).map_err(|error| error.to_string())?;
    Ok(target)
}

fn texture_for(ctx: &egui::Context, cache: &mut HashMap<String, egui::TextureHandle>, dir: &Path, name: &str) -> Option<egui::TextureHandle> {
    if let Some(texture) = cache.get(name) { return Some(texture.clone()); }
    let mut image = image::open(dir.join(name)).ok()?.to_rgba8();
    if image.width() > 480 {
        let height = (image.height() as f32 * 480.0 / image.width() as f32).round().max(1.0) as u32;
        image = image::imageops::resize(&image, 480, height, image::imageops::FilterType::Triangle);
    }
    let color = egui::ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw());
    let texture = ctx.load_texture(format!("memo-image:{name}"), color, egui::TextureOptions::LINEAR);
    cache.insert(name.to_owned(), texture.clone());
    Some(texture)
}

// ---------------------------------------------------------------- 剪贴板图片

/// 剪贴板里是否有文字。有文字时 Ctrl+V 交给输入框粘贴文字。
#[cfg(windows)]
pub(crate) fn clipboard_has_text() -> bool {
    unsafe {
        use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
        use windows::Win32::System::Ole::CF_UNICODETEXT;
        IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok()
    }
}

#[cfg(not(windows))]
pub(crate) fn clipboard_has_text() -> bool { false }

#[cfg(windows)]
pub(crate) fn ctrl_v_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_V};
    unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 && GetAsyncKeyState(VK_V.0 as i32) < 0 }
}

#[cfg(not(windows))]
pub(crate) fn ctrl_v_down() -> bool { false }

/// 读取剪贴板里的图片：优先注册格式 `PNG`，否则按 `CF_DIBV5`、`CF_DIB` 解码。
#[cfg(windows)]
pub(crate) fn clipboard_image() -> Option<image::RgbaImage> {
    use windows::core::w;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    unsafe fn read_bytes(format: u32) -> Option<Vec<u8>> {
        let handle = GetClipboardData(format).ok()?;
        let memory = HGLOBAL(handle.0);
        let ptr = GlobalLock(memory) as *const u8;
        if ptr.is_null() { return None; }
        let len = GlobalSize(memory);
        let bytes = (len > 0 && len <= 64 * 1024 * 1024).then(|| std::slice::from_raw_parts(ptr, len).to_vec());
        let _ = GlobalUnlock(memory);
        bytes
    }

    unsafe {
        let mut opened = false;
        for _ in 0..8 {
            if OpenClipboard(None).is_ok() { opened = true; break; }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened { return None; }
        let result = (|| {
            let png_format = RegisterClipboardFormatW(w!("PNG"));
            if png_format != 0 && IsClipboardFormatAvailable(png_format).is_ok() {
                if let Some(bytes) = read_bytes(png_format) {
                    if let Ok(image) = image::load_from_memory(&bytes) { return Some(image.to_rgba8()); }
                }
            }
            // CF_DIBV5 = 17，带透明通道的位图；CF_DIB = 8。
            for format in [17u32, 8u32] {
                if IsClipboardFormatAvailable(format).is_ok() {
                    if let Some(bytes) = read_bytes(format) {
                        if let Some(image) = dib_to_rgba(&bytes) { return Some(image); }
                    }
                }
            }
            None
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
pub(crate) fn clipboard_image() -> Option<image::RgbaImage> { None }

/// 把 `CF_DIB` / `CF_DIBV5` 的位图数据解码成 RGBA。支持 24/32 位、BI_RGB 与 BI_BITFIELDS。
pub(crate) fn dib_to_rgba(dib: &[u8]) -> Option<image::RgbaImage> {
    fn u16_at(bytes: &[u8], at: usize) -> Option<u16> { bytes.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]])) }
    fn u32_at(bytes: &[u8], at: usize) -> Option<u32> { bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) }
    fn channel(mask: u32, value: u32) -> u8 {
        if mask == 0 { return 0; }
        let shift = mask.trailing_zeros();
        let max = (mask >> shift) as u64;
        let raw = ((value & mask) >> shift) as u64;
        ((raw * 255 + max / 2) / max) as u8
    }

    let header = u32_at(dib, 0)? as usize;
    if header < 40 || dib.len() < header { return None; }
    let width = u32_at(dib, 4)? as i32;
    let raw_height = u32_at(dib, 8)? as i32;
    let width = width.max(0) as usize;
    let height = raw_height.unsigned_abs() as usize;
    if width == 0 || height == 0 || width > 20_000 || height > 20_000 { return None; }
    let top_down = raw_height < 0;
    let bpp = u16_at(dib, 14)? as usize;
    let compression = u32_at(dib, 16)?;
    if !matches!(bpp, 24 | 32) || !matches!(compression, 0 | 3 | 6) { return None; }
    let mut masks = [0u32; 4];
    let mut offset = header;
    if header == 40 && matches!(compression, 3 | 6) {
        let count = if compression == 6 { 4 } else { 3 };
        for (index, mask) in masks.iter_mut().take(count).enumerate() { *mask = u32_at(dib, header + index * 4)?; }
        offset = header + count * 4;
    } else if header >= 108 {
        for (index, mask) in masks.iter_mut().enumerate() { *mask = u32_at(dib, 40 + index * 4)?; }
    }
    let stride = (width * bpp / 8 + 3) & !3;
    let pixels = dib.get(offset..offset.checked_add(stride.checked_mul(height)?)?)?;
    let mut out = image::RgbaImage::new(width as u32, height as u32);
    let mut opaque_alpha = bpp == 24;
    for y in 0..height {
        let row = &pixels[y * stride..y * stride + width * (bpp / 8)];
        let target_y = if top_down { y } else { height - 1 - y } as u32;
        for x in 0..width {
            let bytes = &row[x * (bpp / 8)..x * (bpp / 8) + bpp / 8];
            let (r, g, b, a) = if compression == 0 {
                if bpp == 32 { (bytes[2], bytes[1], bytes[0], bytes[3]) } else { (bytes[2], bytes[1], bytes[0], 255) }
            } else {
                let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                let (r, g, b) = if masks[0] != 0 || masks[1] != 0 || masks[2] != 0 {
                    (channel(masks[0], value), channel(masks[1], value), channel(masks[2], value))
                } else {
                    // 32 位 BI_BITFIELDS 未带掩码时按常见 BGRA 处理。
                    (bytes[2], bytes[1], bytes[0])
                };
                let a = if masks[3] != 0 { channel(masks[3], value) } else { 255 };
                (r, g, b, a)
            };
            if a != 0 { opaque_alpha = true; }
            out.put_pixel(x as u32, target_y, image::Rgba([r, g, b, a]));
        }
    }
    // 不少截图工具写 32 位 BI_RGB 时把 alpha 全留成 0，此时按不透明处理。
    if !opaque_alpha {
        for pixel in out.pixels_mut() { pixel.0[3] = 255; }
    }
    Some(out)
}

// ---------------------------------------------------------------- 备忘录页

impl App {
    /// 读剪贴板里的图片贴进备忘录；没有图片时给一句提示。
    pub(crate) fn memo_paste(&mut self, from_shortcut: bool) {
        match clipboard_image() {
            Some(image) => match self.memo.add_image(&image, self.t) {
                Ok(_) => self.say(crate::tr!("截图已贴进备忘录", "Screenshot added to Notes")),
                Err(message) => self.say(message),
            },
            None => {
                // 按 Ctrl+V 时如果剪贴板里是文字，输入框会自己粘贴，不打扰。
                if !from_shortcut || !clipboard_has_text() {
                    self.say(crate::tr!("剪贴板里没有图片", "No image in the clipboard"));
                }
            }
        }
    }

    pub(crate) fn page_memo(&mut self, c: &Card, header: &Card, _env: &Env, _cmds: &mut Vec<Cmd>) {
        // 标题栏右侧的「贴图」：给鼠标用户的入口，效果和 Ctrl+V 一样。
        let (paste, paste_face) = if self.glassy() {
            paint::glass_capsule(header, 310.0, 8.0, 40.0, 20.0, "memo-paste", 0.14, 0.42)
        } else {
            capsule(header, 310.0, 8.0, 40.0, 20.0, "memo-paste", theme::BTN, theme::BTN_HOVER)
        };
        paste_face.centered_text(330.0, 19.0, crate::tr!("贴图", "Paste"), size::SMALL, W::Regular, theme::WHITE, H::Center);
        let paste = paste.on_hover_text(crate::tr!("粘贴剪贴板里的截图（也可以按 Ctrl+V）", "Paste a screenshot from the clipboard (or press Ctrl+V)"));
        let mut paste_clicked = paste.clicked();

        // 正文底板。
        if self.glassy() {
            paint::glass_chip(c, 12.0, 34.0, 395.0, MEMO_CARD_H, 12.0, 0.05);
        } else {
            c.fill(12.0, 34.0, 395.0, MEMO_CARD_H, 12.0, theme::CARD);
        }

        let dir = self.memo.dir.clone().unwrap_or_else(image_dir);
        let count = self.memo.images.len();
        let pages = count.div_ceil(THUMBS).max(1);
        self.memo.img_page = self.memo.img_page.min(pages - 1);
        let mut to_shelf: Option<String> = None;
        let mut remove: Option<String> = None;
        let mut page_step: i32 = 0;

        if count > 0 {
            let start = self.memo.img_page * THUMBS;
            let shown: Vec<String> = self.memo.images.iter().skip(start).take(THUMBS).cloned().collect();
            for (slot, name) in shown.iter().enumerate() {
                let (x, y, w, h) = (20.0 + slot as f32 * (78.0 + 6.0), 41.0, 78.0, 60.0);
                c.fill(x, y, w, h, 8.0, Color32::from_white_alpha(16));
                if let Some(texture) = texture_for(c.ui.ctx(), &mut self.memo.textures, &dir, name) {
                    let dim = texture.size_vec2();
                    let k = ((w - 6.0) / dim.x).min((h - 6.0) / dim.y).min(1.0);
                    let rect = Rect::from_center_size(c.pos(x + w / 2.0, y + h / 2.0), Vec2::new(dim.x * k, dim.y * k));
                    c.painter.image(texture.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                }
                let tile = c.hit(x, y, w, h, ("memo-img", name.as_str()));
                let (hover, _) = c.hover_t(&tile);
                let del = c.hit(x + w - 18.0, y, 18.0, 18.0, ("memo-img-del", name.as_str()));
                let del_hover = c.hover_t(&del).0;
                let tone = if del_hover > 0.01 { 1.0 } else { 0.6 + 0.4 * hover };
                c.circle(x + w - 9.0, y + 9.0, 7.5, Color32::from_black_alpha((150.0 * tone) as u8));
                paint::close(c, x + w - 9.0, y + 9.0, 2.2, paint::alpha(theme::WHITE, tone));
                if del.on_hover_text(crate::tr!("移除这张截图", "Remove this screenshot")).clicked() { remove = Some(name.clone()); }
                if hover > 0.02 && del_hover <= 0.01 {
                    let shelf = c.hit(x + 3.0, y + h - 19.0, 52.0, 16.0, ("memo-img-shelf", name.as_str()))
                        .on_hover_text(crate::tr!("把这张截图放进置物架（会另存一份）", "Copy this screenshot to the shelf"));
                    let sh = c.hover_t(&shelf).0;
                    c.fill(x + 3.0, y + h - 18.0, 52.0, 16.0, 8.0, Color32::from_black_alpha((195.0 * hover) as u8));
                    c.centered_text(x + 29.0, y + h - 9.3, crate::tr!("存置物架", "To shelf"), 9.5, W::Semibold, paint::mix(Color32::from_gray(225), theme::WHITE, sh.max(hover * 0.4)), H::Center);
                    if shelf.clicked() { to_shelf = Some(name.clone()); }
                }
            }
            if pages > 1 {
                // 右侧翻页：‹ 1/2 ›
                let prev = c.hit(353.0, 52.0, 20.0, 26.0, "memo-page-prev").on_hover_text(crate::tr!("前面的截图", "Previous screenshots"));
                let next = c.hit(382.0, 52.0, 20.0, 26.0, "memo-page-next").on_hover_text(crate::tr!("后面的截图", "More screenshots"));
                let can_prev = self.memo.img_page > 0;
                let can_next = self.memo.img_page + 1 < pages;
                let ph = c.hover_t(&prev).0;
                let nh = c.hover_t(&next).0;
                let ink = |on: bool, hover: f32| if on { paint::mix(theme::GRAY, theme::WHITE, hover) } else { Color32::from_gray(80) };
                c.centered_text(362.0, 71.0, "‹", 16.0, W::Bold, ink(can_prev, ph), H::Center);
                c.centered_text(392.0, 71.0, "›", 16.0, W::Bold, ink(can_next, nh), H::Center);
                c.centered_text(377.0, 86.0, &format!("{}/{}", self.memo.img_page + 1, pages), 10.0, W::Regular, theme::GRAY, H::Center);
                if prev.clicked() && can_prev { page_step -= 1; }
                if next.clicked() && can_next { page_step += 1; }
            }
        }

        // 正文输入区（文字由 egui 文本框叠在上面画）。切页过渡时画的是旧页面，不能把输入框叠到新页上。
        let current = self.page == MEMO_PAGE;
        let text_y = if count > 0 { 108.0 } else { 42.0 };
        let text_bottom = 34.0 + MEMO_CARD_H - 8.0;
        if c.live && current {
            self.memo_input_rect = Some(c.rect(22.0, text_y, 375.0, text_bottom - text_y));
        }

        // Ctrl+V 贴截图：剪贴板只有图片时 egui 收不到按键，靠定时醒来查看系统按键。
        let down = c.live && current && self.open && ctrl_v_down();
        let edge = down && !self.memo.paste_held;
        self.memo.paste_held = down;
        if edge { paste_clicked = true; }
        if c.live && current {
            c.ui.ctx().request_repaint_after(Duration::from_millis((PASTE_POLL * 1000.0) as u64));
        }

        if paste_clicked { self.memo_paste(edge); }
        if let Some(name) = to_shelf {
            match add_to_shelf(&self.memo, &mut self.shelf, &name) {
                Ok(_) => self.say(crate::tr!("已加入置物架", "Added to the shelf")),
                Err(error) => self.say(crate::tr!("加入置物架失败：{}", "Could not add to the shelf: {}"; error)),
            }
        }
        if let Some(name) = remove { self.memo.remove_image(&name); }
        if page_step != 0 {
            let pages = self.memo.images.len().div_ceil(THUMBS).max(1);
            self.memo.img_page = (self.memo.img_page as i32 + page_step).clamp(0, pages as i32 - 1) as usize;
        }
    }

    /// 正文的多行输入框，和待办输入一样叠在页面上方，由外层在面板画完后放置。
    pub(crate) fn memo_input(&mut self, ui: &mut egui::Ui, rect: Rect, cmds: &mut Vec<Cmd>) {
        let id = egui::Id::new("memo-input");
        if self.memo.blur {
            self.memo.blur = false;
            ui.memory_mut(|memory| memory.surrender_focus(id));
        }
        let mut text = std::mem::take(&mut self.memo.text);
        // 文本框铺满整块卡片，点任意空白处都能开始写（行数不够的话只有顶部几行能点）。
        let row_h = ui.fonts(|fonts| fonts.row_height(&theme::font(12.5, W::Regular))).max(1.0);
        let rows = ((rect.height() / row_h).ceil() as usize).max(3) + 1;
        let response = ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            egui::ScrollArea::vertical().id_salt("memo-input-scroll").auto_shrink([false, false]).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut text)
                    .id(id)
                    .frame(false)
                    .margin(egui::Margin::symmetric(2, 2))
                    .text_color(theme::WHITE)
                    .font(theme::font(12.5, W::Regular))
                    .hint_text(egui::RichText::new(crate::tr!("写点什么… 也可以直接 Ctrl+V 粘贴截图", "Write something, or press Ctrl+V to paste a screenshot"))
                        .color(Color32::from_gray(155)).font(theme::font(12.5, W::Regular)))
                    .desired_width(ui.available_width())
                    .desired_rows(rows)
                    .lock_focus(true)
                    .char_limit(MAX_TEXT_CHARS))
            }).inner
        }).inner;
        if text != self.memo.text {
            self.memo.text = text;
            self.memo.touch(self.t);
        }
        let focused = ui.memory(|memory| memory.has_focus(id));
        let lost_window = ui.input(|input| input.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false))));
        if (response.clicked_elsewhere() || lost_window) && focused {
            ui.memory_mut(|memory| memory.surrender_focus(id));
            self.memo.blur();
        } else {
            if focused && !self.memo.input_focused { cmds.push(Cmd::Focus); }
            self.memo.input_focused = focused;
        }
    }

    /// 离开备忘录页时收起正文焦点，避免滚轮和方向键被输入框一直拦住。
    pub(crate) fn memo_page_left(&mut self) {
        if self.memo.input_focused || self.memo.paste_held {
            self.memo.blur();
            self.memo.paste_held = false;
        }
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("daozai-memo-{tag}-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn memo_round_trips_and_ignores_bad_image_names() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("memo.json");
        let image_dir = dir.join("memo");
        let mut memo = Memo::load_from(path.clone(), image_dir.clone());
        assert!(memo.text.is_empty() && memo.images.is_empty());
        memo.text = "第一条备忘录\n第二行".into();
        memo.images = vec!["img-1.png".into()];
        memo.save();

        let reopened = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(reopened.text, "第一条备忘录\n第二行");
        assert_eq!(reopened.images, vec!["img-1.png".to_string()]);

        std::fs::write(&path, r#"{"text":"旧数据","images":["ok.png","../evil.png","a/b.png",".hidden"]}"#).unwrap();
        let filtered = Memo::load_from(path, image_dir);
        assert_eq!(filtered.text, "旧数据");
        assert_eq!(filtered.images, vec!["ok.png".to_string()]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn image_add_remove_and_shelf_copy_survive_memo_removal() {
        let dir = temp_dir("images");
        let path = dir.join("memo.json");
        let image_dir = dir.join("memo");
        let mut memo = Memo::load_from(path.clone(), image_dir.clone());
        let image = image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]));
        let name = memo.add_image(&image, 0.0).unwrap();
        assert!(image_dir.join(&name).exists());
        assert_eq!(memo.images, vec![name.clone()]);
        // 立刻写盘：重新打开还在。
        let mut reopened = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(reopened.images, vec![name.clone()]);

        // 存到置物架的是另存的一份，删掉备忘录图片后置物架里的文件仍在。
        let mut shelf = crate::model::Shelf::default();
        let copied = add_to_shelf(&reopened, &mut shelf, &name).unwrap();
        assert!(copied.exists() && shelf.items.contains(&copied));
        reopened.remove_image(&name);
        assert!(reopened.images.is_empty());
        assert!(!image_dir.join(&name).exists());
        assert!(copied.exists());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_file(copied);
    }

    fn store_u16(bytes: &mut Vec<u8>, value: u16) { bytes.extend_from_slice(&value.to_le_bytes()); }
    fn store_u32(bytes: &mut Vec<u8>, value: u32) { bytes.extend_from_slice(&value.to_le_bytes()); }

    fn dib(width: i32, height: i32, bpp: u16, compression: u32, masks: &[u32], pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        store_u32(&mut out, 40); store_u32(&mut out, width as u32); store_u32(&mut out, height as u32);
        store_u16(&mut out, 1); store_u16(&mut out, bpp); store_u32(&mut out, compression);
        store_u32(&mut out, pixels.len() as u32);
        out.extend_from_slice(&[0u8; 16]);
        for mask in masks { store_u32(&mut out, *mask); }
        out.extend_from_slice(pixels);
        out
    }

    #[test]
    fn dib_decoding_handles_bottom_up_top_down_and_bitfields() {
        // 32 位 BI_RGB，自下而上：底行红、绿，顶行蓝、白；alpha 全 0 按不透明处理。
        let mut pixels = Vec::new();
        for (r, g, b) in [(255u8, 0u8, 0u8), (0, 255, 0), (0, 0, 255), (255, 255, 255)] {
            pixels.extend_from_slice(&[b, g, r, 0]);
        }
        let image = dib_to_rgba(&dib(2, 2, 32, 0, &[], &pixels)).unwrap();
        assert_eq!(image.dimensions(), (2, 2));
        assert_eq!(image.get_pixel(0, 0).0, [0, 0, 255, 255], "左上角是顶行的蓝");
        assert_eq!(image.get_pixel(1, 0).0, [255, 255, 255, 255]);
        assert_eq!(image.get_pixel(0, 1).0, [255, 0, 0, 255], "左下角是底行的红");
        assert_eq!(image.get_pixel(1, 1).0, [0, 255, 0, 255]);

        // 24 位 BI_RGB，高度为负表示自上而下；每行按 4 字节对齐。
        let pixels = [30u8, 20, 10, 60, 50, 40, 0, 0];
        let image = dib_to_rgba(&dib(2, -1, 24, 0, &[], &pixels)).unwrap();
        assert_eq!(image.get_pixel(0, 0).0, [10, 20, 30, 255]);
        assert_eq!(image.get_pixel(1, 0).0, [40, 50, 60, 255]);

        // 32 位 BI_ALPHABITFIELDS：RGBA 掩码，alpha 生效。
        let masks = [0x0000_00ff, 0x0000_ff00, 0x00ff_0000, 0xff00_0000];
        let pixels = [0x10u8, 0x20, 0x30, 0x80];
        let image = dib_to_rgba(&dib(1, 1, 32, 6, &masks, &pixels)).unwrap();
        assert_eq!(image.get_pixel(0, 0).0, [0x10, 0x20, 0x30, 0x80]);

        // 32 位 BI_BITFIELDS（40 字节头只跟 3 个掩码）按 BGRA 常见顺序解出颜色。
        let image = dib_to_rgba(&dib(1, 1, 32, 3, &[0x00ff_0000, 0x0000_ff00, 0x0000_00ff], &pixels)).unwrap();
        assert_eq!(image.get_pixel(0, 0).0, [0x30, 0x20, 0x10, 0xff]);

        // 截断或损坏的数据直接放弃，不 panic。
        assert!(dib_to_rgba(&[]).is_none());
        assert!(dib_to_rgba(&dib(2, 2, 32, 0, &[], &[0u8; 4])).is_none());
        assert!(dib_to_rgba(&dib(2, 2, 8, 0, &[], &[0u8; 8])).is_none());
    }

    #[test]
    fn text_edit_is_saved_after_a_pause_only() {
        let dir = temp_dir("flush");
        let path = dir.join("memo.json");
        let mut memo = Memo::load_from(path.clone(), dir.join("memo"));
        memo.text = "稍后保存".into();
        memo.touch(10.0);
        memo.flush(10.2);
        assert!(!path.exists(), "刚改完不立刻写盘");
        memo.flush(11.0);
        assert!(path.exists(), "停顿后落盘");
        assert_eq!(Memo::load_from(path, dir.join("memo")).text, "稍后保存");
        let _ = std::fs::remove_dir_all(dir);
    }
}

//! 便签：由全局快捷键呼出的独立小窗口。
//!
//! - 每条便签可以写文字，也可以直接粘贴截图（Ctrl+V）。内容保存在本机
//!   `memo.json`，图片放在同目录的 `memo/` 下，不联网。
//! - 文字输入停顿片刻后自动保存；增删便签、贴图或关闭窗口时立即保存。
//! - 图片可以「存到置物架」，放进置物架的是另存的一份，删除便签不影响它。

use eframe::egui::{self, Color32};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_MEMO_HOTKEY: &str = "Ctrl+Alt+N";
pub const MAX_NOTES: usize = 200;
pub const MAX_TEXT_CHARS: usize = 20_000;
pub const MAX_IMAGES: usize = 12;
/// 文字改动后多久自动落盘（秒）。
const SAVE_DELAY: f64 = 0.6;
/// 便签窗口打开时多久检查一次「按下 Ctrl+V」（秒）。egui 在剪贴板只有图片时
/// 不会产生按键事件，只能靠定时查看系统按键状态。
const PASTE_POLL: f64 = 0.12;

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: u64,
    pub text: String,
    /// 图片文件名（相对便签图片目录），不含路径。
    pub images: Vec<String>,
    /// 本地时间 `MM-DD HH:MM`。
    pub updated: String,
}

pub struct Memo {
    pub notes: Vec<Note>,
    pub selected: Option<u64>,
    /// 窗口是否打开。
    pub open: bool,
    /// 下一帧请求显示并取得焦点。
    pub focus: bool,
    /// 下一帧把窗口移到屏幕中央（新打开时）。
    pub center: bool,
    /// 下一帧把输入焦点放进正文输入框（新建便签时）。
    pub focus_text: bool,
    /// 窗口当前是否在前台。
    pub focused: bool,
    dirty: bool,
    dirty_since: Option<f64>,
    next_id: u64,
    path: Option<PathBuf>,
    dir: Option<PathBuf>,
    textures: HashMap<String, egui::TextureHandle>,
    /// 上一帧 Ctrl+V 是否按着，用来只在按下的那一刻触发一次。
    paste_held: bool,
    /// 最近一条提示与出现时刻。
    status: Option<(String, f64)>,
}

impl Default for Memo {
    fn default() -> Self {
        Self {
            notes: Vec::new(), selected: None, open: false, focus: false, center: false,
            focus_text: false, focused: false, dirty: false, dirty_since: None, next_id: 1,
            path: None, dir: None, textures: HashMap::new(), paste_held: false, status: None,
        }
    }
}

fn stamp() -> String { chrono::Local::now().format("%m-%d %H:%M").to_string() }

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
            let rows = value.get("notes").and_then(|notes| notes.as_array()).cloned().unwrap_or_default();
            for row in rows {
                let text = row.get("text").and_then(|v| v.as_str()).unwrap_or("").chars().take(MAX_TEXT_CHARS).collect::<String>();
                let images = row.get("images").and_then(|v| v.as_array()).map(|list| {
                    list.iter().filter_map(|v| v.as_str()).filter(|name| safe_image_name(name))
                        .map(str::to_owned).take(MAX_IMAGES).collect::<Vec<_>>()
                }).unwrap_or_default();
                if text.is_empty() && images.is_empty() { continue; }
                let id = row.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                let updated = row.get("updated").and_then(|v| v.as_str()).unwrap_or("").chars().take(32).collect::<String>();
                memo.notes.push(Note { id, text, images, updated });
                if memo.notes.len() >= MAX_NOTES { break; }
            }
        }
        // 旧数据没有 id 或 id 冲突时重新编号，保证每条便签的身份唯一。
        let mut seen = std::collections::HashSet::new();
        let mut next = 1u64;
        for note in &mut memo.notes {
            if note.id == 0 || !seen.insert(note.id) {
                while seen.contains(&next) { next += 1; }
                note.id = next;
                seen.insert(next);
            }
            next = note.id.saturating_add(1).max(next);
        }
        memo.next_id = next.max(1);
        memo.selected = memo.notes.first().map(|note| note.id);
        memo
    }

    fn to_json(&self) -> Vec<u8> {
        let rows: Vec<_> = self.notes.iter().map(|note| serde_json::json!({
            "id": note.id, "text": note.text, "images": note.images, "updated": note.updated,
        })).collect();
        serde_json::to_vec(&serde_json::json!({ "notes": rows })).unwrap_or_default()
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

    fn touch(&mut self, now: f64) {
        self.dirty = true;
        if self.dirty_since.is_none() { self.dirty_since = Some(now); }
    }

    pub fn select(&mut self, id: u64) {
        if self.notes.iter().any(|note| note.id == id) { self.selected = Some(id); }
    }

    pub fn new_note(&mut self, now: f64) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.notes.insert(0, Note { id, text: String::new(), images: Vec::new(), updated: stamp() });
        if self.notes.len() > MAX_NOTES {
            let dropped: Vec<_> = self.notes.split_off(MAX_NOTES).into_iter().flat_map(|note| note.images).collect();
            self.discard_files(&dropped);
        }
        self.selected = Some(id);
        self.focus_text = true;
        self.touch(now);
        id
    }

    pub fn remove_note(&mut self, id: u64) {
        let Some(index) = self.notes.iter().position(|note| note.id == id) else { return; };
        let note = self.notes.remove(index);
        self.discard_files(&note.images);
        if self.selected == Some(id) {
            let next = index.min(self.notes.len().saturating_sub(1));
            self.selected = self.notes.get(next).map(|note| note.id);
        }
        self.save();
    }

    pub fn remove_image(&mut self, note_id: u64, name: &str) {
        let Some(note) = self.notes.iter_mut().find(|note| note.id == note_id) else { return; };
        if let Some(index) = note.images.iter().position(|item| item == name) {
            note.images.remove(index);
            note.updated = stamp();
            self.discard_files(&[name.to_owned()]);
            self.save();
        }
    }

    fn discard_files(&mut self, names: &[String]) {
        if let Some(dir) = &self.dir {
            for name in names { let _ = std::fs::remove_file(dir.join(name)); }
        }
        for name in names { self.textures.remove(name); }
    }

    pub fn image_path(&self, name: &str) -> PathBuf {
        self.dir.clone().unwrap_or_else(image_dir).join(name)
    }

    /// 把一张图片编码成 PNG 存进便签图片目录，并挂到指定便签上。
    pub fn attach_image(&mut self, note_id: u64, image: &image::RgbaImage, now: f64) -> Result<String, String> {
        let Some(note) = self.notes.iter_mut().find(|note| note.id == note_id) else {
            return Err(crate::tr!("便签不存在", "Note not found").into());
        };
        if note.images.len() >= MAX_IMAGES {
            return Err(crate::tr!("一条便签最多放 {n} 张图片", "Up to {n} images per note"; n = MAX_IMAGES).into());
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
        note.images.push(name.clone());
        note.updated = stamp();
        self.touch(now);
        self.save();
        Ok(name)
    }

    /// 关闭便签窗口并保存。
    pub fn close(&mut self) {
        self.save();
        self.open = false;
        self.focused = false;
        self.focus = false;
        self.center = false;
        self.paste_held = false;
    }

    fn say(&mut self, text: impl Into<String>, now: f64) {
        self.status = Some((text.into(), now));
    }

    /// 读剪贴板里的图片并贴到当前便签；没有图片时给一条提示。
    fn paste_from_clipboard(&mut self, now: f64, from_shortcut: bool) {
        match clipboard_image() {
            Some(image) => {
                let id = self.selected
                    .filter(|id| self.notes.iter().any(|note| note.id == *id))
                    .unwrap_or_else(|| self.new_note(now));
                match self.attach_image(id, &image, now) {
                    Ok(_) => self.say(crate::tr!("已粘贴截图", "Screenshot pasted"), now),
                    Err(message) => self.say(message, now),
                }
            }
            None => {
                // 按 Ctrl+V 时如果剪贴板里是文字，输入框会自己粘贴，不打扰。
                if !from_shortcut || !clipboard_has_text() {
                    self.say(crate::tr!("剪贴板里没有图片", "No image in the clipboard"), now);
                }
            }
        }
    }
}

/// 把便签图片另存一份并加入置物架，之后删除便签也不影响置物架里的文件。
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

fn note_title(note: &Note) -> String {
    let line = note.text.lines().map(str::trim).find(|line| !line.is_empty());
    match line {
        Some(line) => {
            let short: String = line.chars().take(14).collect();
            if line.chars().count() > 14 { format!("{short}…") } else { short }
        }
        None if !note.images.is_empty() => crate::tr!("截图便签", "Image note").to_owned(),
        None => crate::tr!("空白便签", "Empty note").to_owned(),
    }
}

fn texture_for(ctx: &egui::Context, cache: &mut HashMap<String, egui::TextureHandle>, dir: &Path, name: &str) -> Option<egui::TextureHandle> {
    if let Some(texture) = cache.get(name) { return Some(texture.clone()); }
    let mut image = image::open(dir.join(name)).ok()?.to_rgba8();
    if image.width() > 1200 {
        let height = (image.height() as f32 * 1200.0 / image.width() as f32).round().max(1.0) as u32;
        image = image::imageops::resize(&image, 1200, height, image::imageops::FilterType::Triangle);
    }
    let color = egui::ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw());
    let texture = ctx.load_texture(format!("memo-image:{name}"), color, egui::TextureOptions::LINEAR);
    cache.insert(name.to_owned(), texture.clone());
    Some(texture)
}

// ---------------------------------------------------------------- 剪贴板图片

/// 剪贴板里是否有文字。有文字时 Ctrl+V 交给输入框粘贴文字。
#[cfg(windows)]
fn clipboard_has_text() -> bool {
    unsafe {
        use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
        use windows::Win32::System::Ole::CF_UNICODETEXT;
        IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok()
    }
}

#[cfg(not(windows))]
fn clipboard_has_text() -> bool { false }

#[cfg(windows)]
fn ctrl_v_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_V};
    unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 && GetAsyncKeyState(VK_V.0 as i32) < 0 }
}

#[cfg(not(windows))]
fn ctrl_v_down() -> bool { false }

/// 读取剪贴板里的图片：优先注册格式 `PNG`，否则按 `CF_DIBV5`、`CF_DIB` 解码。
#[cfg(windows)]
fn clipboard_image() -> Option<image::RgbaImage> {
    use windows::core::w;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;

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
fn clipboard_image() -> Option<image::RgbaImage> { None }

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

// ---------------------------------------------------------------- 窗口界面

impl crate::app::App {
    pub fn memo_viewport_id() -> egui::ViewportId { egui::ViewportId::from_hash_of("daozai-memo") }

    /// 全局快捷键：窗口在前台时收起，否则呼出并取得焦点。
    pub fn memo_hotkey(&mut self) {
        if self.memo.open && self.memo.focused {
            self.memo.close();
        } else {
            self.memo.open = true;
            self.memo.focus = true;
            self.memo.center = true;
            // 一打开就能直接打字：没有便签就新建一条，有的话把光标放进正文。
            if self.memo.notes.is_empty() {
                self.memo.new_note(0.0);
            } else {
                self.memo.focus_text = self.memo.selected.is_some();
            }
        }
    }

    pub fn memo_ui(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|input| input.time);
        self.memo.flush(now);
        if !self.memo.open { self.memo.paste_held = false; return; }
        let focus_requested = std::mem::take(&mut self.memo.focus);
        let center = std::mem::take(&mut self.memo.center);
        let dark = self.settings.settings_theme.dark(crate::settings_theme::system_dark(ctx));
        let dir = self.memo.dir.clone().unwrap_or_else(image_dir);
        ctx.show_viewport_immediate(
            Self::memo_viewport_id(),
            egui::ViewportBuilder::default()
                .with_title(crate::tr!("岛仔便签", "Daozai Notes"))
                .with_icon(crate::theme::app_icon())
                .with_inner_size([560.0, 440.0])
                .with_min_inner_size([400.0, 280.0])
                .with_visible(false)
                .with_active(false)
                .with_window_level(egui::WindowLevel::Normal),
            |ctx, _| {
                let original = ctx.style();
                let mut style = (*original).clone();
                style.visuals = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
                ctx.set_style(style);

                if focus_requested {
                    // 首帧交换缓冲后再显示，避免先闪过一帧空白窗口。
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                }
                if center {
                    if let Some(command) = egui::ViewportCommand::center_on_screen(ctx) {
                        ctx.send_viewport_cmd(command);
                    } else {
                        self.memo.center = true;
                    }
                }
                if focus_requested { ctx.send_viewport_cmd(egui::ViewportCommand::Focus); }
                if ctx.input(|input| input.viewport().close_requested()) { self.memo.close(); }
                self.memo.focused = ctx.input(|input| input.viewport().focused.unwrap_or(false));
                // 剪贴板只有图片时不会产生按键事件，靠定时醒来查看 Ctrl+V。
                ctx.request_repaint_after(Duration::from_secs_f64(PASTE_POLL));

                let mut new_note = false;
                let mut delete_note = false;
                let mut paste_button = false;
                let mut pick: Option<u64> = None;
                let mut remove_image: Option<String> = None;
                let mut to_shelf: Option<String> = None;
                let mut text_changed = false;
                let selected_id = self.memo.selected.filter(|id| self.memo.notes.iter().any(|note| note.id == *id));

                egui::TopBottomPanel::top("memo-top").show(ctx, |ui| {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        if ui.button(crate::tr!("＋ 新建", "+ New")).clicked() { new_note = true; }
                        if ui.button(crate::tr!("粘贴截图", "Paste image")).clicked() { paste_button = true; }
                        if let Some((message, at)) = &self.memo.status {
                            if now - at < 4.0 {
                                ui.label(egui::RichText::new(message).size(12.0).weak().italics());
                            }
                        }
                        if self.memo.status.as_ref().is_none_or(|(_, at)| now - at >= 4.0) {
                            ui.label(egui::RichText::new(crate::tr!("文字自动保存 · 可以直接 Ctrl+V 贴截图", "Saved automatically · Ctrl+V pastes a screenshot")).size(11.5).weak());
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if selected_id.is_some() && ui.button(crate::tr!("删除", "Delete")).clicked() { delete_note = true; }
                        });
                    });
                    ui.add_space(2.0);
                });

                egui::SidePanel::left("memo-list").resizable(false).exact_width(168.0).show(ctx, |ui| {
                    let rows: Vec<(u64, String, String)> = self.memo.notes.iter()
                        .map(|note| (note.id, note_title(note), note.updated.clone())).collect();
                    if rows.is_empty() {
                        ui.add_space(12.0);
                        ui.label(egui::RichText::new(crate::tr!("还没有便签", "No notes yet")).size(12.5).weak());
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(crate::tr!("点「新建」写一条，或按 Ctrl+V 把截图贴进来。", "Click New to write one, or press Ctrl+V to paste a screenshot.")).size(11.5).weak());
                        return;
                    }
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        for (id, title, updated) in &rows {
                            let selected = selected_id == Some(*id);
                            let label = format!("{title}\n{updated}");
                            let response = ui.add_sized(
                                [ui.available_width(), 42.0],
                                egui::Button::new(egui::RichText::new(label).size(12.5)).selected(selected),
                            );
                            if response.clicked() { pick = Some(*id); }
                        }
                    });
                });

                egui::CentralPanel::default().show(ctx, |ui| {
                    let Some(id) = selected_id else {
                        ui.centered_and_justified(|ui| {
                            ui.label(egui::RichText::new(crate::tr!("左边还没有便签，点「＋ 新建」开始", "No note selected. Click + New to start.")).size(13.0).weak());
                        });
                        return;
                    };
                    let Some(index) = self.memo.notes.iter().position(|note| note.id == id) else { return; };
                    let images = self.memo.notes[index].images.clone();
                    let mut focus_text = std::mem::take(&mut self.memo.focus_text);
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        for name in &images {
                            match texture_for(ctx, &mut self.memo.textures, &dir, name) {
                                Some(texture) => {
                                    let width = ui.available_width();
                                    ui.add(egui::Image::from_texture(&texture).max_width(width).max_height(220.0).maintain_aspect_ratio(true));
                                }
                                None => { ui.label(egui::RichText::new(crate::tr!("图片读取失败：{name}", "Could not open {name}"; name = name)).size(12.0).color(Color32::from_rgb(220, 120, 80))); }
                            }
                            ui.horizontal(|ui| {
                                if ui.small_button(crate::tr!("存到置物架", "Save to shelf")).clicked() { to_shelf = Some(name.clone()); }
                                if ui.small_button(crate::tr!("移除图片", "Remove image")).clicked() { remove_image = Some(name.clone()); }
                            });
                            ui.add_space(4.0);
                        }
                        if !images.is_empty() { ui.separator(); }
                        let editor = egui::TextEdit::multiline(&mut self.memo.notes[index].text)
                            .id(egui::Id::new(("memo-text", id)))
                            .frame(false)
                            .margin(egui::Margin::symmetric(2, 2))
                            .desired_width(f32::INFINITY)
                            .desired_rows(8)
                            .char_limit(MAX_TEXT_CHARS)
                            .hint_text(crate::tr!("写点什么… 也可以直接 Ctrl+V 粘贴截图", "Write something, or press Ctrl+V to paste a screenshot"))
                            .font(crate::theme::font(13.5, crate::theme::W::Regular));
                        let response = ui.add(editor);
                        if focus_text { response.request_focus(); focus_text = false; }
                        if response.changed() { text_changed = true; }
                    });
                });

                // Ctrl+V：egui 在剪贴板只有图片时收不到按键，这里看系统按键状态，只在按下的那一刻触发。
                let shortcut_paste = self.memo.focused && ctrl_v_down();
                let mut paste_shortcut = false;
                if shortcut_paste && !self.memo.paste_held { paste_shortcut = true; }
                self.memo.paste_held = shortcut_paste;

                if new_note { self.memo.new_note(now); }
                if let Some(id) = pick { self.memo.select(id); self.memo.focus_text = true; }
                if delete_note { if let Some(id) = selected_id { self.memo.remove_note(id); } }
                if text_changed {
                    if let Some(index) = self.memo.notes.iter().position(|note| note.id == selected_id.unwrap_or(0)) {
                        self.memo.notes[index].updated = stamp();
                    }
                    self.memo.touch(now);
                }
                if let Some(name) = remove_image {
                    if let Some(id) = selected_id { self.memo.remove_image(id, &name); }
                }
                if let Some(name) = to_shelf {
                    match add_to_shelf(&self.memo, &mut self.shelf, &name) {
                        Ok(_) => self.memo.say(crate::tr!("已加入置物架", "Added to the shelf"), now),
                        Err(error) => self.memo.say(crate::tr!("加入置物架失败：{}", "Could not add to the shelf: {}"; error), now),
                    }
                }
                if paste_button { self.memo.paste_from_clipboard(now, false); }
                else if paste_shortcut { self.memo.paste_from_clipboard(now, true); }
            },
        );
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
    fn notes_round_trip_and_recover_from_old_data() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("memo.json");
        let image_dir = dir.join("memo");
        let mut memo = Memo::load_from(path.clone(), image_dir.clone());
        let id = memo.new_note(0.0);
        memo.notes[0].text = "第一条便签".into();
        memo.notes[0].updated = "01-01 12:00".into();
        memo.save();

        let reopened = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(reopened.notes.len(), 1);
        assert_eq!(reopened.notes[0].id, id);
        assert_eq!(reopened.notes[0].text, "第一条便签");
        assert_eq!(reopened.selected, Some(id));

        // 旧数据缺 id、有重复 id 时重新编号，绝不丢内容。
        std::fs::write(&path, r#"{"notes":[{"text":"a"},{"id":9,"text":"b"},{"id":9,"text":"c"},{"text":"","images":[]}]}"#).unwrap();
        let repaired = Memo::load_from(path, image_dir);
        assert_eq!(repaired.notes.iter().map(|note| note.text.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        let ids: std::collections::HashSet<_> = repaired.notes.iter().map(|note| note.id).collect();
        assert_eq!(ids.len(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn image_attach_remove_and_shelf_copy_survive_note_deletion() {
        let dir = temp_dir("images");
        let path = dir.join("memo.json");
        let image_dir = dir.join("memo");
        let mut memo = Memo::load_from(path.clone(), image_dir.clone());
        let id = memo.new_note(0.0);
        let image = image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]));
        let name = memo.attach_image(id, &image, 0.0).unwrap();
        assert!(image_dir.join(&name).exists());
        assert_eq!(memo.notes[0].images, vec![name.clone()]);
        // 立刻写盘：重新打开还在。
        let mut reopened = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(reopened.notes[0].images, vec![name.clone()]);

        // 存到置物架的是另存的一份，删掉便签后置物架里的文件仍在。
        let mut shelf = crate::model::Shelf::default();
        let copied = add_to_shelf(&reopened, &mut shelf, &name).unwrap();
        assert!(copied.exists() && shelf.items.contains(&copied));
        reopened.remove_note(id);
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
        let id = memo.new_note(10.0);
        memo.notes[0].text = "稍后保存".into();
        memo.touch(10.0);
        memo.flush(10.2);
        assert!(!path.exists(), "刚改完不立刻写盘");
        memo.flush(11.0);
        assert!(path.exists(), "停顿后落盘");
        assert_eq!(Memo::load_from(path, dir.join("memo")).notes[0].id, id);
        let _ = std::fs::remove_dir_all(dir);
    }
}

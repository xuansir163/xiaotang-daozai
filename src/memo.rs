//! 备忘录：岛上的「备忘录」页。可以保存多条备忘，每条都能写字、贴截图。
//!
//! - 内容保存在本机 `memo.json`，图片放在同目录的 `memo/` 下，不联网。
//! - 文字停顿片刻自动保存；贴图、删图、切条、退出前立即保存。
//! - 左侧是备忘列表（按条数管理），点击缩略图在岛仔自己的看图窗口里看大图
//!   （滚轮缩放、拖动平移、左右键切换同一条备忘的其他截图、Esc 关闭）。
//! - 截图可以「存置物架」：另存一份放进置物架，之后删除备忘或该条备忘不影响它。
//! - 剪贴板里只有图片时 egui 不会产生按键事件，所以页面打开期间定时查看 Ctrl+V。

use eframe::egui::{self, Color32, Pos2, Rect, Vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::app::{App, Cmd, Env, MEMO_PAGE};
use crate::paint::{self, capsule, Card, H};
use crate::theme::{self, size, W};

/// 备忘录页的高度（放得下列表、文字和截图缩略图）。
pub const MEMO_H: f32 = 236.0;
pub const MAX_TEXT_CHARS: usize = 20_000;
/// 每条备忘最多放几张截图。
pub const MAX_IMAGES: usize = 24;
/// 最多保存多少条备忘。
pub const MAX_NOTES: usize = 50;
pub const DEFAULT_MEMO_HOTKEY: &str = "Ctrl+Alt+N";
/// 每条备忘最多同时显示几张截图缩略图。
const THUMBS: usize = 3;
/// 左侧列表一屏显示几条备忘。
pub(crate) const LIST_ROWS: usize = 5;
/// 内置看图窗口的缩放范围（每个图片像素对应的界面点数）。
const VIEWER_MIN_SCALE: f32 = 0.05;
const VIEWER_MAX_SCALE: f32 = 32.0;
/// 看图窗口里图片最大加载边长，避免超大截图占用过多显存。
const VIEWER_MAX_SIDE: u32 = 4096;
/// 文字改动后多久自动落盘（秒）。
const SAVE_DELAY: f64 = 0.6;
/// 页面打开时多久检查一次「按下 Ctrl+V」（秒）。
const PASTE_POLL: f64 = 0.12;
/// 删除需要二次确认的时间窗口（秒）。
const CONFIRM_DELETE: f64 = 3.0;
const MEMO_CARD_H: f32 = MEMO_H - 44.0;

const CARD_X: f32 = 12.0;
const CARD_Y: f32 = 34.0;
const SIDEBAR_W: f32 = 108.0;
const CONTENT_X: f32 = 130.0;
const CONTENT_W: f32 = 265.0;
const THUMB_W: f32 = 70.0;
const THUMB_H: f32 = 56.0;

/// 备忘页正文区域（页面本地坐标），滚轮落在这里时只滚动正文、不翻页。
pub(crate) const MEMO_AREA: Rect = Rect::from_min_max(Pos2::new(CARD_X, CARD_Y), Pos2::new(407.0, CARD_Y + MEMO_CARD_H));
/// 左侧备忘列表区域，滚轮在这里滚动列表。
pub(crate) const LIST_AREA: Rect = Rect::from_min_max(Pos2::new(12.0, 52.0), Pos2::new(120.0, CARD_Y + MEMO_CARD_H));

/// 内置看图窗口的状态：打开的是某条备忘里的第几张截图。
pub(crate) struct ImageViewer {
    /// 打开时所属备忘的图片列表快照。
    pub(crate) names: Vec<String>,
    /// 当前显示第几张。
    pub(crate) index: usize,
    /// `None` 表示适应窗口；`Some(s)` 表示图片每个像素显示成 `s` 个界面点。
    pub(crate) scale: Option<f32>,
    /// 相对居中位置的平移量。
    pub(crate) pan: Vec2,
    /// 首帧请求聚焦并让窗口居中。
    focus: bool,
    /// 当前已加载的大图贴图（按图片名缓存）。
    texture: Option<(String, egui::TextureHandle, Vec2)>,
}

impl ImageViewer {
    fn new(names: Vec<String>, index: usize) -> Self {
        Self { names, index, scale: None, pan: Vec2::ZERO, focus: true, texture: None }
    }

    pub(crate) fn current_name(&self) -> &str {
        self.names.get(self.index).map(String::as_str).unwrap_or("")
    }

    /// 切换到相邻的一张，越界时停在边上。
    pub(crate) fn step(&mut self, step: i32) {
        let last = self.names.len().saturating_sub(1) as i32;
        let next = (self.index as i32 + step).clamp(0, last) as usize;
        if next == self.index { return; }
        self.index = next;
        self.scale = None;
        self.pan = Vec2::ZERO;
        self.texture = None;
    }

    fn fit(&mut self) {
        self.scale = None;
        self.pan = Vec2::ZERO;
    }

    fn actual(&mut self) {
        self.scale = Some(1.0);
        self.pan = Vec2::ZERO;
    }

    /// 以 `anchor` 为中心缩放，保持指针下的图片位置不动。
    fn zoom_around(&mut self, factor: f32, fit: f32, anchor: Pos2, center: Pos2) {
        let current = self.scale.unwrap_or(fit).max(0.01);
        let next = (current * factor).clamp(VIEWER_MIN_SCALE, VIEWER_MAX_SCALE);
        if (next - current).abs() < 0.0001 { return; }
        let offset = anchor - (center + self.pan);
        self.pan += offset * (1.0 - next / current);
        self.scale = Some(next);
    }

    /// 图片放大后不允许拖出空白边；图片比窗口小时强制居中。
    fn clamp_pan(&mut self, scaled: Vec2, view: Vec2) {
        let max = Vec2::new(((scaled.x - view.x) / 2.0).max(0.0), ((scaled.y - view.y) / 2.0).max(0.0));
        self.pan = Vec2::new(self.pan.x.clamp(-max.x, max.x), self.pan.y.clamp(-max.y, max.y));
    }
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct MemoNote {
    pub text: String,
    /// 图片文件名（相对 `memo/` 目录），不含路径。
    pub images: Vec<String>,
}

pub struct Memo {
    pub notes: Vec<MemoNote>,
    /// 当前选中的备忘下标。
    pub active: usize,
    /// 正文输入框是否持有键盘焦点（有焦点时岛仔不收起、不翻页）。
    pub input_focused: bool,
    /// 左侧列表第一行对应的备忘下标。
    pub(crate) list_first: usize,
    dirty: bool,
    dirty_since: Option<f64>,
    path: Option<PathBuf>,
    dir: Option<PathBuf>,
    textures: HashMap<String, egui::TextureHandle>,
    paste_held: bool,
    pub(crate) img_page: usize,
    /// 下一帧放下正文输入框的焦点（Esc / 取消编辑时置位）。
    blur: bool,
    /// 下一帧请求正文输入框获得焦点（新建备忘 / 全局快捷键呼出时置位）。
    focus_input: bool,
    /// 点了一次「删除」，等待二次确认的时间。
    delete_confirm: Option<f64>,
    /// 内置看图窗口（点缩略图打开）。
    pub(crate) viewer: Option<ImageViewer>,
}

impl Default for Memo {
    fn default() -> Self {
        Self {
            notes: vec![MemoNote::default()],
            active: 0,
            input_focused: false,
            list_first: 0,
            dirty: false,
            dirty_since: None,
            path: None,
            dir: None,
            textures: HashMap::new(),
            paste_held: false,
            img_page: 0,
            blur: false,
            focus_input: false,
            delete_confirm: None,
            viewer: None,
        }
    }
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

fn clean_images(value: Option<&serde_json::Value>) -> Vec<String> {
    value.and_then(|v| v.as_array()).map(|list| {
        list.iter().filter_map(|v| v.as_str()).filter(|name| safe_image_name(name))
            .map(str::to_owned).take(MAX_IMAGES).collect()
    }).unwrap_or_default()
}

fn clean_text(value: Option<&serde_json::Value>) -> String {
    value.and_then(|v| v.as_str()).unwrap_or("").chars().take(MAX_TEXT_CHARS).collect()
}

impl Memo {
    pub fn load() -> Self { Self::load_from(store_path(), image_dir()) }

    pub(crate) fn load_from(path: PathBuf, dir: PathBuf) -> Self {
        let mut memo = Self { path: Some(path.clone()), dir: Some(dir), ..Self::default() };
        let raw = std::fs::read(&path).unwrap_or_default();
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) {
            let mut notes = Vec::new();
            if let Some(list) = value.get("notes").and_then(|v| v.as_array()) {
                for item in list {
                    if notes.len() >= MAX_NOTES { break; }
                    notes.push(MemoNote {
                        text: clean_text(item.get("text")),
                        images: clean_images(item.get("images")),
                    });
                }
            } else if value.get("text").is_some() || value.get("images").is_some() {
                // 旧版的单条格式：{ "text": "...", "images": [...] }。
                notes.push(MemoNote { text: clean_text(value.get("text")), images: clean_images(value.get("images")) });
            }
            if !notes.is_empty() { memo.notes = notes; }
            if let Some(active) = value.get("active").and_then(|v| v.as_u64()) {
                memo.active = (active as usize).min(memo.notes.len() - 1);
            }
        }
        memo.ensure_note();
        memo.reveal_active();
        memo
    }

    fn ensure_note(&mut self) {
        if self.notes.is_empty() { self.notes.push(MemoNote::default()); }
        self.active = self.active.min(self.notes.len() - 1);
    }

    pub fn text(&self) -> &str { &self.notes[self.active.min(self.notes.len().saturating_sub(1))].text }
    pub fn images(&self) -> &[String] { &self.notes[self.active.min(self.notes.len().saturating_sub(1))].images }

    fn to_json(&self) -> Vec<u8> {
        let notes: Vec<_> = self.notes.iter().map(|note| serde_json::json!({ "text": note.text, "images": note.images })).collect();
        serde_json::to_vec(&serde_json::json!({ "active": self.active, "notes": notes })).unwrap_or_default()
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

    /// 请求下一帧把焦点放到正文输入框（全局快捷键、新建备忘时用）。
    pub(crate) fn request_input_focus(&mut self) {
        self.blur = false;
        self.focus_input = true;
    }

    /// 让左侧列表滚动到能看见当前选中的那条。
    fn reveal_active(&mut self) {
        if self.active < self.list_first { self.list_first = self.active; }
        else if self.active >= self.list_first + LIST_ROWS { self.list_first = self.active + 1 - LIST_ROWS; }
        let max_first = self.notes.len().saturating_sub(LIST_ROWS);
        self.list_first = self.list_first.min(max_first);
    }

    /// 新建一条空白备忘并切过去；达到上限时返回 false。
    pub fn add_note(&mut self) -> bool {
        self.ensure_note();
        if self.notes.len() >= MAX_NOTES { return false; }
        self.save_if_dirty();
        self.notes.push(MemoNote::default());
        self.active = self.notes.len() - 1;
        self.img_page = 0;
        self.input_focused = false;
        self.delete_confirm = None;
        self.request_input_focus();
        self.reveal_active();
        self.save();
        true
    }

    /// 删除当前这条备忘（只剩一条时清空它）。返回是否真的删掉了一条（false 表示只清空了最后一条）。
    pub fn delete_active(&mut self) -> bool {
        self.ensure_note();
        let removed_last = self.notes.len() == 1;
        let removed = self.notes.remove(self.active);
        self.delete_confirm = None;
        if self.notes.is_empty() { self.notes.push(MemoNote::default()); self.active = 0; }
        else if self.active >= self.notes.len() { self.active = self.notes.len() - 1; }
        self.img_page = 0;
        self.input_focused = false;
        self.blur = true;
        self.viewer = None;
        self.drop_unused_images(&removed.images);
        self.reveal_active();
        self.save();
        !removed_last
    }

    /// 图片不再被任何一条备忘引用时，删掉文件和缩略图缓存。
    fn drop_unused_images(&mut self, candidates: &[String]) {
        for name in candidates {
            if self.notes.iter().any(|note| note.images.contains(name)) { continue; }
            if let Some(dir) = &self.dir { let _ = std::fs::remove_file(dir.join(name)); }
            self.textures.remove(name);
        }
    }

    /// 切换到第 `index` 条备忘。
    pub fn select_note(&mut self, index: usize) {
        if index >= self.notes.len() || index == self.active { return; }
        self.save_if_dirty();
        self.active = index;
        self.img_page = 0;
        self.input_focused = false;
        self.blur = true;
        self.delete_confirm = None;
        self.reveal_active();
    }

    pub fn image_path(&self, name: &str) -> PathBuf {
        self.dir.clone().unwrap_or_else(image_dir).join(name)
    }

    /// 把一张图片编码成 PNG 存进备忘录图片目录，挂在当前这条备忘末尾。
    pub fn add_image(&mut self, image: &image::RgbaImage, now: f64) -> Result<String, String> {
        self.ensure_note();
        let active = self.active;
        if self.notes[active].images.len() >= MAX_IMAGES {
            return Err(crate::tr!("每条备忘最多放 {n} 张截图，先移除几张再贴", "Up to {n} images per note. Remove some first."; n = MAX_IMAGES).into());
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
        self.notes[active].images.push(name.clone());
        // 新贴的图翻到能看到的那一页。
        self.img_page = self.notes[active].images.len().saturating_sub(1) / THUMBS;
        self.touch(now);
        self.save();
        Ok(name)
    }

    pub fn remove_image(&mut self, name: &str) {
        let Some((note_index, position)) = self.notes.iter().enumerate()
            .find_map(|(index, note)| note.images.iter().position(|item| item == name).map(|position| (index, position))) else { return; };
        self.notes[note_index].images.remove(position);
        if note_index == self.active {
            let pages = self.notes[note_index].images.len().div_ceil(THUMBS);
            self.img_page = self.img_page.min(pages.saturating_sub(1));
        }
        if self.viewer.as_ref().is_some_and(|viewer| viewer.names.iter().any(|item| item == name)) {
            self.viewer = None;
        }
        if !self.notes.iter().any(|note| note.images.iter().any(|item| item == name)) {
            if let Some(dir) = &self.dir { let _ = std::fs::remove_file(dir.join(name)); }
            self.textures.remove(name);
        }
        self.save();
    }

    /// 在岛仔内置的看图窗口里打开当前备忘的某张截图。找不到这张图时返回 false。
    pub(crate) fn open_image_viewer(&mut self, name: &str) -> bool {
        self.ensure_note();
        let note = &self.notes[self.active];
        let Some(index) = note.images.iter().position(|item| item == name) else { return false; };
        self.viewer = Some(ImageViewer::new(note.images.clone(), index));
        true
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
    if image.width() > 360 {
        let height = (image.height() as f32 * 360.0 / image.width() as f32).round().max(1.0) as u32;
        image = image::imageops::resize(&image, 360, height, image::imageops::FilterType::Triangle);
    }
    let color = egui::ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw());
    let texture = ctx.load_texture(format!("memo-image:{name}"), color, egui::TextureOptions::LINEAR);
    cache.insert(name.to_owned(), texture.clone());
    Some(texture)
}

fn note_snippet(note: &MemoNote) -> String {
    if let Some(line) = note.text.lines().map(str::trim).find(|line| !line.is_empty()) {
        return line.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    }
    if !note.images.is_empty() {
        return crate::tr!("（图片）", "(Image)").into();
    }
    crate::tr!("新备忘", "New note").into()
}

/// 标题栏里的小胶囊按钮（毛玻璃皮肤用玻璃胶囊）。
fn header_pill<'a>(header: &Card<'a>, glassy: bool, solid: bool, x: f32, w: f32, id: &str, base: Color32, hover: Color32) -> (egui::Response, Card<'a>) {
    if glassy && !solid {
        paint::glass_capsule(header, x, 8.0, w, 20.0, id, 0.14, 0.42)
    } else {
        capsule(header, x, 8.0, w, 20.0, id, base, hover)
    }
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
    /// 读剪贴板里的图片贴进当前备忘；没有图片时给一句提示。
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

    /// 全局快捷键：直接展开岛仔的备忘录页并把光标放进正文。
    pub(crate) fn memo_quick(&mut self) {
        if !self.module_on(MEMO_PAGE) {
            self.say(crate::tr!("备忘录页面已关闭，可在「设置 › 页面管理」里开启", "The Notes page is off. Turn it on in Settings › Pages."));
            return;
        }
        self.cancel_edit();
        self.hover_lock = false;
        self.leave_since = None;
        self.show_page(MEMO_PAGE);
        self.pending.push(Cmd::Focus);
        self.memo.request_input_focus();
    }

    pub(crate) fn page_memo(&mut self, c: &Card, header: &Card, _env: &Env, _cmds: &mut Vec<Cmd>) {
        let now = self.t;
        self.memo.ensure_note();
        let count = self.memo.notes.len();
        let active = self.memo.active;

        // ---------- 标题栏按钮：新建 / 贴图 / 删除（两步确认）
        let confirming = self.memo.delete_confirm.is_some_and(|at| now - at < CONFIRM_DELETE);
        if !confirming { self.memo.delete_confirm = None; }
        let glassy = self.glassy();
        // 标题栏只放「贴图」，避开中间的日期时钟、右侧音乐快捷按钮和齿轮。
        let (paste_btn, paste_face) = header_pill(header, glassy, false, 310.0, 40.0, "memo-paste", theme::BTN, theme::BTN_HOVER);
        paste_face.centered_text(330.0, 19.0, crate::tr!("贴图", "Paste"), size::SMALL, W::Regular, theme::WHITE, H::Center);
        let mut paste_clicked = paste_btn.on_hover_text(crate::tr!("粘贴剪贴板里的截图（也可以按 Ctrl+V）", "Paste a screenshot from the clipboard (or press Ctrl+V)")).clicked();

        // ---------- 正文底板与左侧列表
        if glassy {
            paint::glass_chip(c, CARD_X, CARD_Y, 395.0, MEMO_CARD_H, 12.0, 0.05);
        } else {
            c.fill(CARD_X, CARD_Y, 395.0, MEMO_CARD_H, 12.0, theme::CARD);
        }
        c.text(20.0, 49.0, &crate::tr!("共 {} 条", "{} notes"; count), 10.0, W::Semibold, theme::GRAY, H::Left);
        c.fill(CARD_X + SIDEBAR_W, 44.0, 1.0, MEMO_CARD_H - 18.0, 0.0, Color32::from_white_alpha(16));

        let max_first = count.saturating_sub(LIST_ROWS);
        self.memo.list_first = self.memo.list_first.min(max_first);
        let first = self.memo.list_first;
        let visible = LIST_ROWS.min(count - first);
        let mut select: Option<usize> = None;
        for row in 0..visible {
            let index = first + row;
            let y = 56.0 + row as f32 * 26.0;
            let is_active = index == active;
            let hit = c.hit(17.0, y, 98.0, 24.0, ("memo-note", index));
            let (hover, _) = c.hover_t(&hit);
            if is_active {
                c.fill(17.0, y, 98.0, 24.0, 6.0, Color32::from_white_alpha(34));
            } else if hover > 0.01 {
                c.fill(17.0, y, 98.0, 24.0, 6.0, Color32::from_white_alpha((18.0 * hover) as u8));
            }
            let note = &self.memo.notes[index];
            let label = c.fit(&format!("{}. {}", index + 1, note_snippet(note)), 10.5, W::Regular, 86.0);
            let ink = if is_active { theme::WHITE } else { paint::mix(Color32::from_gray(150), theme::WHITE, hover) };
            c.centered_text(24.0, y + 12.0, &label, 10.5, W::Regular, ink, H::Left);
            if hit.clicked() { select = Some(index); }
        }

        // 列表底部的新建 / 删除（两步确认）按钮，避开标题栏的日期、音乐与设置按钮。
        let (new_btn, new_face) = capsule(c, 17.0, 194.0, 52.0, 22.0, "memo-new", theme::BTN, theme::BTN_HOVER);
        new_face.centered_text(43.0, 205.0, crate::tr!("新建", "New"), 10.5, W::Regular, theme::WHITE, H::Center);
        let new_clicked = new_btn.on_hover_text(crate::tr!("新建一条空白备忘", "Add a blank note")).clicked();
        let (del_base, del_hover) = if confirming { (Color32::from_rgb(120, 28, 36), Color32::from_rgb(150, 34, 44)) } else { (theme::BTN, theme::BTN_HOVER) };
        let (del_btn, del_face) = capsule(c, 73.0, 194.0, 42.0, 22.0, "memo-delete", del_base, del_hover);
        del_face.centered_text(94.0, 205.0, if confirming { crate::tr!("确认", "Sure") } else { crate::tr!("删除", "Delete") }, 10.5, W::Regular, theme::WHITE, H::Center);
        let del_clicked = del_btn.on_hover_text(if confirming { crate::tr!("再点一次删除这条备忘", "Click again to delete this note") } else { crate::tr!("删除当前这条备忘（图片也会一起移除）", "Delete this note and its screenshots") }).clicked();

        // ---------- 当前备忘的截图缩略图
        let dir = self.memo.dir.clone().unwrap_or_else(image_dir);
        let images: Vec<String> = self.memo.notes[active].images.clone();
        let img_count = images.len();
        let pages = img_count.div_ceil(THUMBS).max(1);
        self.memo.img_page = self.memo.img_page.min(pages - 1);
        let mut to_shelf: Option<String> = None;
        let mut remove: Option<String> = None;
        let mut open_image: Option<String> = None;
        let mut page_step: i32 = 0;

        if img_count > 0 {
            let start = self.memo.img_page * THUMBS;
            let shown: Vec<String> = images.iter().skip(start).take(THUMBS).cloned().collect();
            for (slot, name) in shown.iter().enumerate() {
                let (x, y) = (CONTENT_X + slot as f32 * (THUMB_W + 6.0), 42.0);
                c.fill(x, y, THUMB_W, THUMB_H, 8.0, Color32::from_white_alpha(16));
                if let Some(texture) = texture_for(c.ui.ctx(), &mut self.memo.textures, &dir, name) {
                    let dim = texture.size_vec2();
                    let k = ((THUMB_W - 6.0) / dim.x).min((THUMB_H - 6.0) / dim.y).min(1.0);
                    let rect = Rect::from_center_size(c.pos(x + THUMB_W / 2.0, y + THUMB_H / 2.0), Vec2::new(dim.x * k, dim.y * k));
                    c.painter.image(texture.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                }
                let tile = c.hit(x, y, THUMB_W, THUMB_H, ("memo-img", name.as_str()))
                    .on_hover_text(crate::tr!("点击查看大图", "Click to view the image"));
                let (hover, _) = c.hover_t(&tile);
                let del = c.hit(x + THUMB_W - 18.0, y, 18.0, 18.0, ("memo-img-del", name.as_str()))
                    .on_hover_text(crate::tr!("移除这张截图", "Remove this screenshot"));
                let del_hover = c.hover_t(&del).0;
                let tone = if del_hover > 0.01 { 1.0 } else { 0.6 + 0.4 * hover };
                c.circle(x + THUMB_W - 9.0, y + 9.0, 7.5, Color32::from_black_alpha((150.0 * tone) as u8));
                paint::close(c, x + THUMB_W - 9.0, y + 9.0, 2.2, paint::alpha(theme::WHITE, tone));
                let mut clicked_shelf = false;
                if hover > 0.02 && del_hover <= 0.01 {
                    let shelf = c.hit(x + 3.0, y + THUMB_H - 19.0, 52.0, 16.0, ("memo-img-shelf", name.as_str()))
                        .on_hover_text(crate::tr!("把这张截图放进置物架（会另存一份）", "Copy this screenshot to the shelf"));
                    let sh = c.hover_t(&shelf).0;
                    c.fill(x + 3.0, y + THUMB_H - 18.0, 52.0, 16.0, 8.0, Color32::from_black_alpha((195.0 * hover) as u8));
                    c.centered_text(x + 29.0, y + THUMB_H - 9.3, crate::tr!("存置物架", "To shelf"), 9.5, W::Semibold, paint::mix(Color32::from_gray(225), theme::WHITE, sh.max(hover * 0.4)), H::Center);
                    clicked_shelf = shelf.clicked();
                }
                if del.clicked() { remove = Some(name.clone()); }
                else if clicked_shelf { to_shelf = Some(name.clone()); }
                else if tile.clicked() { open_image = Some(name.clone()); }
            }
            if pages > 1 {
                // 右侧翻页：‹ 1/2 ›
                // 缩略图翻页控件留在右翻页箭头（x≥385）左侧，避免点击被翻页箭头抢走。
                let prev = c.hit(356.0, 44.0, 24.0, 24.0, "memo-page-prev").on_hover_text(crate::tr!("前面的截图", "Previous screenshots"));
                let next = c.hit(356.0, 78.0, 24.0, 24.0, "memo-page-next").on_hover_text(crate::tr!("后面的截图", "More screenshots"));
                let can_prev = self.memo.img_page > 0;
                let can_next = self.memo.img_page + 1 < pages;
                let ph = c.hover_t(&prev).0;
                let nh = c.hover_t(&next).0;
                let ink = |on: bool, hover: f32| if on { paint::mix(theme::GRAY, theme::WHITE, hover) } else { Color32::from_gray(80) };
                c.centered_text(368.0, 56.0, "‹", 16.0, W::Bold, ink(can_prev, ph), H::Center);
                c.centered_text(368.0, 88.0, "›", 16.0, W::Bold, ink(can_next, nh), H::Center);
                c.centered_text(368.0, 72.0, &format!("{}/{}", self.memo.img_page + 1, pages), 9.5, W::Regular, theme::GRAY, H::Center);
                if prev.clicked() && can_prev { page_step -= 1; }
                if next.clicked() && can_next { page_step += 1; }
            }
        }

        // 正文输入区（文字由 egui 文本框叠在上面画）。切页过渡时画的是旧页面，不能把输入框叠到新页上。
        let current = self.page == MEMO_PAGE;
        let text_y = if img_count > 0 { 108.0 } else { 42.0 };
        let text_bottom = CARD_Y + MEMO_CARD_H - 8.0;
        if c.live && current {
            self.memo_input_rect = Some(c.rect(CONTENT_X, text_y, CONTENT_W, text_bottom - text_y));
        }

        // Ctrl+V 贴截图：剪贴板只有图片时 egui 收不到按键，靠定时醒来查看系统按键。
        let down = c.live && current && self.open && ctrl_v_down();
        let edge = down && !self.memo.paste_held;
        self.memo.paste_held = down;
        if edge { paste_clicked = true; }
        if c.live && current {
            c.ui.ctx().request_repaint_after(Duration::from_millis((PASTE_POLL * 1000.0) as u64));
        }

        // ---------- 应用点击行为（都放在画完之后，避免借用冲突）
        if new_clicked {
            if !self.memo.add_note() {
                self.say(crate::tr!("最多保留 {n} 条备忘，先删掉几条吧", "Up to {n} notes. Delete some first."; n = MAX_NOTES));
            }
        }
        if del_clicked {
            if confirming {
                if self.memo.delete_active() { self.say(crate::tr!("已删除这条备忘", "Note deleted")); }
                else { self.say(crate::tr!("已清空当前备忘", "Note cleared")); }
            } else {
                self.memo.delete_confirm = Some(now);
            }
        }
        if let Some(index) = select { self.memo.select_note(index); }
        if paste_clicked { self.memo_paste(edge); }
        if let Some(name) = to_shelf {
            match add_to_shelf(&self.memo, &mut self.shelf, &name) {
                Ok(_) => self.say(crate::tr!("已加入置物架", "Added to the shelf")),
                Err(error) => self.say(crate::tr!("加入置物架失败：{}", "Could not add to the shelf: {}"; error)),
            }
        }
        if let Some(name) = remove { self.memo.remove_image(&name); }
        if let Some(name) = open_image {
            if !self.memo.image_path(&name).exists() {
                self.say(crate::tr!("图片文件已不存在", "The image file is missing"));
            } else if !self.memo.open_image_viewer(&name) {
                self.say(crate::tr!("图片文件已不存在", "The image file is missing"));
            }
        }
        if page_step != 0 {
            let pages = self.memo.notes[self.memo.active].images.len().div_ceil(THUMBS).max(1);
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
        let requesting_focus = self.memo.focus_input;
        if requesting_focus {
            self.memo.focus_input = false;
            ui.memory_mut(|memory| memory.request_focus(id));
        }
        self.memo.ensure_note();
        let active = self.memo.active;
        let mut text = std::mem::take(&mut self.memo.notes[active].text);
        // 文本框铺满整块正文区，点任意空白处都能开始写（行数不够的话只有顶部几行能点）。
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
        if text != self.memo.notes[active].text {
            self.memo.notes[active].text = text;
            self.memo.touch(self.t);
        }
        let focused = ui.memory(|memory| memory.has_focus(id));
        let lost_window = ui.input(|input| input.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false))));
        if !requesting_focus && (response.clicked_elsewhere() || lost_window) && focused {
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

// ---------------------------------------------------------------- 内置看图窗口

/// 加载查看大图用的贴图（最多缩到 4096 边长，避免超大截图撑爆显存）。
fn viewer_texture(ctx: &egui::Context, path: &Path, name: &str) -> Option<(String, egui::TextureHandle, Vec2)> {
    let mut image = image::open(path).ok()?.to_rgba8();
    let (width, height) = image.dimensions();
    if width.max(height) > VIEWER_MAX_SIDE {
        let k = VIEWER_MAX_SIDE as f32 / width.max(height) as f32;
        image = image::imageops::resize(&image,
            ((width as f32 * k).round() as u32).max(1), ((height as f32 * k).round() as u32).max(1),
            image::imageops::FilterType::Triangle);
    }
    let size = Vec2::new(image.width() as f32, image.height() as f32);
    let color = egui::ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw());
    let texture = ctx.load_texture(format!("memo-viewer:{name}"), color, egui::TextureOptions::LINEAR);
    Some((name.to_owned(), texture, size))
}

impl App {
    /// 岛仔自己内置的看图窗口：点备忘录缩略图后打开，不依赖系统图片查看器。
    pub fn memo_viewer_ui(&mut self, ctx: &egui::Context) {
        let Some(mut viewer) = self.memo.viewer.take() else { return; };
        let dir = self.memo.dir.clone().unwrap_or_else(image_dir);
        let mut keep = true;
        let mut external: Option<PathBuf> = None;
        let id = egui::ViewportId::from_hash_of("daozai-memo-viewer");

        ctx.show_viewport_immediate(id, egui::ViewportBuilder::default()
            .with_title(crate::tr!("查看图片 · 岛仔", "Image viewer · Daozai"))
            .with_icon(theme::app_icon())
            .with_inner_size([960.0, 700.0])
            .with_min_inner_size([480.0, 360.0])
            .with_visible(false)
            .with_active(false)
            .with_window_level(egui::WindowLevel::Normal), |ctx, _| {
            if std::mem::take(&mut viewer.focus) {
                // 首帧先交换缓冲再显示，避免闪过一帧空白窗口。
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                if let Some(command) = egui::ViewportCommand::center_on_screen(ctx) {
                    ctx.send_viewport_cmd(command);
                }
            }
            if ctx.input(|input| input.viewport().close_requested()) { keep = false; }

            // 键盘：Esc 关闭，←/→ 或 A/D 切换同一条备忘的其他截图，0 适应窗口，1 原始大小，+/- 缩放。
            let (esc, prev_key, next_key, fit_key, actual_key, zoom_in_key, zoom_out_key) = ctx.input(|input| (
                input.key_pressed(egui::Key::Escape),
                input.key_pressed(egui::Key::ArrowLeft) || input.key_pressed(egui::Key::A),
                input.key_pressed(egui::Key::ArrowRight) || input.key_pressed(egui::Key::D),
                input.key_pressed(egui::Key::Num0),
                input.key_pressed(egui::Key::Num1),
                input.key_pressed(egui::Key::Plus) || input.key_pressed(egui::Key::Equals),
                input.key_pressed(egui::Key::Minus),
            ));
            if esc { keep = false; }
            if prev_key { viewer.step(-1); }
            if next_key { viewer.step(1); }
            if fit_key { viewer.fit(); }
            if actual_key { viewer.actual(); }
            let mut zoom_cmd: Option<f32> = if zoom_in_key { Some(1.25) } else if zoom_out_key { Some(0.8) } else { None };

            let original = ctx.style();
            let mut style = (*original).clone();
            style.visuals = egui::Visuals::dark();
            ctx.set_style(style);

            egui::TopBottomPanel::top("memo-viewer-bar")
                .frame(egui::Frame::new().fill(Color32::from_rgb(30, 30, 34)).inner_margin(egui::Margin::symmetric(12, 7)))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let count = viewer.names.len();
                        if ui.add_enabled(viewer.index > 0, egui::Button::new("◀"))
                            .on_hover_text(crate::tr!("上一张（←）", "Previous (←)")).clicked() { viewer.step(-1); }
                        ui.label(egui::RichText::new(format!("{} / {}", viewer.index + 1, count.max(1))).color(Color32::from_gray(225)));
                        if ui.add_enabled(viewer.index + 1 < count, egui::Button::new("▶"))
                            .on_hover_text(crate::tr!("下一张（→）", "Next (→)")).clicked() { viewer.step(1); }
                        ui.separator();
                        if ui.button(crate::tr!("适应窗口", "Fit"))
                            .on_hover_text(crate::tr!("整张图缩放到窗口大小（0）", "Fit the image to the window (0)")).clicked() { viewer.fit(); }
                        if ui.button("1:1")
                            .on_hover_text(crate::tr!("按原始大小显示（1）", "Show at original size (1)")).clicked() { viewer.actual(); }
                        if ui.button("−").on_hover_text(crate::tr!("缩小（-）", "Zoom out (-)")).clicked() { zoom_cmd = Some(0.8); }
                        if ui.button("+").on_hover_text(crate::tr!("放大（+）", "Zoom in (+)")).clicked() { zoom_cmd = Some(1.25); }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(crate::tr!("关闭", "Close")).on_hover_text("Esc").clicked() { keep = false; }
                            let path = dir.join(viewer.current_name());
                            if ui.button(crate::tr!("系统打开", "Open externally"))
                                .on_hover_text(crate::tr!("用系统默认程序打开这张图片", "Open this image with the default app")).clicked() { external = Some(path); }
                            ui.label(egui::RichText::new(viewer.current_name()).size(11.5).color(Color32::from_gray(150)));
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(Color32::from_rgb(18, 18, 20)).inner_margin(0))
                .show(ctx, |ui| {
                    let rect = ui.max_rect();
                    let response = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                    let name = viewer.current_name().to_owned();
                    let path = dir.join(&name);
                    if viewer.texture.as_ref().map_or(true, |(cached, _, _)| cached != &name) {
                        viewer.texture = viewer_texture(ctx, &path, &name);
                    }
                    let Some((_, texture, img_size)) = &viewer.texture else {
                        let message = crate::tr!("图片文件不存在或无法打开", "The image is missing or could not be opened");
                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, message, egui::FontId::proportional(16.0), Color32::from_gray(185));
                        ui.painter().text(rect.center() + Vec2::new(0.0, 26.0), egui::Align2::CENTER_CENTER, path.display().to_string(), egui::FontId::proportional(11.5), Color32::from_gray(120));
                        return;
                    };
                    let img_size = *img_size;
                    let texture = texture.clone();
                    // 与窗口边缘留一点空隙，整张图默认完整显示。
                    let fit = ((rect.width() - 32.0).max(1.0) / img_size.x)
                        .min((rect.height() - 32.0).max(1.0) / img_size.y)
                        .clamp(VIEWER_MIN_SCALE, 1.0);
                    let center = rect.center();

                    if let Some(factor) = zoom_cmd {
                        viewer.zoom_around(factor, fit, response.hover_pos().unwrap_or(center), center);
                    }
                    if response.hovered() {
                        let scroll = ui.input(|input| input.raw_scroll_delta.y);
                        if scroll.abs() > 0.01 {
                            viewer.zoom_around((scroll * 0.0015).exp(), fit, response.hover_pos().unwrap_or(center), center);
                        }
                    }
                    if response.double_clicked() {
                        if viewer.scale.is_none() { viewer.actual(); } else { viewer.fit(); }
                    }
                    if response.dragged() {
                        viewer.pan += response.drag_delta();
                    }
                    let scale = viewer.scale.unwrap_or(fit).clamp(VIEWER_MIN_SCALE, VIEWER_MAX_SCALE);
                    let scaled = img_size * scale;
                    viewer.clamp_pan(scaled, rect.size());

                    let painter = ui.painter().with_clip_rect(rect);
                    let img_rect = Rect::from_center_size(center + viewer.pan, scaled);
                    painter.image(texture.id(), img_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);

                    // 底部提示条：缩放比例、第几张，以及操作方式。
                    let tip = crate::tr!("{}% · {} / {} · 滚轮缩放 · 拖动平移 · ←/→ 切换 · Esc 关闭",
                        "{}% · {} / {} · Wheel to zoom · Drag to pan · ←/→ to switch · Esc to close";
                        (scale * 100.0).round() as i32, viewer.index + 1, viewer.names.len().max(1));
                    let galley = painter.layout_no_wrap(tip, egui::FontId::proportional(11.5), Color32::from_gray(225));
                    let pos = rect.right_bottom() - Vec2::new(12.0, 10.0) - galley.size();
                    let chip = Rect::from_min_size(pos - Vec2::new(8.0, 5.0), galley.size() + Vec2::new(16.0, 10.0));
                    painter.rect_filled(chip, 8.0, Color32::from_black_alpha(150));
                    painter.galley(pos, galley, Color32::WHITE);

                    if response.dragged() { ctx.set_cursor_icon(egui::CursorIcon::Grabbing); }
                    else if response.hovered() { ctx.set_cursor_icon(egui::CursorIcon::Grab); }
                });

            ctx.set_style(original);
        });

        if keep { self.memo.viewer = Some(viewer); } else { self.memo.viewer = None; }
        let mut asked_external = false;
        if let Some(path) = external {
            asked_external = true;
            if path.exists() { self.pending.push(Cmd::Open(path)); }
            else { self.say(crate::tr!("图片文件已不存在", "The image file is missing")); }
        }
        // 看图窗口关闭或请求系统打开时才需要主动重绘；保持打开时靠输入事件驱动，避免空转。
        if !keep || asked_external { ctx.request_repaint(); }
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
    fn memo_round_trips_and_migrates_old_formats() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("memo.json");
        let image_dir = dir.join("memo");
        let mut memo = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(memo.notes.len(), 1);
        assert!(memo.text().is_empty() && memo.images().is_empty());
        memo.notes[0].text = "第一条备忘\n第二行".into();
        memo.notes[0].images = vec!["img-1.png".into()];
        assert!(memo.add_note());
        memo.notes[1].text = "第二条".into();
        memo.save();

        let reopened = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(reopened.notes.len(), 2);
        assert_eq!(reopened.notes[0].text, "第一条备忘\n第二行");
        assert_eq!(reopened.notes[0].images, vec!["img-1.png".to_string()]);
        assert_eq!(reopened.notes[1].text, "第二条");

        // 旧版单条格式自动迁移成一条备忘，危险路径被丢弃。
        std::fs::write(&path, r#"{"text":"旧数据","images":["ok.png","../evil.png","a/b.png",".hidden"]}"#).unwrap();
        let migrated = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(migrated.notes.len(), 1);
        assert_eq!(migrated.text(), "旧数据");
        assert_eq!(migrated.images(), ["ok.png"]);

        // 早期版本的 notes 数组也能读入。
        std::fs::write(&path, r#"{"notes":[{"id":1,"text":"旧版一","images":[]},{"id":2,"text":"旧版二","images":["a.png"]}]}"#).unwrap();
        let legacy = Memo::load_from(path, image_dir);
        assert_eq!(legacy.notes.len(), 2);
        assert_eq!(legacy.notes[1].text, "旧版二");
        assert_eq!(legacy.notes[1].images, vec!["a.png".to_string()]);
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
        assert_eq!(memo.images(), [name.clone()]);
        // 立刻写盘：重新打开还在。
        let mut reopened = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(reopened.images(), [name.clone()]);

        // 存到置物架的是另存的一份，删掉备忘录图片后置物架里的文件仍在。
        let mut shelf = crate::model::Shelf::default();
        let copied = add_to_shelf(&reopened, &mut shelf, &name).unwrap();
        assert!(copied.exists() && shelf.items.contains(&copied));
        reopened.remove_image(&name);
        assert!(reopened.images().is_empty());
        assert!(!image_dir.join(&name).exists());
        assert!(copied.exists());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_file(copied);
    }

    #[test]
    fn multiple_notes_keep_their_own_text_images_and_clean_up_on_delete() {
        let dir = temp_dir("notes");
        let path = dir.join("memo.json");
        let image_dir = dir.join("memo");
        let mut memo = Memo::load_from(path.clone(), image_dir.clone());
        memo.notes[0].text = "第一条".into();
        let first_image = memo.add_image(&image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255])), 0.0).unwrap();
        assert!(memo.add_note());
        assert_eq!(memo.notes.len(), 2);
        assert_eq!(memo.active, 1);
        assert!(memo.text().is_empty());
        memo.notes[1].text = "第二条".into();
        let second_image = memo.add_image(&image::RgbaImage::from_pixel(2, 2, image::Rgba([4, 5, 6, 255])), 0.0).unwrap();
        assert_eq!(memo.images(), [second_image.clone()]);
        memo.save();

        let reopened = Memo::load_from(path.clone(), image_dir.clone());
        assert_eq!(reopened.notes.len(), 2);
        assert_eq!(reopened.notes[0].text, "第一条");
        assert_eq!(reopened.notes[0].images, vec![first_image.clone()]);
        assert_eq!(reopened.notes[1].text, "第二条");
        assert_eq!(reopened.notes[1].images, vec![second_image.clone()]);

        // 删除第一条后，它的图片文件被清理，第二条不受影响。
        let mut memo = reopened;
        memo.select_note(0);
        assert!(memo.delete_active());
        assert_eq!(memo.notes.len(), 1);
        assert_eq!(memo.text(), "第二条");
        assert_eq!(memo.images(), [second_image.clone()]);
        assert!(!image_dir.join(&first_image).exists());
        assert!(image_dir.join(&second_image).exists());

        // 删掉最后一条：保留一条空白备忘，图片文件也清掉。
        assert!(!memo.delete_active());
        assert_eq!(memo.notes.len(), 1);
        assert!(memo.text().is_empty());
        assert!(memo.images().is_empty());
        assert!(!image_dir.join(&second_image).exists());

        // 新建到上限后不会再增加。
        for _ in 1..MAX_NOTES { assert!(memo.add_note()); }
        assert_eq!(memo.notes.len(), MAX_NOTES);
        assert!(!memo.add_note());
        let _ = std::fs::remove_dir_all(dir);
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
        memo.notes[0].text = "稍后保存".into();
        memo.touch(10.0);
        memo.flush(10.2);
        assert!(!path.exists(), "刚改完不立刻写盘");
        memo.flush(11.0);
        assert!(path.exists(), "停顿后落盘");
        assert_eq!(Memo::load_from(path, dir.join("memo")).text(), "稍后保存");
        let _ = std::fs::remove_dir_all(dir);
    }
}

use core::mem::size_of;
use core::ptr::{null, null_mut};
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DoDragDrop, IDropSource, IDropSource_Impl,
    OleInitialize,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{
    ILClone, ILCreateFromPathW, ILFindLastID, ILFree, ILRemoveLastID, SHCreateDataObject,
};
use windows::core::{BOOL as WIN_BOOL, HRESULT, PCWSTR, implement};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::System::DataExchange::EmptyClipboard;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::{DROPFILES, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::clipboard::{ClipboardController, open_clipboard_with_retry, set_global_clipboard_data};
use crate::share::ShareFileMeta;
use crate::{AppWindow, ShelfFileItem, win32};

pub const MAX_SHELF_ITEMS: usize = 20;
const CF_HDROP: u32 = 15;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShelfKind {
    Image = 0,
    Pdf = 1,
    Code = 2,
    Archive = 3,
    Video = 4,
    Folder = 5,
    File = 6,
}

#[derive(Clone, Debug)]
struct ShelfEntry {
    path: PathBuf,
    name: String,
    size_label: String,
    is_dir: bool,
    ext_badge: String,
    kind: ShelfKind,
}

impl ShelfEntry {
    fn to_ui_item(&self) -> ShelfFileItem {
        ShelfFileItem {
            name: SharedString::from(self.name.as_str()),
            size: SharedString::from(self.size_label.as_str()),
            ext: SharedString::from(self.ext_badge.as_str()),
            kind: self.kind as i32,
        }
    }
}

#[implement(IDropSource)]
struct ShelfDropSource;

impl IDropSource_Impl for ShelfDropSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: WIN_BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if !grfkeystate.contains(MK_LBUTTON) {
            return DRAGDROP_S_DROP;
        }
        HRESULT(0)
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn path_to_wide_null(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str()
        .encode_wide()
        .chain(core::iter::once(0))
        .collect()
}

fn normalize_path_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_lowercase()
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        let kb = b / KB;
        if kb < 10.0 {
            format!("{kb:.1} KB")
        } else {
            format!("{kb:.0} KB")
        }
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.1} GB", b / GB)
    }
}

pub fn classify_path(path: &Path, is_dir: bool) -> (ShelfKind, String) {
    if is_dir {
        return (ShelfKind::Folder, String::from("DIR"));
    }

    let ext_raw = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .trim();
    let ext_lower = ext_raw.to_ascii_lowercase();

    let kind = match ext_lower.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "ico" | "avif" | "tif"
        | "tiff" | "heic" => ShelfKind::Image,
        "pdf" => ShelfKind::Pdf,
        "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "c" | "cpp"
        | "cc" | "h" | "hpp" | "cs" | "java" | "kt" | "swift" | "rb" | "php" | "html"
        | "css" | "scss" | "json" | "toml" | "yaml" | "yml" | "xml" | "md" | "sql" | "sh"
        | "ps1" | "bat" | "cmd" | "slint" => ShelfKind::Code,
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "cab" | "iso" => {
            ShelfKind::Archive
        }
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "flv" | "m4v" => ShelfKind::Video,
        _ => ShelfKind::File,
    };

    let badge = if ext_raw.is_empty() {
        String::from("FILE")
    } else {
        let upper = ext_raw.to_ascii_uppercase();
        if upper.chars().count() > 5 {
            upper.chars().take(5).collect()
        } else {
            upper
        }
    };

    (kind, badge)
}

/// Inspects ONLY filesystem metadata (never opens or reads file bytes into RAM).
fn build_entry_from_disk(path: PathBuf) -> Option<ShelfEntry> {
    let meta = std::fs::metadata(&path).ok()?;
    let is_dir = meta.is_dir();
    let (kind, ext_badge) = classify_path(&path, is_dir);
    let size_label = if is_dir {
        String::from("Folder")
    } else {
        format_file_size(meta.len())
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());

    Some(ShelfEntry {
        path,
        name,
        size_label,
        is_dir,
        ext_badge,
        kind,
    })
}

fn shelf_storage_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    let new_path = PathBuf::from(&local_app_data).join("Taskpill").join("shelf.txt");
    if !new_path.exists() {
        let legacy_path = PathBuf::from(local_app_data).join("notchrs").join("shelf.txt");
        if legacy_path.is_file() {
            if let Some(parent) = new_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::copy(&legacy_path, &new_path);
        }
    }
    Some(new_path)
}

fn load_paths_from_file(storage_path: &Path) -> Vec<PathBuf> {
    let Ok(contents) = std::fs::read_to_string(storage_path) else {
        return Vec::new();
    };
    contents
        .lines()
        .map(|line| line.trim_end_matches('\r').trim())
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn save_entries_to_file(storage_path: &Path, entries: &[ShelfEntry]) {
    if let Some(parent) = storage_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut out = String::new();
    for entry in entries {
        let s = entry.path.to_string_lossy();
        if !s.contains('\n') && !s.contains('\r') {
            out.push_str(&s);
            out.push('\n');
        }
    }
    let _ = std::fs::write(storage_path, out);
}

fn write_hdrop_to_clipboard(hwnd: windows_sys::Win32::Foundation::HWND, path: &Path) -> bool {
    let wide_path = path_to_wide_null(path);
    let header_size = size_of::<DROPFILES>();
    // Double-NUL terminated list: `wide_path` already has 1 trailing NUL, add 1 more u16 NUL.
    let total_bytes = header_size + (wide_path.len() + 1) * size_of::<u16>();
    let mut buf = vec![0u8; total_bytes];

    let drop_files = DROPFILES {
        pFiles: header_size as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: 0,
        fWide: 1,
    };

    unsafe {
        core::ptr::copy_nonoverlapping(
            (&raw const drop_files).cast::<u8>(),
            buf.as_mut_ptr(),
            header_size,
        );
        core::ptr::copy_nonoverlapping(
            wide_path.as_ptr().cast::<u8>(),
            buf.as_mut_ptr().add(header_size),
            wide_path.len() * size_of::<u16>(),
        );
    }

    let Some(_guard) = open_clipboard_with_retry(hwnd) else {
        return false;
    };
    unsafe {
        if EmptyClipboard() == 0 {
            return false;
        }
        set_global_clipboard_data(CF_HDROP, &buf)
    }
}

fn parse_open_file_dialog_buffer(buf: &[u16]) -> Vec<PathBuf> {
    let mut segments = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let Some(rel_end) = buf[start..].iter().position(|&c| c == 0) else {
            break;
        };
        let end = start + rel_end;
        if end == start {
            break;
        }
        segments.push(OsString::from_wide(&buf[start..end]));
        start = end + 1;
    }

    match segments.len() {
        0 => Vec::new(),
        1 => vec![PathBuf::from(&segments[0])],
        _ => {
            let dir = PathBuf::from(&segments[0]);
            segments[1..].iter().map(|name| dir.join(name)).collect()
        }
    }
}

thread_local! {
    static SHELF_UI: RefCell<Option<Weak<ShelfController>>> = const { RefCell::new(None) };
}

static PICKER_OPEN: AtomicBool = AtomicBool::new(false);

pub struct ShelfController {
    model: Rc<VecModel<ShelfFileItem>>,
    entries: RefCell<Vec<ShelfEntry>>,
    copied_reset_timer: Timer,
    ole_initialized: Cell<bool>,
    drag_out_active: Cell<bool>,
    on_change: RefCell<Option<Rc<dyn Fn(Vec<ShareFileMeta>)>>>,
}

impl ShelfController {
    pub fn new(app: &AppWindow) -> Rc<Self> {
        let model = Rc::new(VecModel::default());
        app.set_shelf_files(ModelRc::from(model.clone()));
        let ctrl = Rc::new(Self {
            model,
            entries: RefCell::new(Vec::new()),
            copied_reset_timer: Timer::default(),
            ole_initialized: Cell::new(false),
            drag_out_active: Cell::new(false),
            on_change: RefCell::new(None),
        });
        SHELF_UI.with(|cell| {
            *cell.borrow_mut() = Some(Rc::downgrade(&ctrl));
        });
        ctrl.load_from_disk();
        ctrl
    }

    pub fn set_on_change(&self, cb: Rc<dyn Fn(Vec<ShareFileMeta>)>) {
        *self.on_change.borrow_mut() = Some(cb);
    }

    pub fn snapshot_for_share(&self) -> Vec<ShareFileMeta> {
        self.entries
            .borrow()
            .iter()
            .map(|e| ShareFileMeta {
                path: e.path.clone(),
                name: e.name.clone(),
                size_label: e.size_label.clone(),
                is_dir: e.is_dir,
            })
            .collect()
    }

    pub fn add_uploaded_path(path: PathBuf) {
        SHELF_UI.with(|cell| {
            if let Some(ctrl) = cell.borrow().as_ref().and_then(|w| w.upgrade()) {
                ctrl.add_paths(vec![path]);
            }
        });
    }

    fn notify_changed(&self) {
        if let Some(cb) = self.on_change.borrow().as_ref() {
            cb(self.snapshot_for_share());
        }
    }

    pub fn is_drag_out_active(&self) -> bool {
        self.drag_out_active.get()
    }

    fn persist(&self) {
        if let Some(storage_path) = shelf_storage_path() {
            let entries = self.entries.borrow();
            save_entries_to_file(&storage_path, &entries);
        }
        self.notify_changed();
    }

    fn load_from_disk(&self) {
        let Some(storage_path) = shelf_storage_path() else {
            return;
        };
        let saved_paths = load_paths_from_file(&storage_path);
        if saved_paths.is_empty() {
            return;
        }

        let mut loaded = Vec::with_capacity(MAX_SHELF_ITEMS);
        let mut seen_keys = Vec::with_capacity(MAX_SHELF_ITEMS);
        let mut skipped_missing = false;

        for path in saved_paths {
            let key = normalize_path_key(&path);
            if seen_keys.iter().any(|k| k == &key) {
                skipped_missing = true;
                continue;
            }
            if let Some(entry) = build_entry_from_disk(path) {
                seen_keys.push(key);
                loaded.push(entry);
                if loaded.len() >= MAX_SHELF_ITEMS {
                    break;
                }
            } else {
                skipped_missing = true;
            }
        }

        let ui_items: Vec<ShelfFileItem> = loaded.iter().map(ShelfEntry::to_ui_item).collect();
        *self.entries.borrow_mut() = loaded;
        self.model.set_vec(ui_items);

        if skipped_missing {
            self.persist();
        }
    }

    /// Processes pending `WM_DROPFILES` paths queued by `notch_wndproc`.
    pub fn poll_dirty_update(&self, app: &AppWindow) {
        let paths = win32::take_dropped_paths();
        if paths.is_empty() {
            return;
        }
        if self.add_paths(paths) > 0 {
            app.set_active_tab(4);
            app.set_shelf_copied_index(-1);
        }
        app.set_is_shelf_drop_hover(false);
    }

    /// Inserts paths newest-first, deduplicating by path and capping at `MAX_SHELF_ITEMS`.
    pub fn add_paths(&self, paths: Vec<PathBuf>) -> usize {
        if paths.is_empty() {
            return 0;
        }

        let mut added = 0usize;
        {
            let mut entries = self.entries.borrow_mut();
            for path in paths.into_iter().rev() {
                let Some(entry) = build_entry_from_disk(path) else {
                    continue;
                };
                let key = normalize_path_key(&entry.path);
                if let Some(existing_idx) = entries
                    .iter()
                    .position(|e| normalize_path_key(&e.path) == key)
                {
                    entries.remove(existing_idx);
                    self.model.remove(existing_idx);
                }
                let ui_item = entry.to_ui_item();
                entries.insert(0, entry);
                self.model.insert(0, ui_item);
                added += 1;
            }

            while entries.len() > MAX_SHELF_ITEMS {
                entries.pop();
                let last = self.model.row_count().saturating_sub(1);
                self.model.remove(last);
            }
        }

        if added > 0 {
            self.persist();
        }
        added
    }

    pub fn remove_item(&self, app: &AppWindow, idx: usize) {
        {
            let mut entries = self.entries.borrow_mut();
            if idx >= entries.len() {
                return;
            }
            entries.remove(idx);
            self.model.remove(idx);
        }
        app.set_shelf_copied_index(-1);
        self.persist();
        win32::trim_working_set();
    }

    pub fn clear(&self, app: &AppWindow) {
        self.entries.borrow_mut().clear();
        self.model.set_vec(Vec::new());
        app.set_shelf_copied_index(-1);
        self.persist();
        win32::trim_working_set();
    }

    pub fn copy_item_to_clipboard(
        &self,
        app: &AppWindow,
        clipboard_ctrl: &ClipboardController,
        idx: usize,
    ) -> bool {
        let path = {
            let entries = self.entries.borrow();
            let Some(entry) = entries.get(idx) else {
                return false;
            };
            entry.path.clone()
        };
        if !path.exists() {
            return false;
        }

        let ok = clipboard_ctrl.run_suppressed_write(|hwnd| write_hdrop_to_clipboard(hwnd, &path));
        if ok {
            app.set_shelf_copied_index(idx as i32);
            let weak = app.as_weak();
            self.copied_reset_timer
                .start(TimerMode::SingleShot, Duration::from_millis(1400), move || {
                    if let Some(app) = weak.upgrade() {
                        app.set_shelf_copied_index(-1);
                    }
                });
        }
        ok
    }

    pub fn open_item(&self, idx: usize) {
        let path = {
            let entries = self.entries.borrow();
            let Some(entry) = entries.get(idx) else {
                return;
            };
            entry.path.clone()
        };
        if !path.exists() {
            return;
        }
        let verb = to_wide_null("open");
        let file = path_to_wide_null(&path);
        unsafe {
            ShellExecuteW(
                null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn reveal_item(&self, idx: usize) {
        let path = {
            let entries = self.entries.borrow();
            let Some(entry) = entries.get(idx) else {
                return;
            };
            entry.path.clone()
        };
        if !path.exists() {
            return;
        }
        let verb = to_wide_null("open");
        let exe = to_wide_null("explorer.exe");
        let args = to_wide_null(&format!("/select,\"{}\"", path.display()));
        unsafe {
            ShellExecuteW(
                null_mut(),
                verb.as_ptr(),
                exe.as_ptr(),
                args.as_ptr(),
                null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn open_file_picker(&self) {
        if PICKER_OPEN
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        std::thread::spawn(|| {
            let filter = to_wide_null("All Files (*.*)\0*.*\0");
            let title = to_wide_null("Add Files to Shelf");
            let mut file_buf = vec![0u16; 32768];
            let mut ofn: OPENFILENAMEW = unsafe { core::mem::zeroed() };
            ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
            ofn.hwndOwner = null_mut();
            ofn.lpstrFilter = filter.as_ptr();
            ofn.nFilterIndex = 1;
            ofn.lpstrFile = file_buf.as_mut_ptr();
            ofn.nMaxFile = file_buf.len() as u32;
            ofn.lpstrTitle = title.as_ptr();
            ofn.Flags = OFN_ALLOWMULTISELECT
                | OFN_EXPLORER
                | OFN_FILEMUSTEXIST
                | OFN_PATHMUSTEXIST
                | OFN_NOCHANGEDIR;

            let accepted = unsafe { GetOpenFileNameW(&mut ofn) } != 0;
            PICKER_OPEN.store(false, Ordering::Release);

            if !accepted {
                return;
            }
            let picked = parse_open_file_dialog_buffer(&file_buf);
            if picked.is_empty() {
                return;
            }

            let _ = slint::invoke_from_event_loop(move || {
                SHELF_UI.with(|cell| {
                    if let Some(ctrl) = cell.borrow().as_ref().and_then(|w| w.upgrade()) {
                        ctrl.add_paths(picked);
                    }
                });
            });
        });
    }

    /// Schedules native Win32 OLE drag-out on the next event-loop turn so Slint
    /// completes its `TouchArea` pointer event before `DoDragDrop` starts its modal loop.
    pub fn schedule_drag_out(idx: usize) {
        let _ = slint::invoke_from_event_loop(move || {
            SHELF_UI.with(|cell| {
                if let Some(ctrl) = cell.borrow().as_ref().and_then(|w| w.upgrade()) {
                    ctrl.start_native_drag_out(idx);
                }
            });
        });
    }

    /// Initiates a native Win32 OLE drag-out via `SHCreateDataObject` + `DoDragDrop`.
    /// Must be called on the UI thread (outside any Slint `TouchArea` callback re-entrancy).
    pub fn start_native_drag_out(&self, idx: usize) {
        let path = {
            let entries = self.entries.borrow();
            let Some(entry) = entries.get(idx) else {
                return;
            };
            entry.path.clone()
        };
        if !path.exists() {
            return;
        }

        if !self.ole_initialized.get() {
            unsafe {
                let _ = OleInitialize(None);
            }
            self.ole_initialized.set(true);
        }

        let wide_path = path_to_wide_null(&path);
        let full_pidl = unsafe { ILCreateFromPathW(PCWSTR(wide_path.as_ptr())) };
        if full_pidl.is_null() {
            return;
        }

        let parent_pidl = unsafe { ILClone(full_pidl) };
        if parent_pidl.is_null() {
            unsafe {
                ILFree(Some(full_pidl));
            }
            return;
        }
        unsafe {
            let _ = ILRemoveLastID(Some(parent_pidl));
        }
        let child_pidl = unsafe { ILFindLastID(full_pidl) };
        if child_pidl.is_null() {
            unsafe {
                ILFree(Some(parent_pidl));
                ILFree(Some(full_pidl));
            }
            return;
        }

        let child_slice = [child_pidl as *const _];
        let data_obj: Result<IDataObject, _> =
            unsafe { SHCreateDataObject(Some(parent_pidl as *const _), Some(&child_slice), None) };

        unsafe {
            ILFree(Some(parent_pidl));
            ILFree(Some(full_pidl));
        }

        let Ok(data_obj) = data_obj else {
            return;
        };

        let drop_source: IDropSource = ShelfDropSource.into();
        let mut effect = DROPEFFECT::default();

        self.drag_out_active.set(true);
        unsafe {
            let _ = DoDragDrop(
                &data_obj,
                &drop_source,
                DROPEFFECT_COPY | DROPEFFECT_LINK,
                &mut effect,
            );
        }
        self.drag_out_active.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_and_folders() {
        assert_eq!(format_file_size(0), "0 B");
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(1434), "1.4 KB");
        assert_eq!(format_file_size(840 * 1024), "840 KB");
        assert_eq!(format_file_size(1_468_006), "1.4 MB");
        assert_eq!(format_file_size(2_469_606_195), "2.3 GB");
    }

    #[test]
    fn classifies_all_shelf_categories() {
        assert_eq!(
            classify_path(Path::new("C:\\pic\\hero.PNG"), false),
            (ShelfKind::Image, "PNG".into())
        );
        assert_eq!(
            classify_path(Path::new("C:\\docs\\notes.pdf"), false),
            (ShelfKind::Pdf, "PDF".into())
        );
        assert_eq!(
            classify_path(Path::new("C:\\src\\main.rs"), false),
            (ShelfKind::Code, "RS".into())
        );
        assert_eq!(
            classify_path(Path::new("C:\\arch\\release.tar.gz"), false),
            (ShelfKind::Archive, "GZ".into())
        );
        assert_eq!(
            classify_path(Path::new("C:\\vid\\clip.mp4"), false),
            (ShelfKind::Video, "MP4".into())
        );
        assert_eq!(
            classify_path(Path::new("C:\\projects"), true),
            (ShelfKind::Folder, "DIR".into())
        );
        assert_eq!(
            classify_path(Path::new("C:\\misc\\budget.xlsx"), false),
            (ShelfKind::File, "XLSX".into())
        );
        assert_eq!(
            classify_path(Path::new("C:\\misc\\README"), false),
            (ShelfKind::File, "FILE".into())
        );
    }

    #[test]
    fn parses_single_and_multi_select_open_file_buffers() {
        let single: Vec<u16> = "C:\\Temp\\one.txt\0\0".encode_utf16().collect();
        assert_eq!(
            parse_open_file_dialog_buffer(&single),
            vec![PathBuf::from("C:\\Temp\\one.txt")]
        );

        let multi: Vec<u16> = "C:\\Temp\0a.png\0b.pdf\0\0".encode_utf16().collect();
        assert_eq!(
            parse_open_file_dialog_buffer(&multi),
            vec![
                PathBuf::from("C:\\Temp\\a.png"),
                PathBuf::from("C:\\Temp\\b.pdf"),
            ]
        );
    }

    #[test]
    fn shelf_persistence_roundtrip_and_skip_missing() {
        let dir = std::env::temp_dir().join(format!("taskpill_shelf_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let existing_file = dir.join("sample.rs");
        std::fs::write(&existing_file, "fn main() {}").unwrap();
        let storage = dir.join("shelf.txt");

        let entry = build_entry_from_disk(existing_file.clone()).expect("existing file entry");
        save_entries_to_file(&storage, &[entry]);

        // Append a non-existent path line and verify load_paths_from_file + build_entry_from_disk skips it
        let mut raw = std::fs::read_to_string(&storage).unwrap();
        raw.push_str(&format!("{}\n", dir.join("does_not_exist.bin").display()));
        std::fs::write(&storage, raw).unwrap();

        let loaded_paths = load_paths_from_file(&storage);
        assert_eq!(loaded_paths.len(), 2);
        let valid: Vec<_> = loaded_paths
            .into_iter()
            .filter_map(build_entry_from_disk)
            .collect();
        assert_eq!(valid.len(), 1);
        assert_eq!(valid[0].name, "sample.rs");
        assert_eq!(valid[0].kind, ShelfKind::Code);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#![allow(non_snake_case, non_camel_case_types)]

use core::ffi::c_void;
use core::mem::{size_of, transmute};
use core::panic::AssertUnwindSafe;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, Ordering};
use std::collections::{HashMap, HashSet};
use std::panic::catch_unwind;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_POINTER, HANDLE, HMODULE, S_FALSE, S_OK,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetProcAddress, LoadLibraryW,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateThread, GetCurrentProcessId, INFINITE, OpenEventW, OpenProcess,
    PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
    WaitForSingleObject,
};

type HRESULT = i32;
type InstanceHandle = u64;
type BSTR = *mut u16;
type BOOL = i32;

const CLASS_E_CLASSNOTAVAILABLE: HRESULT = 0x8004_0111u32 as i32;
const E_UNEXPECTED: HRESULT = 0x8000_FFFFu32 as i32;
const E_INVALIDARG_U32: u32 = 0x8007_0057;
const DLL_PROCESS_ATTACH: u32 = 1;
const INVALID_HANDLE: HANDLE = (-1isize) as HANDLE;
const READVISE_COOLDOWN: Duration = Duration::from_millis(1500);
const MAX_READVISE_ATTEMPTS: u32 = 3;
const MAX_TREE_DEPTH: usize = 128;

// Shared state constants (must match src/taskbar.rs byte-for-byte)
const STATE_MAGIC: u32 = 0x4E54_4231; // "NTB1"
const STATE_VERSION: u32 = 2;
const MODE_DEFAULT: u32 = 0;
const STATE_MAP_NAME: &str = "Local\\taskpill_tb_tap_state";
const STATE_EVENT_NAME: &str = "Local\\taskpill_tb_tap_event";

fn alive_event_name(explorer_pid: u32) -> String {
    format!("Local\\taskpill_tb_tap_alive_{explorer_pid}")
}

#[repr(C)]
struct SharedTbState {
    magic: AtomicU32,
    version: AtomicU32,
    mode: AtomicU32,
    generation: AtomicU32,
    host_pid: AtomicU32,
    explorer_pid: AtomicU32,
    tap_alive: AtomicU32,
    matched_count: AtomicU32,
    applied_mode: AtomicU32,
    last_hr: AtomicI32,
    advised: AtomicU32,
    rescan_gen: AtomicU32,
    host_connected: AtomicU32,
    reserved: [u32; 3],
}

const _: () = assert!(size_of::<SharedTbState>() == 64);

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

// {7A4C9E21-5B38-4F62-9D14-2E8C6B0F3A71}
const CLSID_TASKPILL_TB_TAP: Guid = Guid {
    data1: 0x7A4C_9E21,
    data2: 0x5B38,
    data3: 0x4F62,
    data4: [0x9D, 0x14, 0x2E, 0x8C, 0x6B, 0x0F, 0x3A, 0x71],
};

// {00000000-0000-0000-C000-000000000046}
const IID_IUNKNOWN: Guid = Guid {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

// {00000001-0000-0000-C000-000000000046}
const IID_ICLASS_FACTORY: Guid = Guid {
    data1: 0x0000_0001,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

// {94EA2B94-E9CC-49E0-C0FF-EE64CA8F5B90}
const IID_IAGILE_OBJECT: Guid = Guid {
    data1: 0x94EA_2B94,
    data2: 0xE9CC,
    data3: 0x49E0,
    data4: [0xC0, 0xFF, 0xEE, 0x64, 0xCA, 0x8F, 0x5B, 0x90],
};

// {FC4801A3-2BA9-11CF-A229-00AA003D7352} (ocidl.h)
const IID_IOBJECT_WITH_SITE: Guid = Guid {
    data1: 0xFC48_01A3,
    data2: 0x2BA9,
    data3: 0x11CF,
    data4: [0xA2, 0x29, 0x00, 0xAA, 0x00, 0x3D, 0x73, 0x52],
};

// {AA7A8931-80E4-4FEC-8F3B-553F87B4966E} (xamlOM.h)
const IID_IVISUAL_TREE_SERVICE_CALLBACK: Guid = Guid {
    data1: 0xAA7A_8931,
    data2: 0x80E4,
    data3: 0x4FEC,
    data4: [0x8F, 0x3B, 0x55, 0x3F, 0x87, 0xB4, 0x96, 0x6E],
};

// {BAD9EB88-AE77-4397-B948-5FA2DB0A19EA} (xamlOM.h)
const IID_IVISUAL_TREE_SERVICE_CALLBACK2: Guid = Guid {
    data1: 0xBAD9_EB88,
    data2: 0xAE77,
    data3: 0x4397,
    data4: [0xB9, 0x48, 0x5F, 0xA2, 0xDB, 0x0A, 0x19, 0xEA],
};

// {0E79C6E0-85A0-4BE8-B41A-655CF1FD19BD} (xamlOM.h)
const IID_IVISUAL_TREE_SERVICE3: Guid = Guid {
    data1: 0x0E79_C6E0,
    data2: 0x85A0,
    data3: 0x4BE8,
    data4: [0xB4, 0x1A, 0x65, 0x5C, 0xF1, 0xFD, 0x19, 0xBD],
};

// {18C9E2B6-3F43-4116-9F2B-FF935D7770D2} (xamlOM.h — verified ends in D2)
const IID_IXAML_DIAGNOSTICS: Guid = Guid {
    data1: 0x18C9_E2B6,
    data2: 0x3F43,
    data3: 0x4116,
    data4: [0x9F, 0x2B, 0xFF, 0x93, 0x5D, 0x77, 0x70, 0xD2],
};

// {676D0BE9-B65C-41C6-BA40-58CF87F201C1} (windows.ui.xaml.h)
const IID_IUI_ELEMENT: Guid = Guid {
    data1: 0x676D_0BE9,
    data2: 0xB65C,
    data3: 0x41C6,
    data4: [0xBA, 0x40, 0x58, 0xCF, 0x87, 0xF2, 0x01, 0xC1],
};

// {60DB2FA8-B705-4FDE-A7D6-EBBB1891D39E} (windows.ui.core.h)
const IID_ICORE_DISPATCHER: Guid = Guid {
    data1: 0x60DB_2FA8,
    data2: 0xB705,
    data3: 0x4FDE,
    data4: [0xA7, 0xD6, 0xEB, 0xBB, 0x18, 0x91, 0xD3, 0x9E],
};

// {D1F276C4-98D8-4636-BF49-EB79507548E9} (windows.ui.core.h)
const IID_IDISPATCHED_HANDLER: Guid = Guid {
    data1: 0xD1F2_76C4,
    data2: 0x98D8,
    data3: 0x4636,
    data4: [0xBF, 0x49, 0xEB, 0x79, 0x50, 0x75, 0x48, 0xE9],
};

// {DFA2DC9C-1A2D-4917-98F2-939AF1D6E0C8} (windows.system.h)
const IID_IDISPATCHER_QUEUE_HANDLER: Guid = Guid {
    data1: 0xDFA2_DC9C,
    data2: 0x1A2D,
    data3: 0x4917,
    data4: [0x98, 0xF2, 0x93, 0x9A, 0xF1, 0xD6, 0xE0, 0xC8],
};

// {A96D83D7-9371-4517-9245-D0824AC12C74} (windows.system.h)
const IID_IDISPATCHER_QUEUE_STATICS: Guid = Guid {
    data1: 0xA96D_83D7,
    data2: 0x9371,
    data3: 0x4517,
    data4: [0x92, 0x45, 0xD0, 0x82, 0x4A, 0xC1, 0x2C, 0x74],
};

// =========================================================================
// Raw COM / WinRT structs & vtables (matched 1:1 to Windows SDK 10.0.26100.0)
// =========================================================================

#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct ComObj {
    vtbl: *const IUnknownVtbl,
}

#[repr(C)]
struct IClassFactoryVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    create_instance: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const Guid,
        *mut *mut c_void,
    ) -> HRESULT,
    lock_server: unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
}

#[repr(C)]
struct IObjectWithSiteVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    set_site: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    get_site: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SourceInfo {
    file_name: BSTR,
    line_number: u32,
    column_number: u32,
    char_position: u32,
    hash: BSTR,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ParentChildRelation {
    parent: InstanceHandle,
    child: InstanceHandle,
    child_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VisualElement {
    handle: InstanceHandle,
    src_info: SourceInfo,
    element_type: BSTR,
    name: BSTR,
    num_children: u32,
}

#[repr(C)]
struct IVisualTreeServiceCallback2Vtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    on_visual_tree_change: unsafe extern "system" fn(
        *mut c_void,
        ParentChildRelation,
        VisualElement,
        i32,
    ) -> HRESULT,
    on_element_state_changed:
        unsafe extern "system" fn(*mut c_void, InstanceHandle, i32, *const u16) -> HRESULT,
}

#[repr(C)]
struct IVisualTreeService3Vtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    advise_visual_tree_change: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    unadvise_visual_tree_change: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    get_enums: *const c_void,
    create_instance: *const c_void,
    get_property_values_chain: *const c_void,
    set_property: *const c_void,
    clear_property: *const c_void,
    get_collection_count: *const c_void,
    get_collection_elements: *const c_void,
    add_child: *const c_void,
    remove_child: *const c_void,
    clear_children: *const c_void,
    get_property_index: *const c_void,
    get_property: *const c_void,
    replace_resource: *const c_void,
    render_target_bitmap: *const c_void,
    resolve_resource: *const c_void,
    get_dictionary_item: *const c_void,
    add_dictionary_item: *const c_void,
    remove_dictionary_item: *const c_void,
}

#[repr(C)]
struct IXamlDiagnosticsVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_dispatcher: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_ui_layer: *const c_void,
    get_application: *const c_void,
    get_iinspectable_from_handle:
        unsafe extern "system" fn(*mut c_void, InstanceHandle, *mut *mut c_void) -> HRESULT,
    get_handle_from_iinspectable: *const c_void,
    hit_test: *const c_void,
    register_instance: *const c_void,
    get_initialization_data: *const c_void,
}

#[repr(C)]
struct IUIElementVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_iids: *const c_void,
    get_runtime_class_name: *const c_void,
    get_trust_level: *const c_void,
    get_desired_size: *const c_void,
    get_allow_drop: *const c_void,
    put_allow_drop: *const c_void,
    get_opacity: unsafe extern "system" fn(*mut c_void, *mut f64) -> HRESULT,
    put_opacity: unsafe extern "system" fn(*mut c_void, f64) -> HRESULT,
}

#[repr(C)]
struct ICoreDispatcherVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_iids: *const c_void,
    get_runtime_class_name: *const c_void,
    get_trust_level: *const c_void,
    get_has_thread_access: unsafe extern "system" fn(*mut c_void, *mut u8) -> HRESULT,
    process_events: *const c_void,
    run_async: unsafe extern "system" fn(
        *mut c_void,
        i32,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
    run_idle_async: *const c_void,
}

#[repr(C)]
struct IDispatcherQueueVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_iids: *const c_void,
    get_runtime_class_name: *const c_void,
    get_trust_level: *const c_void,
    create_timer: *const c_void,
    try_enqueue: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u8) -> HRESULT,
}

#[repr(C)]
struct IDispatcherQueueStaticsVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_iids: *const c_void,
    get_runtime_class_name: *const c_void,
    get_trust_level: *const c_void,
    get_for_current_thread: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IDispatchedHandlerVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    invoke: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}

#[repr(C)]
struct HStringHeader {
    flags: u32,
    length: u32,
    padding1: u32,
    padding2: u32,
    data: *const u16,
}

type RoGetActivationFactoryFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT;
type WindowsCreateStringReferenceFn =
    unsafe extern "system" fn(*const u16, u32, *mut HStringHeader, *mut *mut c_void) -> HRESULT;

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

type FindWindowWFn = unsafe extern "system" fn(*const u16, *const u16) -> *mut c_void;
type FindWindowExWFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16, *const u16) -> *mut c_void;
type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(*mut c_void, *mut WindowCompositionAttribData) -> i32;

unsafe fn reset_taskbar_accent_in_explorer() {
    let user32 = to_wide_null("user32.dll");
    let hmod = unsafe { LoadLibraryW(user32.as_ptr()) };
    if hmod.is_null() {
        return;
    }
    let Some(find_w) = (unsafe { GetProcAddress(hmod, c"FindWindowW".as_ptr().cast()) }) else {
        return;
    };
    let Some(find_ex) = (unsafe { GetProcAddress(hmod, c"FindWindowExW".as_ptr().cast()) }) else {
        return;
    };
    let Some(set_wca) =
        (unsafe { GetProcAddress(hmod, c"SetWindowCompositionAttribute".as_ptr().cast()) })
    else {
        return;
    };
    let find_w: FindWindowWFn = unsafe { transmute(find_w) };
    let find_ex: FindWindowExWFn = unsafe { transmute(find_ex) };
    let set_wca: SetWindowCompositionAttributeFn = unsafe { transmute(set_wca) };

    let policy = AccentPolicy {
        accent_state: 0, // ACCENT_DISABLED
        accent_flags: 0,
        gradient_color: 0,
        animation_id: 0,
    };

    let clear_one = |hwnd: *mut c_void| {
        if !hwnd.is_null() {
            let mut data = WindowCompositionAttribData {
                attrib: 19, // WCA_ACCENT_POLICY
                pv_data: (&policy as *const AccentPolicy).cast_mut().cast::<c_void>(),
                cb_data: size_of::<AccentPolicy>(),
            };
            unsafe {
                let _ = set_wca(hwnd, &mut data);
            }
        }
    };

    let primary_cls = to_wide_null("Shell_TrayWnd");
    clear_one(unsafe { find_w(primary_cls.as_ptr(), null()) });

    let sec_cls = to_wide_null("Shell_SecondaryTrayWnd");
    let mut prev: *mut c_void = null_mut();
    for _ in 0..16 {
        let sec = unsafe { find_ex(null_mut(), prev, sec_cls.as_ptr(), null()) };
        if sec.is_null() {
            break;
        }
        clear_one(sec);
        prev = sec;
    }
}

static DLL_REF_COUNT: AtomicU32 = AtomicU32::new(0);

#[inline]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

#[inline]
fn is_hr_ok(hr: HRESULT) -> bool {
    hr >= 0
}

unsafe fn com_add_ref(ptr: *mut c_void) {
    if !ptr.is_null() {
        let vtbl = unsafe { (*(ptr as *mut ComObj)).vtbl };
        if !vtbl.is_null() {
            unsafe {
                ((*vtbl).add_ref)(ptr);
            }
        }
    }
}

unsafe fn com_release(ptr: *mut c_void) {
    if !ptr.is_null() {
        let vtbl = unsafe { (*(ptr as *mut ComObj)).vtbl };
        if !vtbl.is_null() {
            unsafe {
                ((*vtbl).release)(ptr);
            }
        }
    }
}

unsafe fn com_query_interface(ptr: *mut c_void, iid: &Guid) -> (HRESULT, *mut c_void) {
    if ptr.is_null() {
        return (E_POINTER, null_mut());
    }
    let vtbl = unsafe { (*(ptr as *mut ComObj)).vtbl };
    if vtbl.is_null() {
        return (E_FAIL, null_mut());
    }
    let mut out: *mut c_void = null_mut();
    let hr = unsafe { ((*vtbl).query_interface)(ptr, iid, &mut out) };
    if is_hr_ok(hr) && !out.is_null() {
        (hr, out)
    } else {
        (if is_hr_ok(hr) { E_NOINTERFACE } else { hr }, null_mut())
    }
}

unsafe fn bstr_to_string(b: BSTR) -> String {
    if b.is_null() {
        return String::new();
    }
    // BSTR byte length sits at the u32 immediately preceding the character buffer
    let byte_len = unsafe { *(b.cast::<u8>().sub(4).cast::<u32>()) } as usize;
    if byte_len == 0 || byte_len > 16384 || (byte_len & 1) != 0 {
        return String::new();
    }
    let char_len = byte_len / 2;
    let slice = unsafe { core::slice::from_raw_parts(b, char_len) };
    String::from_utf16_lossy(slice)
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    hb.windows(nb.len())
        .any(|w| w.iter().zip(nb).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

// =========================================================================
// Taskbar Visual Tree tracking
// =========================================================================

struct NodeMeta {
    parent: InstanceHandle,
    type_name: String,
    name: String,
}

#[derive(Default)]
struct TreeState {
    nodes: HashMap<InstanceHandle, NodeMeta>,
    children: HashMap<InstanceHandle, Vec<InstanceHandle>>,
    targets: Vec<InstanceHandle>,
}

fn is_taskbar_frame_node(type_name: &str, name: &str) -> bool {
    contains_ascii_ci(type_name, "taskbarframe")
        || contains_ascii_ci(type_name, "taskbarbackground")
        || contains_ascii_ci(name, "taskbarbackground")
}

fn is_taskbar_background_node(type_name: &str, name: &str) -> bool {
    contains_ascii_ci(type_name, "taskbarbackground")
        || contains_ascii_ci(name, "taskbarbackground")
}

fn is_shape_type(type_name: &str) -> bool {
    contains_ascii_ci(type_name, "rectangle")
        || contains_ascii_ci(type_name, "border")
        || contains_ascii_ci(type_name, "line")
}

fn matches_target_given_ancestors(
    name: &str,
    type_name: &str,
    in_taskbar_frame: bool,
    in_taskbar_background: bool,
) -> bool {
    if name.is_empty() || (!in_taskbar_frame && !in_taskbar_background) {
        return false;
    }
    if name == "BackgroundFill" || name == "BackgroundStroke" {
        return true;
    }
    if name == "TopBorder" && is_shape_type(type_name) {
        return true;
    }
    if name == "TaskbarBackground"
        && (contains_ascii_ci(type_name, "rectangle") || contains_ascii_ci(type_name, "border"))
    {
        return true;
    }
    // Windows 11 26H2+ fallback strictly inside TaskbarBackground (never Search pill / buttons)
    in_taskbar_background
        && is_shape_type(type_name)
        && (name == "BackgroundElement" || name == "Fill" || name == "Stroke")
}

impl TreeState {
    fn ancestor_flags(&self, handle: InstanceHandle) -> (bool, bool) {
        let mut in_frame = false;
        let mut in_bg = false;
        let mut cur = handle;
        let mut depth = 0usize;
        while depth < MAX_TREE_DEPTH {
            let Some(meta) = self.nodes.get(&cur) else {
                break;
            };
            if meta.parent == 0 || meta.parent == cur {
                break;
            }
            let Some(parent_meta) = self.nodes.get(&meta.parent) else {
                break;
            };
            if is_taskbar_background_node(&parent_meta.type_name, &parent_meta.name) {
                in_bg = true;
                in_frame = true;
                break;
            }
            if contains_ascii_ci(&parent_meta.type_name, "taskbarframe") {
                in_frame = true;
            }
            cur = meta.parent;
            depth += 1;
        }
        (in_frame, in_bg)
    }

    fn is_target_element(&self, handle: InstanceHandle, name: &str, type_name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let (in_frame, in_bg) = self.ancestor_flags(handle);
        matches_target_given_ancestors(name, type_name, in_frame, in_bg)
    }

    fn collect_targets_under(&mut self, root: InstanceHandle) -> bool {
        let mut added_any = false;
        let Some(root_meta) = self.nodes.get(&root) else {
            return false;
        };
        let (anc_frame, anc_bg) = self.ancestor_flags(root);
        let root_frame =
            anc_frame || is_taskbar_frame_node(&root_meta.type_name, &root_meta.name);
        let root_bg =
            anc_bg || is_taskbar_background_node(&root_meta.type_name, &root_meta.name);

        let mut stack: Vec<(InstanceHandle, bool, bool)> = Vec::new();
        let mut visited: HashSet<InstanceHandle> = HashSet::new();
        visited.insert(root);

        if let Some(kids) = self.children.get(&root) {
            for &kid in kids {
                stack.push((kid, root_frame, root_bg));
            }
        }

        while let Some((cur, in_frame, in_bg)) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            let Some(meta) = self.nodes.get(&cur) else {
                continue;
            };
            if matches_target_given_ancestors(&meta.name, &meta.type_name, in_frame, in_bg)
                && !self.targets.contains(&cur)
            {
                self.targets.push(cur);
                added_any = true;
            }
            let next_frame = in_frame || is_taskbar_frame_node(&meta.type_name, &meta.name);
            let next_bg = in_bg || is_taskbar_background_node(&meta.type_name, &meta.name);
            if let Some(kids) = self.children.get(&cur) {
                for &kid in kids {
                    if !visited.contains(&kid) {
                        stack.push((kid, next_frame, next_bg));
                    }
                }
            }
        }
        added_any
    }

    fn rescan_all_targets(&mut self) -> u32 {
        self.targets.clear();
        let roots: Vec<InstanceHandle> = self
            .nodes
            .iter()
            .filter_map(|(&handle, meta)| {
                is_taskbar_frame_node(&meta.type_name, &meta.name).then_some(handle)
            })
            .collect();
        for root in roots {
            let _ = self.collect_targets_under(root);
        }
        self.targets.len() as u32
    }

    fn detach_child(&mut self, parent: InstanceHandle, child: InstanceHandle) {
        if parent == 0 {
            return;
        }
        let mut remove_entry = false;
        if let Some(kids) = self.children.get_mut(&parent) {
            if let Some(pos) = kids.iter().position(|&h| h == child) {
                kids.swap_remove(pos);
            }
            remove_entry = kids.is_empty();
        }
        if remove_entry {
            self.children.remove(&parent);
        }
    }

    fn on_add(
        &mut self,
        parent: InstanceHandle,
        handle: InstanceHandle,
        type_name: String,
        name: String,
    ) -> bool {
        if handle == 0 {
            return false;
        }
        if let Some(prev) = self.nodes.get(&handle) {
            let old_parent = prev.parent;
            if old_parent != parent {
                self.detach_child(old_parent, handle);
            }
        }
        let is_container = is_taskbar_frame_node(&type_name, &name);
        self.nodes.insert(
            handle,
            NodeMeta {
                parent,
                type_name: type_name.clone(),
                name: name.clone(),
            },
        );
        if parent != 0 && parent != handle {
            let kids = self.children.entry(parent).or_default();
            if !kids.contains(&handle) {
                kids.push(handle);
            }
        }
        let mut matched = false;
        if self.is_target_element(handle, &name, &type_name) {
            if !self.targets.contains(&handle) {
                self.targets.push(handle);
            }
            matched = true;
        }
        // Catch any children that arrived before their TaskbarFrame / TaskbarBackground ancestor
        if is_container && self.children.contains_key(&handle) {
            let _ = self.collect_targets_under(handle);
        }
        matched
    }

    fn on_remove(&mut self, handle: InstanceHandle) {
        if let Some(meta) = self.nodes.remove(&handle) {
            self.detach_child(meta.parent, handle);
        }
        self.children.remove(&handle);
        if let Some(pos) = self.targets.iter().position(|&h| h == handle) {
            self.targets.swap_remove(pos);
        }
    }

    fn remove_target(&mut self, handle: InstanceHandle) {
        if let Some(pos) = self.targets.iter().position(|&h| h == handle) {
            self.targets.swap_remove(pos);
        }
    }

    fn snapshot_targets(&self) -> Vec<InstanceHandle> {
        self.targets.clone()
    }

    fn target_count(&self) -> u32 {
        self.targets.len() as u32
    }

    fn clear(&mut self) {
        self.nodes.clear();
        self.children.clear();
        self.targets.clear();
    }
}

// =========================================================================
// CoreDispatcher / DispatcherQueue fallback resolution
// =========================================================================

unsafe fn try_get_current_dispatcher_queue() -> *mut c_void {
    let combase = to_wide_null("combase.dll");
    let hmod = unsafe { LoadLibraryW(combase.as_ptr()) };
    if hmod.is_null() {
        return null_mut();
    }
    let Some(ro_get) =
        (unsafe { GetProcAddress(hmod, c"RoGetActivationFactory".as_ptr().cast()) })
    else {
        return null_mut();
    };
    let Some(create_str_ref) =
        (unsafe { GetProcAddress(hmod, c"WindowsCreateStringReference".as_ptr().cast()) })
    else {
        return null_mut();
    };
    let ro_get: RoGetActivationFactoryFn = unsafe { transmute(ro_get) };
    let create_str_ref: WindowsCreateStringReferenceFn = unsafe { transmute(create_str_ref) };

    let class_name = to_wide_null("Windows.System.DispatcherQueue");
    let str_len = (class_name.len() - 1) as u32;
    let mut header = HStringHeader {
        flags: 0,
        length: 0,
        padding1: 0,
        padding2: 0,
        data: null(),
    };
    let mut hstr: *mut c_void = null_mut();
    let hr = unsafe { create_str_ref(class_name.as_ptr(), str_len, &mut header, &mut hstr) };
    if !is_hr_ok(hr) || hstr.is_null() {
        return null_mut();
    }

    let mut statics: *mut c_void = null_mut();
    let hr = unsafe { ro_get(hstr, &IID_IDISPATCHER_QUEUE_STATICS, &mut statics) };
    if !is_hr_ok(hr) || statics.is_null() {
        return null_mut();
    }

    let mut dq: *mut c_void = null_mut();
    let vtbl = unsafe { *(statics as *mut *const IDispatcherQueueStaticsVtbl) };
    let hr = unsafe { ((*vtbl).get_for_current_thread)(statics, &mut dq) };
    unsafe { com_release(statics) };
    if is_hr_ok(hr) { dq } else { null_mut() }
}

// =========================================================================
// TaskbarTap COM object (IObjectWithSite + IVisualTreeServiceCallback2)
// =========================================================================

#[repr(C)]
struct SiteSub {
    vtbl: *const IObjectWithSiteVtbl,
    owner: *mut TaskbarTap,
}

#[repr(C)]
struct CallbackSub {
    vtbl: *const IVisualTreeServiceCallback2Vtbl,
    owner: *mut TaskbarTap,
}

#[repr(C)]
struct TaskbarTap {
    site: SiteSub,
    callback: CallbackSub,
    ref_count: AtomicU32,

    // COM site pointers (protected cleanly by com_lock; never held during external calls)
    site_ptr: AtomicPtr<c_void>,
    vts_ptr: AtomicPtr<c_void>,
    xaml_diag_ptr: AtomicPtr<c_void>,
    core_disp_ptr: AtomicPtr<c_void>,
    disp_queue_ptr: AtomicPtr<c_void>,

    advised: AtomicBool,
    readvising: AtomicBool,
    cleanup_started: AtomicBool,
    desired_mode: AtomicU32,
    readvise_attempts: AtomicU32,
    last_readvise_at: Mutex<Option<Instant>>,

    // Shared memory & Win32 sync handles
    state_map: AtomicPtr<c_void>,
    state_view: AtomicPtr<SharedTbState>,
    event_handle: AtomicPtr<c_void>,
    alive_event: AtomicPtr<c_void>,
    shutdown_event: AtomicPtr<c_void>,

    tree: Mutex<TreeState>,
}

static SITE_VTBL: IObjectWithSiteVtbl = IObjectWithSiteVtbl {
    query_interface: tap_site_qi,
    add_ref: tap_site_add_ref,
    release: tap_site_release,
    set_site: tap_set_site,
    get_site: tap_get_site,
};

static CALLBACK_VTBL: IVisualTreeServiceCallback2Vtbl = IVisualTreeServiceCallback2Vtbl {
    query_interface: tap_cb_qi,
    add_ref: tap_cb_add_ref,
    release: tap_cb_release,
    on_visual_tree_change: tap_on_visual_tree_change,
    on_element_state_changed: tap_on_element_state_changed,
};

impl TaskbarTap {
    fn new_raw() -> *mut Self {
        DLL_REF_COUNT.fetch_add(1, Ordering::AcqRel);
        let boxed = Box::new(Self {
            site: SiteSub {
                vtbl: &SITE_VTBL,
                owner: null_mut(),
            },
            callback: CallbackSub {
                vtbl: &CALLBACK_VTBL,
                owner: null_mut(),
            },
            ref_count: AtomicU32::new(1),
            site_ptr: AtomicPtr::new(null_mut()),
            vts_ptr: AtomicPtr::new(null_mut()),
            xaml_diag_ptr: AtomicPtr::new(null_mut()),
            core_disp_ptr: AtomicPtr::new(null_mut()),
            disp_queue_ptr: AtomicPtr::new(null_mut()),
            advised: AtomicBool::new(false),
            readvising: AtomicBool::new(false),
            cleanup_started: AtomicBool::new(false),
            desired_mode: AtomicU32::new(MODE_DEFAULT),
            readvise_attempts: AtomicU32::new(0),
            last_readvise_at: Mutex::new(None),
            state_map: AtomicPtr::new(null_mut()),
            state_view: AtomicPtr::new(null_mut()),
            event_handle: AtomicPtr::new(null_mut()),
            alive_event: AtomicPtr::new(null_mut()),
            shutdown_event: AtomicPtr::new(null_mut()),
            tree: Mutex::new(TreeState::default()),
        });
        let raw = Box::into_raw(boxed);
        unsafe {
            (*raw).site.owner = raw;
            (*raw).callback.owner = raw;
        }
        raw
    }

    unsafe fn add_ref(this: *mut Self) -> u32 {
        unsafe { (*this).ref_count.fetch_add(1, Ordering::AcqRel) + 1 }
    }

    unsafe fn release(this: *mut Self) -> u32 {
        let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::AcqRel) };
        if prev == 1 {
            unsafe {
                (*this).release_com_ptrs();
                (*this).close_ipc_handles();
                drop(Box::from_raw(this));
            }
            DLL_REF_COUNT.fetch_sub(1, Ordering::AcqRel);
            0
        } else {
            prev - 1
        }
    }

    unsafe fn query_interface(this: *mut Self, iid: *const Guid, ppv: *mut *mut c_void) -> HRESULT {
        if ppv.is_null() {
            return E_POINTER;
        }
        unsafe {
            *ppv = null_mut();
        }
        if iid.is_null() {
            return E_INVALIDARG;
        }
        let target = unsafe { *iid };
        if target == IID_IUNKNOWN || target == IID_IOBJECT_WITH_SITE || target == IID_IAGILE_OBJECT {
            unsafe {
                Self::add_ref(this);
                *ppv = (&raw mut (*this).site).cast::<c_void>();
            }
            S_OK
        } else if target == IID_IVISUAL_TREE_SERVICE_CALLBACK
            || target == IID_IVISUAL_TREE_SERVICE_CALLBACK2
        {
            unsafe {
                Self::add_ref(this);
                *ppv = (&raw mut (*this).callback).cast::<c_void>();
            }
            S_OK
        } else {
            E_NOINTERFACE
        }
    }

    unsafe fn set_last_hr(&self, hr: HRESULT) {
        let view = self.state_view.load(Ordering::Acquire);
        if !view.is_null() {
            unsafe {
                (*view).last_hr.store(hr, Ordering::Release);
            }
        }
    }

    unsafe fn open_shared_ipc(&self) -> (u32, u32) {
        let map_name = to_wide_null(STATE_MAP_NAME);
        let mut hmap = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, map_name.as_ptr()) };
        if hmap.is_null() {
            hmap = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE,
                    null(),
                    PAGE_READWRITE,
                    0,
                    size_of::<SharedTbState>() as u32,
                    map_name.as_ptr(),
                )
            };
        }
        if !hmap.is_null() {
            let view_addr: MEMORY_MAPPED_VIEW_ADDRESS = unsafe {
                MapViewOfFile(hmap, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<SharedTbState>())
            };
            let view = view_addr.Value.cast::<SharedTbState>();
            if !view.is_null() {
                let prev_map = self.state_map.swap(hmap, Ordering::AcqRel);
                if !prev_map.is_null() {
                    unsafe { CloseHandle(prev_map) };
                }
                let prev_view = self.state_view.swap(view, Ordering::AcqRel);
                if !prev_view.is_null() {
                    unsafe {
                        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                            Value: prev_view.cast::<c_void>(),
                        });
                    }
                }
                let exp_pid = unsafe { GetCurrentProcessId() };
                unsafe {
                    if (*view).magic.load(Ordering::Acquire) != STATE_MAGIC {
                        (*view).magic.store(STATE_MAGIC, Ordering::Release);
                        (*view).version.store(STATE_VERSION, Ordering::Release);
                        (*view).mode.store(MODE_DEFAULT, Ordering::Release);
                    } else if (*view).version.load(Ordering::Acquire) != STATE_VERSION {
                        (*view).version.store(STATE_VERSION, Ordering::Release);
                    }
                    (*view).explorer_pid.store(exp_pid, Ordering::Release);
                    // Do not advertise tap_alive / advised until AdviseVisualTreeChange succeeds!
                    (*view).tap_alive.store(0, Ordering::Release);
                    (*view).advised.store(0, Ordering::Release);
                    (*view).matched_count.store(0, Ordering::Release);
                    (*view).applied_mode.store(MODE_DEFAULT, Ordering::Release);
                }
            } else {
                unsafe { CloseHandle(hmap) };
            }
        }

        let ev_name = to_wide_null(STATE_EVENT_NAME);
        let mut hev = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, ev_name.as_ptr()) };
        if hev.is_null() {
            hev = unsafe { CreateEventW(null(), 0, 0, ev_name.as_ptr()) };
        }
        if !hev.is_null() {
            let prev = self.event_handle.swap(hev, Ordering::AcqRel);
            if !prev.is_null() {
                unsafe { CloseHandle(prev) };
            }
        }

        let shut_ev = unsafe { CreateEventW(null(), 1, 0, null()) }; // manual-reset
        if !shut_ev.is_null() {
            let prev = self.shutdown_event.swap(shut_ev, Ordering::AcqRel);
            if !prev.is_null() {
                unsafe { CloseHandle(prev) };
            }
        }

        let view = self.state_view.load(Ordering::Acquire);
        if !view.is_null() {
            unsafe {
                (
                    (*view).mode.load(Ordering::Acquire),
                    (*view).host_pid.load(Ordering::Acquire),
                )
            }
        } else {
            (MODE_DEFAULT, 0)
        }
    }

    unsafe fn publish_alive_state(&self, alive: bool) {
        let view = self.state_view.load(Ordering::Acquire);
        if alive {
            let exp_pid = unsafe { GetCurrentProcessId() };
            let name = to_wide_null(&alive_event_name(exp_pid));
            let ev = unsafe { CreateEventW(null(), 1, 0, name.as_ptr()) };
            if !ev.is_null() {
                let prev = self.alive_event.swap(ev, Ordering::AcqRel);
                if !prev.is_null() {
                    unsafe { CloseHandle(prev) };
                }
            }
            if !view.is_null() {
                unsafe {
                    (*view).explorer_pid.store(exp_pid, Ordering::Release);
                    (*view).advised.store(1, Ordering::Release);
                    (*view).tap_alive.store(1, Ordering::Release);
                }
            }
        } else {
            let prev = self.alive_event.swap(null_mut(), Ordering::AcqRel);
            if !prev.is_null() {
                unsafe { CloseHandle(prev) };
            }
            if !view.is_null() {
                unsafe {
                    (*view).advised.store(0, Ordering::Release);
                    (*view).tap_alive.store(0, Ordering::Release);
                    (*view).host_connected.store(0, Ordering::Release);
                }
            }
        }
    }

    unsafe fn close_ipc_handles(&self) {
        let alive_ev = self.alive_event.swap(null_mut(), Ordering::AcqRel);
        if !alive_ev.is_null() {
            unsafe { CloseHandle(alive_ev) };
        }
        let view = self.state_view.swap(null_mut(), Ordering::AcqRel);
        if !view.is_null() {
            unsafe {
                (*view).advised.store(0, Ordering::Release);
                (*view).tap_alive.store(0, Ordering::Release);
                (*view).host_connected.store(0, Ordering::Release);
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view.cast::<c_void>(),
                });
            }
        }
        let map = self.state_map.swap(null_mut(), Ordering::AcqRel);
        if !map.is_null() {
            unsafe { CloseHandle(map) };
        }
        let ev = self.event_handle.swap(null_mut(), Ordering::AcqRel);
        if !ev.is_null() {
            unsafe { CloseHandle(ev) };
        }
        let shut = self.shutdown_event.swap(null_mut(), Ordering::AcqRel);
        if !shut.is_null() {
            unsafe { CloseHandle(shut) };
        }
    }

    unsafe fn release_com_ptrs(&self) {
        let dq = self.disp_queue_ptr.swap(null_mut(), Ordering::AcqRel);
        if !dq.is_null() {
            unsafe { com_release(dq) };
        }
        let cd = self.core_disp_ptr.swap(null_mut(), Ordering::AcqRel);
        if !cd.is_null() {
            unsafe { com_release(cd) };
        }
        let diag = self.xaml_diag_ptr.swap(null_mut(), Ordering::AcqRel);
        if !diag.is_null() {
            unsafe { com_release(diag) };
        }
        let vts = self.vts_ptr.swap(null_mut(), Ordering::AcqRel);
        if !vts.is_null() {
            unsafe { com_release(vts) };
        }
        let site = self.site_ptr.swap(null_mut(), Ordering::AcqRel);
        if !site.is_null() {
            unsafe { com_release(site) };
        }
    }

    unsafe fn set_element_opacity(&self, handle: InstanceHandle, opacity: f64) -> HRESULT {
        let diag = self.xaml_diag_ptr.load(Ordering::Acquire);
        if diag.is_null() {
            return E_FAIL;
        }
        let vtbl = unsafe { *(diag as *mut *const IXamlDiagnosticsVtbl) };
        if vtbl.is_null() {
            return E_FAIL;
        }
        let mut insp: *mut c_void = null_mut();
        let hr = unsafe { ((*vtbl).get_iinspectable_from_handle)(diag, handle, &mut insp) };
        if !is_hr_ok(hr) || insp.is_null() {
            return hr;
        }
        let (qi_hr, ui_elem) = unsafe { com_query_interface(insp, &IID_IUI_ELEMENT) };
        unsafe { com_release(insp) };
        if !is_hr_ok(qi_hr) || ui_elem.is_null() {
            return qi_hr;
        }
        let ui_vtbl = unsafe { *(ui_elem as *mut *const IUIElementVtbl) };
        let put_hr = if !ui_vtbl.is_null() {
            unsafe { ((*ui_vtbl).put_opacity)(ui_elem, opacity) }
        } else {
            E_FAIL
        };
        unsafe { com_release(ui_elem) };
        put_hr
    }

    fn can_readvise_now(&self) -> bool {
        if self.readvise_attempts.load(Ordering::Acquire) >= MAX_READVISE_ATTEMPTS {
            return false;
        }
        let guard = self.last_readvise_at.lock().unwrap_or_else(|e| e.into_inner());
        match *guard {
            Some(prev) => prev.elapsed() >= READVISE_COOLDOWN,
            None => true,
        }
    }

    unsafe fn readvise_on_ui_thread(this: *mut Self) -> HRESULT {
        let tap = unsafe { &*this };
        if tap.readvising.swap(true, Ordering::AcqRel) {
            return S_OK;
        }
        {
            let mut guard = tap.last_readvise_at.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(Instant::now());
        }
        tap.readvise_attempts.fetch_add(1, Ordering::AcqRel);

        let vts = tap.vts_ptr.load(Ordering::Acquire);
        let mut hr_adv = E_FAIL;
        if !vts.is_null() {
            let vtbl = unsafe { *(vts as *mut *const IVisualTreeService3Vtbl) };
            if !vtbl.is_null() {
                let cb_ptr = unsafe { (&raw mut (*this).callback).cast::<c_void>() };
                if tap.advised.load(Ordering::Acquire) {
                    unsafe {
                        let _ = ((*vtbl).unadvise_visual_tree_change)(vts, cb_ptr);
                    }
                    tap.advised.store(false, Ordering::Release);
                }
                tap.tree.lock().unwrap_or_else(|e| e.into_inner()).clear();
                tap.advised.store(true, Ordering::Release);
                hr_adv = unsafe { ((*vtbl).advise_visual_tree_change)(vts, cb_ptr) };
                if !is_hr_ok(hr_adv) {
                    tap.advised.store(false, Ordering::Release);
                }
            }
        }

        let view = tap.state_view.load(Ordering::Acquire);
        if !view.is_null() {
            unsafe {
                (*view)
                    .advised
                    .store(if is_hr_ok(hr_adv) { 1 } else { 0 }, Ordering::Release);
            }
        }
        if is_hr_ok(hr_adv) {
            let count = tap
                .tree
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .rescan_all_targets();
            if !view.is_null() {
                unsafe {
                    (*view).matched_count.store(count, Ordering::Release);
                }
            }
        }
        tap.readvising.store(false, Ordering::Release);
        hr_adv
    }

    unsafe fn apply_mode_on_ui_thread(this: *mut Self, mode: u32, allow_readvise: bool) {
        let tap = unsafe { &*this };
        let opacity = if mode == MODE_DEFAULT { 1.0 } else { 0.0 };

        let mut targets = {
            let mut tree = tap.tree.lock().unwrap_or_else(|e| e.into_inner());
            if tree.target_count() == 0 {
                let _ = tree.rescan_all_targets();
            }
            tree.snapshot_targets()
        };

        let mut saw_unexpected = false;
        let mut stale_handles = Vec::new();
        let mut last_hr: HRESULT = S_OK;
        for &h in &targets {
            let hr = unsafe { tap.set_element_opacity(h, opacity) };
            if !is_hr_ok(hr) {
                last_hr = hr;
                if hr == E_UNEXPECTED || (hr as u32) == E_INVALIDARG_U32 {
                    stale_handles.push(h);
                    if hr == E_UNEXPECTED {
                        saw_unexpected = true;
                    }
                }
            }
        }

        if !stale_handles.is_empty() {
            let mut tree = tap.tree.lock().unwrap_or_else(|e| e.into_inner());
            for h in stale_handles {
                tree.remove_target(h);
            }
            targets = tree.snapshot_targets();
        }

        if allow_readvise
            && mode != MODE_DEFAULT
            && (targets.is_empty() || saw_unexpected)
            && tap.can_readvise_now()
        {
            let hr_adv = unsafe { Self::readvise_on_ui_thread(this) };
            if is_hr_ok(hr_adv) {
                targets = {
                    let mut tree = tap.tree.lock().unwrap_or_else(|e| e.into_inner());
                    if tree.target_count() == 0 {
                        let _ = tree.rescan_all_targets();
                    }
                    tree.snapshot_targets()
                };
                last_hr = S_OK;
                for &h in &targets {
                    let hr = unsafe { tap.set_element_opacity(h, opacity) };
                    if !is_hr_ok(hr) {
                        last_hr = hr;
                    }
                }
            } else {
                last_hr = hr_adv;
            }
        } else if !targets.is_empty() && !saw_unexpected && is_hr_ok(last_hr) {
            tap.readvise_attempts.store(0, Ordering::Release);
        }

        let view = tap.state_view.load(Ordering::Acquire);
        if !view.is_null() {
            unsafe {
                (*view)
                    .matched_count
                    .store(targets.len() as u32, Ordering::Release);
                (*view).applied_mode.store(mode, Ordering::Release);
            }
        }
        unsafe {
            tap.set_last_hr(last_hr);
        }
    }

    unsafe fn restore_and_unadvise_on_ui_thread(this: *mut Self) {
        let tap = unsafe { &*this };
        unsafe {
            Self::apply_mode_on_ui_thread(this, MODE_DEFAULT, false);
            reset_taskbar_accent_in_explorer();
        }

        if tap.advised.swap(false, Ordering::AcqRel) {
            let vts = tap.vts_ptr.load(Ordering::Acquire);
            if !vts.is_null() {
                let vtbl = unsafe { *(vts as *mut *const IVisualTreeService3Vtbl) };
                if !vtbl.is_null() {
                    let cb_ptr = unsafe { (&raw mut (*this).callback).cast::<c_void>() };
                    unsafe {
                        let _ = ((*vtbl).unadvise_visual_tree_change)(vts, cb_ptr);
                    }
                }
            }
        }

        tap.tree.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let view = tap.state_view.load(Ordering::Acquire);
        if !view.is_null() {
            unsafe {
                (*view).matched_count.store(0, Ordering::Release);
                (*view).applied_mode.store(MODE_DEFAULT, Ordering::Release);
            }
        }
        unsafe {
            tap.publish_alive_state(false);
            tap.release_com_ptrs();
        }
    }

    unsafe fn dispatch_to_ui(
        this: *mut Self,
        is_shutdown: bool,
        mode: u32,
        allow_readvise: bool,
        done_ev: HANDLE,
    ) -> bool {
        let tap = unsafe { &*this };
        let core_disp = tap.core_disp_ptr.load(Ordering::Acquire);
        if !core_disp.is_null() {
            let vtbl = unsafe { *(core_disp as *mut *const ICoreDispatcherVtbl) };
            if !vtbl.is_null() {
                let mut has_access: u8 = 0;
                let hr_acc = unsafe { ((*vtbl).get_has_thread_access)(core_disp, &mut has_access) };
                if is_hr_ok(hr_acc) && has_access != 0 {
                    if is_shutdown {
                        unsafe { Self::restore_and_unadvise_on_ui_thread(this) };
                    } else {
                        unsafe { Self::apply_mode_on_ui_thread(this, mode, allow_readvise) };
                    }
                    if !done_ev.is_null() {
                        unsafe { SetEvent(done_ev) };
                    }
                    return true;
                }

                let handler =
                    DispatchTask::new_raw(this, is_shutdown, mode, allow_readvise, done_ev);
                let mut async_op: *mut c_void = null_mut();
                let hr = unsafe { ((*vtbl).run_async)(core_disp, 0, handler.cast::<c_void>(), &mut async_op) };
                unsafe { com_release(handler.cast::<c_void>()) };
                if !async_op.is_null() {
                    unsafe { com_release(async_op) };
                }
                if is_hr_ok(hr) {
                    return true;
                }
            }
        }

        let dq = tap.disp_queue_ptr.load(Ordering::Acquire);
        if !dq.is_null() {
            let vtbl = unsafe { *(dq as *mut *const IDispatcherQueueVtbl) };
            if !vtbl.is_null() {
                let handler =
                    DispatchTask::new_raw(this, is_shutdown, mode, allow_readvise, done_ev);
                let mut enqueued: u8 = 0;
                let hr = unsafe { ((*vtbl).try_enqueue)(dq, handler.cast::<c_void>(), &mut enqueued) };
                unsafe { com_release(handler.cast::<c_void>()) };
                if is_hr_ok(hr) && enqueued != 0 {
                    return true;
                }
            }
        }

        false
    }
}

// =========================================================================
// Agile Delegate for CoreDispatcher::RunAsync / DispatcherQueue::TryEnqueue
// =========================================================================

#[repr(C)]
struct DispatchTask {
    vtbl: *const IDispatchedHandlerVtbl,
    ref_count: AtomicU32,
    owner: *mut TaskbarTap,
    is_shutdown: bool,
    mode: u32,
    allow_readvise: bool,
    done_ev: HANDLE,
}

static DISPATCH_VTBL: IDispatchedHandlerVtbl = IDispatchedHandlerVtbl {
    query_interface: dispatch_qi,
    add_ref: dispatch_add_ref,
    release: dispatch_release,
    invoke: dispatch_invoke,
};

impl DispatchTask {
    fn new_raw(
        owner: *mut TaskbarTap,
        is_shutdown: bool,
        mode: u32,
        allow_readvise: bool,
        done_ev: HANDLE,
    ) -> *mut Self {
        DLL_REF_COUNT.fetch_add(1, Ordering::AcqRel);
        unsafe { TaskbarTap::add_ref(owner) };
        Box::into_raw(Box::new(Self {
            vtbl: &DISPATCH_VTBL,
            ref_count: AtomicU32::new(1),
            owner,
            is_shutdown,
            mode,
            allow_readvise,
            done_ev,
        }))
    }
}

unsafe extern "system" fn dispatch_qi(
    this: *mut c_void,
    iid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        if ppv.is_null() {
            return E_POINTER;
        }
        *ppv = null_mut();
        if this.is_null() || iid.is_null() {
            return E_INVALIDARG;
        }
        let target = *iid;
        if target == IID_IUNKNOWN
            || target == IID_IAGILE_OBJECT
            || target == IID_IDISPATCHED_HANDLER
            || target == IID_IDISPATCHER_QUEUE_HANDLER
        {
            let task = &*(this as *mut DispatchTask);
            task.ref_count.fetch_add(1, Ordering::AcqRel);
            *ppv = this;
            S_OK
        } else {
            E_NOINTERFACE
        }
    }));
    res.unwrap_or(E_FAIL)
}

unsafe extern "system" fn dispatch_add_ref(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let task = &*(this as *mut DispatchTask);
        task.ref_count.fetch_add(1, Ordering::AcqRel) + 1
    }))
    .unwrap_or(1)
}

unsafe extern "system" fn dispatch_release(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let task = this as *mut DispatchTask;
        let prev = (*task).ref_count.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            let owner = (*task).owner;
            drop(Box::from_raw(task));
            TaskbarTap::release(owner);
            DLL_REF_COUNT.fetch_sub(1, Ordering::AcqRel);
            0
        } else {
            prev - 1
        }
    }))
    .unwrap_or(0)
}

unsafe extern "system" fn dispatch_invoke(this: *mut c_void) -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        if this.is_null() {
            return E_INVALIDARG;
        }
        let task = &*(this as *mut DispatchTask);
        let owner = task.owner;
        if !owner.is_null() {
            if task.is_shutdown {
                TaskbarTap::restore_and_unadvise_on_ui_thread(owner);
            } else if !(*owner).cleanup_started.load(Ordering::Acquire) {
                TaskbarTap::apply_mode_on_ui_thread(owner, task.mode, task.allow_readvise);
            }
        }
        if !task.done_ev.is_null() {
            SetEvent(task.done_ev);
        }
        S_OK
    }));
    res.unwrap_or(E_FAIL)
}

// =========================================================================
// Background monitor thread (watches event + host PID)
// =========================================================================

struct MonitorArgs {
    owner: *mut TaskbarTap,
    host_pid: u32,
}

unsafe extern "system" fn monitor_thread_proc(param: *mut c_void) -> u32 {
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        if param.is_null() {
            return;
        }
        let args = Box::from_raw(param as *mut MonitorArgs);
        let owner = args.owner;
        let tap = &*owner;

        let _ = CoInitializeEx(null(), COINIT_MULTITHREADED as u32);

        let mut host_pid = args.host_pid;
        let mut host_proc: HANDLE = if host_pid != 0 {
            OpenProcess(PROCESS_SYNCHRONIZE, 0, host_pid)
        } else {
            null_mut()
        };

        let mut last_gen: Option<u32> = None;
        let mut last_rescan_gen: Option<u32> = None;
        let state_ev = tap.event_handle.load(Ordering::Acquire);
        let shut_ev = tap.shutdown_event.load(Ordering::Acquire);

        // If the launching host PID already vanished before OpenProcess ran, restore right away
        // while keeping the live TAP advised for future taskpill.exe launches.
        if host_pid != 0 && host_proc.is_null() {
            let err = windows_sys::Win32::Foundation::GetLastError();
            if err == windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER {
                let view = tap.state_view.load(Ordering::Acquire);
                let mut should_restore = true;
                if !view.is_null() {
                    if let Err(new_pid) = (*view).host_pid.compare_exchange(
                        host_pid,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        if new_pid != 0 && new_pid != host_pid {
                            should_restore = false;
                        }
                    }
                    if should_restore {
                        (*view).host_connected.store(0, Ordering::Release);
                        (*view).mode.store(MODE_DEFAULT, Ordering::Release);
                    }
                }
                host_pid = 0;
                if should_restore {
                    tap.desired_mode.store(MODE_DEFAULT, Ordering::Release);
                    let done = CreateEventW(null(), 1, 0, null());
                    if TaskbarTap::dispatch_to_ui(owner, false, MODE_DEFAULT, false, done)
                        && !done.is_null()
                    {
                        let _ = WaitForSingleObject(done, 1000);
                    }
                    if !done.is_null() {
                        CloseHandle(done);
                    }
                    reset_taskbar_accent_in_explorer();
                }
            }
        }

        loop {
            if tap.cleanup_started.load(Ordering::Acquire) {
                break;
            }

            // Refresh host_proc handle if a new taskpill.exe PID reconnected
            let view = tap.state_view.load(Ordering::Acquire);
            let mut wait_timeout_ms: u32 = INFINITE;
            if !view.is_null() {
                let latest_pid = (*view).host_pid.load(Ordering::Acquire);
                if latest_pid != 0 && latest_pid != host_pid {
                    if !host_proc.is_null() {
                        CloseHandle(host_proc);
                    }
                    host_pid = latest_pid;
                    host_proc = OpenProcess(PROCESS_SYNCHRONIZE, 0, host_pid);
                    (*view).host_connected.store(
                        if host_proc.is_null() { 0 } else { 1 },
                        Ordering::Release,
                    );
                    tap.readvise_attempts.store(0, Ordering::Release);
                } else if latest_pid == 0 && !host_proc.is_null() {
                    CloseHandle(host_proc);
                    host_proc = null_mut();
                    host_pid = 0;
                    (*view).host_connected.store(0, Ordering::Release);
                }

                let cur_gen = (*view).generation.load(Ordering::Acquire);
                let cur_rescan = (*view).rescan_gen.load(Ordering::Acquire);
                let cur_mode = (*view).mode.load(Ordering::Acquire);
                let matched = (*view).matched_count.load(Ordering::Acquire);
                let last_hr = (*view).last_hr.load(Ordering::Acquire);

                let gen_changed = last_gen != Some(cur_gen);
                let rescan_changed = last_rescan_gen != Some(cur_rescan) && cur_rescan != 0;
                if gen_changed || rescan_changed {
                    tap.readvise_attempts.store(0, Ordering::Release);
                    tap.desired_mode.store(cur_mode, Ordering::Release);
                    let dispatched =
                        TaskbarTap::dispatch_to_ui(owner, false, cur_mode, true, null_mut());
                    if dispatched {
                        last_gen = Some(cur_gen);
                        last_rescan_gen = Some(cur_rescan);
                    } else {
                        // Dispatcher not yet captured (e.g. before first visual-tree callback)
                        wait_timeout_ms = 100;
                    }
                } else if cur_mode != MODE_DEFAULT
                    && (matched == 0 || last_hr == E_UNEXPECTED)
                    && tap.readvise_attempts.load(Ordering::Acquire) < MAX_READVISE_ATTEMPTS
                {
                    let _ = TaskbarTap::dispatch_to_ui(owner, false, cur_mode, true, null_mut());
                    wait_timeout_ms = 1500;
                }
            }

            let mut handles = [null_mut::<c_void>(); 3];
            let mut count: u32 = 0;
            let mut idx_shut: Option<u32> = None;
            let mut idx_ev: Option<u32> = None;
            let mut idx_host: Option<u32> = None;

            if !shut_ev.is_null() {
                idx_shut = Some(count);
                handles[count as usize] = shut_ev;
                count += 1;
            }
            if !state_ev.is_null() {
                idx_ev = Some(count);
                handles[count as usize] = state_ev;
                count += 1;
            }
            if !host_proc.is_null() {
                idx_host = Some(count);
                handles[count as usize] = host_proc;
                count += 1;
            }

            if count == 0 {
                break;
            }

            // Wait indefinitely when healthy (0% CPU); bounded only while self-healing
            let wait_res = WaitForMultipleObjects(count, handles.as_ptr(), 0, wait_timeout_ms);
            if wait_res == windows_sys::Win32::Foundation::WAIT_TIMEOUT {
                continue;
            }
            let signaled = wait_res.wrapping_sub(WAIT_OBJECT_0);

            if Some(signaled) == idx_shut {
                break;
            } else if Some(signaled) == idx_host {
                // Host taskpill.exe exited or crashed: restore taskbar Opacity = 1.0 & native accent,
                // while KEEPING this live TAP advised so the next launch reconnects with 0 errors!
                let view = tap.state_view.load(Ordering::Acquire);
                let mut should_restore = true;
                if !view.is_null() {
                    match (*view).host_pid.compare_exchange(
                        host_pid,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => {
                            (*view).host_connected.store(0, Ordering::Release);
                            (*view).mode.store(MODE_DEFAULT, Ordering::Release);
                        }
                        Err(new_pid) if new_pid != 0 && new_pid != host_pid => {
                            // A fresh taskpill.exe already claimed the TAP before we woke up
                            should_restore = false;
                        }
                        Err(_) => {
                            (*view).host_connected.store(0, Ordering::Release);
                            (*view).mode.store(MODE_DEFAULT, Ordering::Release);
                        }
                    }
                }
                if !host_proc.is_null() {
                    CloseHandle(host_proc);
                    host_proc = null_mut();
                }
                host_pid = 0;

                if should_restore {
                    tap.desired_mode.store(MODE_DEFAULT, Ordering::Release);
                    if !view.is_null() {
                        last_gen = Some((*view).generation.load(Ordering::Acquire));
                    }
                    let done = CreateEventW(null(), 1, 0, null());
                    if TaskbarTap::dispatch_to_ui(owner, false, MODE_DEFAULT, false, done)
                        && !done.is_null()
                    {
                        let _ = WaitForSingleObject(done, 1000);
                    }
                    if !done.is_null() {
                        CloseHandle(done);
                    }
                    reset_taskbar_accent_in_explorer();
                }
                continue;
            } else if Some(signaled) == idx_ev {
                continue;
            } else {
                break;
            }
        }

        if !host_proc.is_null() {
            CloseHandle(host_proc);
        }
        CoUninitialize();
        TaskbarTap::release(owner);
        DLL_REF_COUNT.fetch_sub(1, Ordering::AcqRel);
    }));
    0
}

// =========================================================================
// IObjectWithSite & IVisualTreeServiceCallback2 trampolines
// =========================================================================

unsafe extern "system" fn tap_site_qi(
    this: *mut c_void,
    iid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        if this.is_null() {
            return E_INVALIDARG;
        }
        let owner = (*(this as *mut SiteSub)).owner;
        TaskbarTap::query_interface(owner, iid, ppv)
    }))
    .unwrap_or(E_FAIL)
}

unsafe extern "system" fn tap_site_add_ref(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        TaskbarTap::add_ref((*(this as *mut SiteSub)).owner)
    }))
    .unwrap_or(1)
}

unsafe extern "system" fn tap_site_release(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        TaskbarTap::release((*(this as *mut SiteSub)).owner)
    }))
    .unwrap_or(0)
}

unsafe extern "system" fn tap_cb_qi(
    this: *mut c_void,
    iid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        if this.is_null() {
            return E_INVALIDARG;
        }
        let owner = (*(this as *mut CallbackSub)).owner;
        TaskbarTap::query_interface(owner, iid, ppv)
    }))
    .unwrap_or(E_FAIL)
}

unsafe extern "system" fn tap_cb_add_ref(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        TaskbarTap::add_ref((*(this as *mut CallbackSub)).owner)
    }))
    .unwrap_or(1)
}

unsafe extern "system" fn tap_cb_release(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        TaskbarTap::release((*(this as *mut CallbackSub)).owner)
    }))
    .unwrap_or(0)
}

unsafe extern "system" fn tap_set_site(this: *mut c_void, p_unk_site: *mut c_void) -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        if this.is_null() {
            return E_INVALIDARG;
        }
        let owner = (*(this as *mut SiteSub)).owner;
        let tap = &*owner;

        if p_unk_site.is_null() {
            let shut = tap.shutdown_event.load(Ordering::Acquire);
            if !tap.cleanup_started.swap(true, Ordering::AcqRel) {
                tap.publish_alive_state(false);
                if !shut.is_null() {
                    SetEvent(shut);
                }
                if !TaskbarTap::dispatch_to_ui(owner, true, MODE_DEFAULT, false, null_mut()) {
                    // Fallback when no UI dispatcher is available: break COM cycle cleanly.
                    tap.release_com_ptrs();
                }
            } else if !shut.is_null() {
                SetEvent(shut);
            }
            return S_OK;
        }

        // Reset prior state if SetSite is called again
        tap.cleanup_started.store(false, Ordering::Release);
        tap.readvise_attempts.store(0, Ordering::Release);
        tap.publish_alive_state(false);
        tap.release_com_ptrs();

        com_add_ref(p_unk_site);
        tap.site_ptr.store(p_unk_site, Ordering::Release);

        let (initial_mode, host_pid) = tap.open_shared_ipc();
        tap.desired_mode.store(initial_mode, Ordering::Release);

        let (hr_vts, vts) = com_query_interface(p_unk_site, &IID_IVISUAL_TREE_SERVICE3);
        if !is_hr_ok(hr_vts) || vts.is_null() {
            tap.set_last_hr(hr_vts);
            tap.publish_alive_state(false);
            tap.release_com_ptrs();
            return hr_vts;
        }
        tap.vts_ptr.store(vts, Ordering::Release);

        let (hr_diag, diag) = com_query_interface(p_unk_site, &IID_IXAML_DIAGNOSTICS);
        if !is_hr_ok(hr_diag) || diag.is_null() {
            tap.set_last_hr(hr_diag);
            tap.publish_alive_state(false);
            tap.release_com_ptrs();
            return hr_diag;
        }
        tap.xaml_diag_ptr.store(diag, Ordering::Release);

        // Try capturing CoreDispatcher (may return null on some XAML island builds;
        // OnVisualTreeChange also captures Windows.System.DispatcherQueue as backup).
        let diag_vtbl = *(diag as *mut *const IXamlDiagnosticsVtbl);
        if !diag_vtbl.is_null() {
            let mut disp_insp: *mut c_void = null_mut();
            let hr_d = ((*diag_vtbl).get_dispatcher)(diag, &mut disp_insp);
            if is_hr_ok(hr_d) && !disp_insp.is_null() {
                let (hr_cd, core_disp) = com_query_interface(disp_insp, &IID_ICORE_DISPATCHER);
                com_release(disp_insp);
                if is_hr_ok(hr_cd) && !core_disp.is_null() {
                    tap.core_disp_ptr.store(core_disp, Ordering::Release);
                }
            }
        }

        // Register visual tree callback (replays existing taskbar elements immediately)
        let vts_vtbl = *(vts as *mut *const IVisualTreeService3Vtbl);
        if vts_vtbl.is_null() {
            tap.set_last_hr(E_FAIL);
            tap.publish_alive_state(false);
            tap.release_com_ptrs();
            return E_FAIL;
        }
        let cb_ptr = (&raw mut (*owner).callback).cast::<c_void>();
        tap.advised.store(true, Ordering::Release);
        let hr_adv = ((*vts_vtbl).advise_visual_tree_change)(vts, cb_ptr);
        tap.set_last_hr(hr_adv);
        if !is_hr_ok(hr_adv) {
            tap.advised.store(false, Ordering::Release);
            tap.publish_alive_state(false);
            tap.release_com_ptrs();
            return hr_adv;
        }

        // Run a recursive rescan right after advise so any out-of-order children are matched
        let count = tap
            .tree
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rescan_all_targets();
        let view = tap.state_view.load(Ordering::Acquire);
        if !view.is_null() {
            (*view).matched_count.store(count, Ordering::Release);
        }
        // Only advertise tap_alive + per-PID alive event once AdviseVisualTreeChange succeeded
        tap.publish_alive_state(true);

        // Spawn tiny background monitor thread (0% CPU; blocks on event + host PID)
        let args = Box::into_raw(Box::new(MonitorArgs { owner, host_pid }));
        DLL_REF_COUNT.fetch_add(1, Ordering::AcqRel);
        TaskbarTap::add_ref(owner);
        let hthread = CreateThread(
            null(),
            0,
            Some(monitor_thread_proc),
            args.cast::<c_void>(),
            0,
            null_mut(),
        );
        if !hthread.is_null() {
            CloseHandle(hthread);
        } else {
            drop(Box::from_raw(args));
            TaskbarTap::release(owner);
            DLL_REF_COUNT.fetch_sub(1, Ordering::AcqRel);
        }

        S_OK
    }));
    res.unwrap_or(E_FAIL)
}

unsafe extern "system" fn tap_get_site(
    this: *mut c_void,
    riid: *const Guid,
    ppv_site: *mut *mut c_void,
) -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        if ppv_site.is_null() {
            return E_POINTER;
        }
        *ppv_site = null_mut();
        if this.is_null() || riid.is_null() {
            return E_INVALIDARG;
        }
        let tap = &*(*(this as *mut SiteSub)).owner;
        let site = tap.site_ptr.load(Ordering::Acquire);
        if site.is_null() {
            return E_FAIL;
        }
        let (hr, out) = com_query_interface(site, &*riid);
        if is_hr_ok(hr) {
            *ppv_site = out;
        }
        hr
    }));
    res.unwrap_or(E_FAIL)
}

unsafe extern "system" fn tap_on_visual_tree_change(
    this: *mut c_void,
    relation: ParentChildRelation,
    element: VisualElement,
    mutation_type: i32,
) -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        if this.is_null() {
            return S_OK;
        }
        let owner = (*(this as *mut CallbackSub)).owner;
        let tap = &*owner;
        if tap.cleanup_started.load(Ordering::Acquire) {
            return S_OK;
        }

        // Capture DispatcherQueue on the XAML UI thread if CoreDispatcher was unavailable
        if tap.core_disp_ptr.load(Ordering::Acquire).is_null()
            && tap.disp_queue_ptr.load(Ordering::Acquire).is_null()
        {
            let dq = try_get_current_dispatcher_queue();
            if !dq.is_null() {
                if tap
                    .disp_queue_ptr
                    .compare_exchange(null_mut(), dq, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    com_release(dq);
                }
            }
        }

        if mutation_type == 0 {
            // VisualMutationType::Add
            let type_name = bstr_to_string(element.element_type);
            let name = bstr_to_string(element.name);
            let (is_new_target, count) = {
                let mut tree = tap.tree.lock().unwrap_or_else(|e| e.into_inner());
                let matched = tree.on_add(relation.parent, element.handle, type_name, name);
                (matched, tree.target_count())
            };
            let view = tap.state_view.load(Ordering::Acquire);
            if !view.is_null() {
                (*view).matched_count.store(count, Ordering::Release);
            }
            if is_new_target {
                let mode = tap.desired_mode.load(Ordering::Acquire);
                let opacity = if mode == MODE_DEFAULT { 1.0 } else { 0.0 };
                let hr = tap.set_element_opacity(element.handle, opacity);
                tap.set_last_hr(hr);
                if !view.is_null() {
                    (*view).applied_mode.store(mode, Ordering::Release);
                }
            }
        } else {
            // VisualMutationType::Remove
            let count = {
                let mut tree = tap.tree.lock().unwrap_or_else(|e| e.into_inner());
                tree.on_remove(element.handle);
                tree.target_count()
            };
            let view = tap.state_view.load(Ordering::Acquire);
            if !view.is_null() {
                (*view).matched_count.store(count, Ordering::Release);
            }
        }

        S_OK
    }));
    let _ = res;
    S_OK
}

unsafe extern "system" fn tap_on_element_state_changed(
    _this: *mut c_void,
    _element: InstanceHandle,
    _element_state: i32,
    _context: *const u16,
) -> HRESULT {
    S_OK
}

// =========================================================================
// IClassFactory implementation
// =========================================================================

#[repr(C)]
struct TapClassFactory {
    vtbl: *const IClassFactoryVtbl,
    ref_count: AtomicU32,
}

static CLASS_FACTORY_VTBL: IClassFactoryVtbl = IClassFactoryVtbl {
    query_interface: cf_qi,
    add_ref: cf_add_ref,
    release: cf_release,
    create_instance: cf_create_instance,
    lock_server: cf_lock_server,
};

unsafe extern "system" fn cf_qi(
    this: *mut c_void,
    iid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        if ppv.is_null() {
            return E_POINTER;
        }
        *ppv = null_mut();
        if this.is_null() || iid.is_null() {
            return E_INVALIDARG;
        }
        let target = *iid;
        if target == IID_IUNKNOWN || target == IID_ICLASS_FACTORY {
            let cf = &*(this as *mut TapClassFactory);
            cf.ref_count.fetch_add(1, Ordering::AcqRel);
            *ppv = this;
            S_OK
        } else {
            E_NOINTERFACE
        }
    }))
    .unwrap_or(E_FAIL)
}

unsafe extern "system" fn cf_add_ref(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let cf = &*(this as *mut TapClassFactory);
        cf.ref_count.fetch_add(1, Ordering::AcqRel) + 1
    }))
    .unwrap_or(1)
}

unsafe extern "system" fn cf_release(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let cf = this as *mut TapClassFactory;
        let prev = (*cf).ref_count.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            drop(Box::from_raw(cf));
            DLL_REF_COUNT.fetch_sub(1, Ordering::AcqRel);
            0
        } else {
            prev - 1
        }
    }))
    .unwrap_or(0)
}

unsafe extern "system" fn cf_create_instance(
    _this: *mut c_void,
    p_unk_outer: *mut c_void,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        if ppv.is_null() {
            return E_POINTER;
        }
        *ppv = null_mut();
        if !p_unk_outer.is_null() {
            // CLASS_E_NOAGGREGATION
            return 0x8004_0110u32 as i32;
        }
        if riid.is_null() {
            return E_INVALIDARG;
        }
        let tap = TaskbarTap::new_raw();
        let hr = TaskbarTap::query_interface(tap, riid, ppv);
        TaskbarTap::release(tap);
        hr
    }))
    .unwrap_or(E_FAIL)
}

unsafe extern "system" fn cf_lock_server(_this: *mut c_void, f_lock: BOOL) -> HRESULT {
    if f_lock != 0 {
        DLL_REF_COUNT.fetch_add(1, Ordering::AcqRel);
    } else {
        DLL_REF_COUNT.fetch_sub(1, Ordering::AcqRel);
    }
    S_OK
}

// =========================================================================
// DLL Entry Points
// =========================================================================

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        unsafe {
            DisableThreadLibraryCalls(hinst);
        }
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn DllGetClassObject(
    rclsid: *const Guid,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        if ppv.is_null() {
            return E_POINTER;
        }
        *ppv = null_mut();
        if rclsid.is_null() || riid.is_null() {
            return E_INVALIDARG;
        }
        if *rclsid != CLSID_TASKPILL_TB_TAP {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let target = *riid;
        if target != IID_IUNKNOWN && target != IID_ICLASS_FACTORY {
            return E_NOINTERFACE;
        }
        DLL_REF_COUNT.fetch_add(1, Ordering::AcqRel);
        let cf = Box::into_raw(Box::new(TapClassFactory {
            vtbl: &CLASS_FACTORY_VTBL,
            ref_count: AtomicU32::new(1),
        }));
        *ppv = cf.cast::<c_void>();
        S_OK
    }))
    .unwrap_or(E_FAIL)
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if DLL_REF_COUNT.load(Ordering::Acquire) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_deep_and_out_of_order_taskbar_elements() {
        let mut tree = TreeState::default();
        // Child arrives before its deeply nested TaskbarFrame / TaskbarBackground parents
        assert!(!tree.on_add(
            50,
            100,
            "Windows.UI.Xaml.Shapes.Rectangle".to_string(),
            "BackgroundFill".to_string(),
        ));
        assert!(!tree.on_add(
            50,
            101,
            "Windows.UI.Xaml.Shapes.Rectangle".to_string(),
            "BackgroundStroke".to_string(),
        ));
        // Build a 40-level wrapper chain (> old depth limit of 32)
        let mut prev = 1u64;
        for id in 2..=49u64 {
            tree.on_add(
                prev,
                id,
                "Windows.UI.Xaml.Controls.Grid".to_string(),
                String::new(),
            );
            prev = id;
        }
        tree.on_add(
            49,
            50,
            "Windows.UI.Xaml.Controls.Grid".to_string(),
            "RootGrid".to_string(),
        );
        // Finally attach the TaskbarFrame root at 1 -> recursive rescan catches 100 & 101
        tree.on_add(
            0,
            1,
            "Taskbar.TaskbarFrame".to_string(),
            String::new(),
        );
        let targets = tree.snapshot_targets();
        assert!(targets.contains(&100));
        assert!(targets.contains(&101));
        assert_eq!(targets.len(), 2);

        // Clean removal drops target and node metadata
        tree.on_remove(100);
        assert_eq!(tree.target_count(), 1);
    }

    #[test]
    fn ignores_non_taskbar_background_elements_and_keeps_search_pill_safe() {
        let mut tree = TreeState::default();
        tree.on_add(0, 1, "Taskbar.TaskbarFrame".to_string(), String::new());
        // Search pill child named BackgroundElement directly under TaskbarFrame must NOT match
        assert!(!tree.on_add(
            1,
            2,
            "Windows.UI.Xaml.Shapes.Rectangle".to_string(),
            "BackgroundElement".to_string(),
        ));
        // BackgroundElement strictly inside TaskbarBackground DOES match
        tree.on_add(
            1,
            10,
            "Taskbar.TaskbarBackground".to_string(),
            String::new(),
        );
        assert!(tree.on_add(
            10,
            11,
            "Windows.UI.Xaml.Shapes.Rectangle".to_string(),
            "BackgroundElement".to_string(),
        ));
        // BackgroundFill outside any TaskbarFrame must NOT match
        assert!(!tree.on_add(
            999,
            1000,
            "Windows.UI.Xaml.Shapes.Rectangle".to_string(),
            "BackgroundFill".to_string(),
        ));
        assert_eq!(tree.snapshot_targets(), vec![11]);
    }
}

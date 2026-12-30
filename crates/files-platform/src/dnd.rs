//! Windows OLE drag-and-drop (CF_HDROP `IDataObject`, `IDropSource`, `IDropTarget`).
//!
//! Pure drop policy and path guards are separate from the COM wrappers so they can be tested
//! without an interactive drag loop. COM callbacks never borrow UI state: a `DropSink` receives
//! screen coordinates synchronously and must only queue UI work.

use crate::fastcopy::{same_volume, TransferMode};
use smooth_core::files::{decode_hdrop, encode_hdrop};
use std::cell::Cell;
use std::marker::PhantomData;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use windows::core::{implement, BOOL, HRESULT};
use windows::Win32::Foundation::{GlobalFree, HWND, POINTL};
use windows::Win32::System::Com::{IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT,
    DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc;

const E_NOTIMPL: HRESULT = HRESULT(0x80004001u32 as i32);
const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);
const E_OUTOFMEMORY: HRESULT = HRESULT(0x8007000Eu32 as i32);
const DV_E_FORMATETC: HRESULT = HRESULT(0x80040064u32 as i32);
const DV_E_DVASPECT: HRESULT = HRESULT(0x8004006Bu32 as i32);
const DV_E_TYMED: HRESULT = HRESULT(0x80040069u32 as i32);
const DATA_S_SAMEFORMATETC: HRESULT = HRESULT(0x00040130);
const DATADIR_GET: u32 = 1;
const MK_LBUTTON_BIT: u32 = 0x0001;
const MK_SHIFT_BIT: u32 = 0x0004;
const MK_CONTROL_BIT: u32 = 0x0008;
const DRAGDROP_S_DROP: HRESULT = HRESULT(0x00040100);
const DRAGDROP_S_CANCEL: HRESULT = HRESULT(0x00040101);
const DRAGDROP_S_USEDEFAULTCURSORS: HRESULT = HRESULT(0x00040102);

thread_local! {
    static INTERNAL_DRAG: Cell<bool> = const { Cell::new(false) };
}
struct InternalDragGuard;
impl InternalDragGuard {
    fn enter() -> Self {
        INTERNAL_DRAG.with(|flag| flag.set(true));
        Self
    }
}
impl Drop for InternalDragGuard {
    fn drop(&mut self) {
        INTERNAL_DRAG.with(|flag| flag.set(false));
    }
}
fn internal_drag_active() -> bool {
    INTERNAL_DRAG.with(Cell::get)
}

fn modifiers_from_keys(keys: MODIFIERKEYS_FLAGS) -> (bool, bool) {
    let bits = keys.0;
    (bits & MK_CONTROL_BIT != 0, bits & MK_SHIFT_BIT != 0)
}

/// Mask the source's allowed effects to the two effects this target understands. The effect
/// returned during DragEnter/DragOver is the negotiated cursor effect; it is not a promise that
/// an external target-owned transfer has completed. External Moves are queued as Move work and
/// answered with DROPEFFECT_NONE at Drop so the source never deletes the originals first.
pub fn allowed_for_source(allowed: u32, _internal: bool) -> u32 {
    allowed & (DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0)
}

fn hresult_err(hr: HRESULT) -> windows::core::Error {
    windows::core::Error::from_hresult(hr)
}

fn format_accepts(format: &FORMATETC) -> bool {
    format.cfFormat == CF_HDROP.0 && format.dwAspect == DVASPECT_CONTENT.0 && format.lindex == -1 && format.tymed == TYMED_HGLOBAL.0 as u32
}

fn hdrop_format() -> FORMATETC {
    FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

/// Drop policy result. `DropMode` maps directly to the existing fastcopy transfer mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropMode {
    Copy,
    Move,
}

impl DropMode {
    pub fn transfer(self) -> TransferMode {
        match self {
            Self::Copy => TransferMode::Copy,
            Self::Move => TransferMode::Move,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropReject {
    MissingTarget,
    MissingSource,
    InvalidPath,
    IntoSelf,
    SameParentMove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropTargetHit {
    pub folder: PathBuf,
}

pub trait DropSink: Send + Sync {
    /// Hit-test a physical screen point (OLE supplies screen coordinates).
    fn hit_test(&self, screen_x: i32, screen_y: i32) -> Option<DropTargetHit>;
    fn highlight(&self, hit: Option<&DropTargetHit>);
    fn dropped(&self, hit: &DropTargetHit, paths: Vec<PathBuf>, mode: DropMode) -> bool;
}

pub fn encode_paths(paths: &[PathBuf]) -> Option<Vec<u8>> {
    let wide: Option<Vec<Vec<u16>>> = paths
        .iter()
        .map(|p| {
            let units: Vec<u16> = p.as_os_str().encode_wide().collect();
            (!units.is_empty()).then_some(units)
        })
        .collect();
    encode_hdrop(&wide?)
}

pub fn decode_paths(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let wide = decode_hdrop(bytes)?;
    let paths: Vec<PathBuf> = wide.into_iter().map(|units| PathBuf::from(std::ffi::OsString::from_wide(&units))).collect();
    if paths.is_empty() || paths.iter().any(|p| !p.is_absolute()) {
        None
    } else {
        Some(paths)
    }
}

/// Apply the Windows drag modifiers and the source's allowed mask.
/// Ctrl forces Copy, Shift forces Move. Ctrl wins if both are held. An explicitly requested
/// effect that the source does not allow yields `None` instead of silently reversing intent.
pub fn drop_effect_for(allowed: u32, ctrl: bool, shift: bool, same_volume: bool) -> Option<DropMode> {
    let allowed = allowed & (DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
    if allowed == 0 {
        return None;
    }
    let desired = if ctrl {
        DropMode::Copy
    } else if shift || same_volume {
        DropMode::Move
    } else {
        DropMode::Copy
    };
    let (bit, other) = match desired {
        DropMode::Copy => (DROPEFFECT_COPY.0, DROPEFFECT_MOVE.0),
        DropMode::Move => (DROPEFFECT_MOVE.0, DROPEFFECT_COPY.0),
    };
    if allowed & bit != 0 {
        Some(desired)
    } else if !ctrl && !shift && allowed & other != 0 {
        // No explicit modifier asked for a direction. A copy-only source on the same volume (or
        // a move-only source on another volume) falls back to the other effect it permits.
        Some(match desired {
            DropMode::Copy => DropMode::Move,
            DropMode::Move => DropMode::Copy,
        })
    } else {
        None
    }
}

fn comparable(path: &Path) -> Option<String> {
    // canonicalize resolves junctions/short-name aliases for existing paths. All drop sources
    // and targets are verified to exist before this is called.
    let norm = std::fs::canonicalize(path).ok()?;
    Some(norm.to_string_lossy().to_lowercase())
}

fn is_within(target: &str, root: &str) -> bool {
    target == root || target.strip_prefix(root).is_some_and(|rest| rest.starts_with('\\') || rest.starts_with('/'))
}

/// Validate an incoming drop against the resolved target folder. The same rules are applied on
/// DragOver and again on Drop.
pub fn validate_drop(sources: &[PathBuf], target: &Path, mode: DropMode) -> Result<(), DropReject> {
    if sources.is_empty() {
        return Err(DropReject::InvalidPath);
    }
    let target_meta = std::fs::symlink_metadata(target).map_err(|_| DropReject::MissingTarget)?;
    if !target_meta.is_dir() || is_reparse_attr(&target_meta) {
        return Err(DropReject::MissingTarget);
    }
    let target_norm = comparable(target).ok_or(DropReject::MissingTarget)?;
    for source in sources {
        let meta = std::fs::symlink_metadata(source).map_err(|_| DropReject::MissingSource)?;
        if is_reparse_attr(&meta) {
            return Err(DropReject::InvalidPath);
        }
        let src_norm = comparable(source).ok_or(DropReject::InvalidPath)?;
        if meta.is_dir() && is_within(&target_norm, &src_norm) {
            return Err(DropReject::IntoSelf);
        }
        if mode == DropMode::Move {
            if let Some(parent) = source.parent().and_then(comparable) {
                if parent == target_norm {
                    return Err(DropReject::SameParentMove);
                }
            }
        }
    }
    Ok(())
}

fn is_reparse_attr(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

/// Coerce a file selection into a CF_HDROP data object. The payload is one moveable HGLOBAL per
/// GetData call, with ownership transferred in STGMEDIUM.
#[implement(IDataObject)]
struct HdropData {
    bytes: Vec<u8>,
}

pub fn hdrop_object(paths: &[PathBuf]) -> Result<IDataObject, String> {
    let bytes = encode_paths(paths).ok_or_else(|| "Nothing to drag".to_string())?;
    let object: IDataObject = HdropData { bytes }.into();
    Ok(object)
}

fn medium_from_bytes(bytes: &[u8]) -> windows::core::Result<STGMEDIUM> {
    if bytes.is_empty() {
        return Err(hresult_err(E_INVALIDARG));
    }
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.map_err(|_| hresult_err(E_OUTOFMEMORY))?;
    let ptr = unsafe { GlobalLock(global) } as *mut u8;
    if ptr.is_null() {
        unsafe {
            let _ = GlobalFree(Some(global));
        }
        return Err(hresult_err(E_OUTOFMEMORY));
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(global);
    }
    Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: global }, pUnkForRelease: std::mem::ManuallyDrop::new(None) })
}

impl IDataObject_Impl for HdropData_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if pformatetcin.is_null() {
            return Err(hresult_err(E_INVALIDARG));
        }
        let format = unsafe { &*pformatetcin };
        if !format_accepts(format) {
            return Err(hresult_err(if format.cfFormat != CF_HDROP.0 {
                DV_E_FORMATETC
            } else if (format.dwAspect & DVASPECT_CONTENT.0) == 0 {
                DV_E_DVASPECT
            } else {
                DV_E_TYMED
            }));
        }
        medium_from_bytes(&self.bytes)
    }

    fn GetDataHere(&self, _pformatetc: *const FORMATETC, _pmedium: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(hresult_err(E_NOTIMPL))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if pformatetc.is_null() {
            return E_INVALIDARG;
        }
        let format = unsafe { &*pformatetc };
        if format.cfFormat != CF_HDROP.0 || format.lindex != -1 {
            return DV_E_FORMATETC;
        }
        if format.dwAspect != DVASPECT_CONTENT.0 {
            return DV_E_DVASPECT;
        }
        if format.tymed != TYMED_HGLOBAL.0 as u32 {
            return DV_E_TYMED;
        }
        HRESULT(0)
    }

    fn GetCanonicalFormatEtc(&self, pformatectin: *const FORMATETC, pformatetcout: *mut FORMATETC) -> HRESULT {
        if pformatectin.is_null() || pformatetcout.is_null() {
            return E_INVALIDARG;
        }
        unsafe {
            *pformatetcout = *pformatectin;
            (*pformatetcout).ptd = std::ptr::null_mut();
        }
        if format_accepts(unsafe { &*pformatectin }) {
            DATA_S_SAMEFORMATETC
        } else {
            DV_E_FORMATETC
        }
    }

    fn SetData(&self, pformatetc: *const FORMATETC, pmedium: *const STGMEDIUM, _frelease: BOOL) -> windows::core::Result<()> {
        if pformatetc.is_null() || pmedium.is_null() {
            return Err(hresult_err(E_INVALIDARG));
        }
        Err(hresult_err(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET {
            return Err(hresult_err(E_INVALIDARG));
        }
        unsafe { SHCreateStdEnumFmtEtc(&[hdrop_format()]) }
    }

    fn DAdvise(&self, _pformatetc: *const FORMATETC, _advf: u32, _padvsink: windows::core::Ref<IAdviseSink>) -> windows::core::Result<u32> {
        Err(hresult_err(E_NOTIMPL))
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(hresult_err(E_NOTIMPL))
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(hresult_err(E_NOTIMPL))
    }
}

#[implement(IDropSource)]
struct HdropSource;

impl IDropSource_Impl for HdropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if grfkeystate.0 & MK_LBUTTON_BIT != 0 {
            HRESULT(0)
        } else {
            DRAGDROP_S_DROP
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Balanced OLE registration. Keeping this guard on the UI thread means a successful
/// `OleInitialize` (including `S_FALSE`) is always matched by `OleUninitialize`.
pub struct OleGuard {
    active: bool,
    _affinity: PhantomData<Rc<()>>,
}

impl Drop for OleGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe { OleUninitialize() };
        }
    }
}

pub fn ole_initialize() -> Result<OleGuard, String> {
    match unsafe { OleInitialize(None) } {
        Ok(()) => Ok(OleGuard { active: true, _affinity: PhantomData }),
        Err(err) => Err(format!("OLE initialization failed: {}", err.message())),
    }
}

pub fn drag_files(paths: &[PathBuf]) -> Result<DROPEFFECT, String> {
    let data = hdrop_object(paths)?;
    let source: IDropSource = HdropSource.into();
    let mut effect = DROPEFFECT_NONE;
    let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
    let _internal = InternalDragGuard::enter();
    let hr = unsafe { DoDragDrop(&data, &source, allowed, &mut effect) };
    if hr.is_err() && hr != DRAGDROP_S_DROP && hr != DRAGDROP_S_CANCEL {
        return Err(format!("Drag-and-drop failed: {}", windows::core::Error::from_hresult(hr).message()));
    }
    Ok(effect)
}

/// Read CF_HDROP from an arbitrary IDataObject without taking ownership of the medium past the
/// guard. Never calls DragFinish on a borrowed handle.
pub fn paths_from_object(object: &IDataObject) -> Option<Vec<PathBuf>> {
    let format = hdrop_format();
    let medium = unsafe { object.GetData(&format).ok()? };
    let guard = MediumGuard(medium);
    if guard.0.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    let global = unsafe { guard.0.u.hGlobal };
    if global.0.is_null() {
        return None;
    }
    let len = unsafe { GlobalSize(global) };
    if len == 0 {
        return None;
    }
    let ptr = unsafe { GlobalLock(global) } as *const u8;
    if ptr.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let out = decode_paths(bytes);
    unsafe {
        let _ = GlobalUnlock(global);
    }
    out
}

struct MediumGuard(STGMEDIUM);
impl Drop for MediumGuard {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

#[implement(IDropTarget)]
struct DropTarget {
    sink: Arc<dyn DropSink>,
    state: Mutex<TargetState>,
}
struct TargetState {
    paths: Vec<PathBuf>,
    allowed: u32,
    highlight: Option<DropTargetHit>,
}

impl DropTarget {
    fn new(sink: Arc<dyn DropSink>) -> Self {
        Self { sink, state: Mutex::new(TargetState { paths: Vec::new(), allowed: 0, highlight: None }) }
    }

    fn resolve(&self, screen_x: i32, screen_y: i32, allowed: u32, paths: &[PathBuf], keys: MODIFIERKEYS_FLAGS) -> (DROPEFFECT, Option<DropTargetHit>, Option<DropMode>, bool) {
        let Some(hit) = self.sink.hit_test(screen_x, screen_y) else {
            self.set_highlight(None);
            return (DROPEFFECT_NONE, None, None, false);
        };
        let (ctrl, shift) = modifiers_from_keys(keys);
        let same = paths.iter().all(|p| same_volume(p, &hit.folder));
        let Some(mode) = drop_effect_for(allowed, ctrl, shift, same) else {
            self.set_highlight(None);
            return (DROPEFFECT_NONE, Some(hit), None, false);
        };
        if validate_drop(paths, &hit.folder, mode).is_err() {
            self.set_highlight(None);
            return (DROPEFFECT_NONE, Some(hit), None, false);
        }
        self.set_highlight(Some(hit.clone()));
        let effect = DROPEFFECT(match mode {
            DropMode::Copy => DROPEFFECT_COPY.0,
            DropMode::Move => DROPEFFECT_MOVE.0,
        });
        (effect, Some(hit), Some(mode), true)
    }

    fn set_highlight(&self, hit: Option<DropTargetHit>) {
        let mut state = match self.state.lock() {
            Ok(s) => s,
            Err(_) => return,
        };
        if state.highlight == hit {
            return;
        }
        state.highlight = hit.clone();
        drop(state);
        self.sink.highlight(hit.as_ref());
    }

    fn enter(&self, object: &IDataObject, allowed_in: DROPEFFECT, keys: MODIFIERKEYS_FLAGS, x: i32, y: i32) -> DROPEFFECT {
        let Some(paths) = paths_from_object(object) else {
            let _ = self.leave();
            return DROPEFFECT_NONE;
        };
        let allowed = allowed_for_source(allowed_in.0, internal_drag_active());
        if let Ok(mut state) = self.state.lock() {
            state.paths = paths.clone();
            state.allowed = allowed;
        }
        let (effect, _, _, _) = self.resolve(x, y, allowed, &paths, keys);
        effect
    }

    fn over(&self, x: i32, y: i32, keys: MODIFIERKEYS_FLAGS) -> DROPEFFECT {
        let (allowed, paths) = {
            let state = match self.state.lock() {
                Ok(s) => s,
                Err(_) => return DROPEFFECT_NONE,
            };
            if state.paths.is_empty() {
                return DROPEFFECT_NONE;
            }
            (state.allowed, state.paths.clone())
        };
        self.resolve(x, y, allowed, &paths, keys).0
    }

    fn drop_now(&self, object: &IDataObject, keys: MODIFIERKEYS_FLAGS, x: i32, y: i32) -> DROPEFFECT {
        let Some(paths) = paths_from_object(object) else {
            let _ = self.leave();
            return DROPEFFECT_NONE;
        };
        let allowed = self.state.lock().map(|s| s.allowed).unwrap_or(0);
        let allowed = allowed_for_source(allowed, internal_drag_active());
        let (effect, hit, mode, valid) = self.resolve(x, y, allowed, &paths, keys);
        self.set_highlight(None);
        let mut result = DROPEFFECT_NONE;
        if valid {
            if let (Some(hit), Some(mode)) = (hit, mode) {
                if self.sink.dropped(&hit, paths, mode) {
                    // A target-owned external Move is now queued in Smooth Files. Returning
                    // DROPEFFECT_NONE (and never setting Performed DropEffect to MOVE) is
                    // conservative: the OLE source must not delete originals before our
                    // asynchronous operation actually succeeds. Internal drags use our own data
                    // object and never derive deletion from the returned effect, so they keep
                    // the negotiated Move result for accurate feedback.
                    result = if mode == DropMode::Move && !internal_drag_active() { DROPEFFECT_NONE } else { effect };
                }
            }
        }
        if let Ok(mut state) = self.state.lock() {
            state.paths.clear();
            state.allowed = 0;
        }
        result
    }

    fn leave(&self) -> windows::core::Result<()> {
        if let Ok(mut state) = self.state.lock() {
            state.paths.clear();
            state.allowed = 0;
        }
        self.set_highlight(None);
        Ok(())
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(&self, pdataobj: windows::core::Ref<IDataObject>, grfkeystate: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows::core::Result<()> {
        if pdweffect.is_null() {
            return Err(hresult_err(E_INVALIDARG));
        }
        let Some(object) = pdataobj.as_ref() else {
            unsafe { *pdweffect = DROPEFFECT_NONE };
            return Ok(());
        };
        let incoming = unsafe { *pdweffect };
        let effect = self.enter(object, incoming, grfkeystate, pt.x, pt.y);
        unsafe { *pdweffect = effect };
        Ok(())
    }

    fn DragOver(&self, grfkeystate: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows::core::Result<()> {
        if pdweffect.is_null() {
            return Err(hresult_err(E_INVALIDARG));
        }
        let effect = self.over(pt.x, pt.y, grfkeystate);
        unsafe { *pdweffect = effect };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.leave()
    }

    fn Drop(&self, pdataobj: windows::core::Ref<IDataObject>, grfkeystate: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows::core::Result<()> {
        if pdweffect.is_null() {
            return Err(hresult_err(E_INVALIDARG));
        }
        let effect = match pdataobj.as_ref() {
            Some(object) => self.drop_now(object, grfkeystate, pt.x, pt.y),
            None => {
                let _ = self.leave();
                DROPEFFECT_NONE
            }
        };
        unsafe { *pdweffect = effect };
        Ok(())
    }
}

/// Register a drop target and keep its COM object alive until revoked. Teardown is explicit
/// (`RevokeDragDrop`) and also runs on Drop.
pub struct DropRegistration {
    hwnd: HWND,
    _target: IDropTarget,
}
impl Drop for DropRegistration {
    fn drop(&mut self) {
        unsafe {
            let _ = RevokeDragDrop(self.hwnd);
        }
    }
}
pub fn register_drop_target(hwnd: HWND, sink: Arc<dyn DropSink>) -> Result<DropRegistration, String> {
    let target: IDropTarget = DropTarget::new(sink).into();
    unsafe { RegisterDragDrop(hwnd, &target) }.map_err(|e| format!("RegisterDragDrop failed: {}", e.message()))?;
    Ok(DropRegistration { hwnd, _target: target })
}

pub fn drop_effect_mode(effect: DROPEFFECT) -> Option<DropMode> {
    if effect.0 & DROPEFFECT_MOVE.0 != 0 {
        Some(DropMode::Move)
    } else if effect.0 & DROPEFFECT_COPY.0 != 0 {
        Some(DropMode::Copy)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    static NEXT: AtomicU64 = AtomicU64::new(0);
    fn fixture() -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("target").join("v02-phase2-verification").join("dnd").join("tests");
        let d = base.join(format!("{}-{}", std::process::id(), n));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn drop_effect_rules_honor_modifiers_and_allowed_mask() {
        let copy_or_move = DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0;
        assert_eq!(drop_effect_for(copy_or_move, false, false, true), Some(DropMode::Move));
        assert_eq!(drop_effect_for(copy_or_move, false, false, false), Some(DropMode::Copy));
        assert_eq!(drop_effect_for(copy_or_move, true, false, true), Some(DropMode::Copy));
        assert_eq!(drop_effect_for(copy_or_move, false, true, false), Some(DropMode::Move));
        assert_eq!(drop_effect_for(copy_or_move, true, true, true), Some(DropMode::Copy));
        assert_eq!(drop_effect_for(DROPEFFECT_COPY.0, false, false, true), Some(DropMode::Copy));
        assert_eq!(drop_effect_for(DROPEFFECT_MOVE.0, false, false, false), Some(DropMode::Move));
        assert_eq!(allowed_for_source(copy_or_move, false), copy_or_move);
        assert_eq!(drop_effect_for(DROPEFFECT_COPY.0, false, true, true), None);
        assert_eq!(drop_effect_for(DROPEFFECT_MOVE.0, true, false, true), None);
        assert_eq!(drop_effect_for(0, false, false, true), None);
    }

    #[test]
    fn drop_validation_rejects_self_descendant_and_same_parent_move() {
        let t = fixture();
        let parent = t.join("folder");
        let child = parent.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let file = t.join("file.txt");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(validate_drop(std::slice::from_ref(&parent), &parent, DropMode::Move), Err(DropReject::IntoSelf));
        assert_eq!(validate_drop(std::slice::from_ref(&parent), &child, DropMode::Copy), Err(DropReject::IntoSelf));
        assert_eq!(validate_drop(std::slice::from_ref(&file), &t, DropMode::Move), Err(DropReject::SameParentMove));
        assert!(validate_drop(std::slice::from_ref(&file), &t, DropMode::Copy).is_ok());
        assert!(validate_drop(std::slice::from_ref(&file), &parent, DropMode::Move).is_ok());
        assert_eq!(validate_drop(&[t.join("missing")], &parent, DropMode::Copy), Err(DropReject::MissingSource));
        assert_eq!(validate_drop(&[file], &t.join("nope"), DropMode::Copy), Err(DropReject::MissingTarget));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn hdrop_data_object_round_trips_through_stgmedium() {
        let t = fixture();
        let a = t.join("alpha.txt");
        let b = t.join("βeta.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let paths = vec![a.clone(), b.clone()];
        let data = hdrop_object(&paths).unwrap();
        let format = hdrop_format();
        assert_eq!(unsafe { data.QueryGetData(&format) }, HRESULT(0));
        let text = FORMATETC { cfFormat: 1, ..format };
        assert_eq!(unsafe { data.QueryGetData(&text) }, DV_E_FORMATETC);
        for _ in 0..3 {
            let medium = unsafe { data.GetData(&format) }.unwrap();
            let mut guard = MediumGuard(medium);
            let global = unsafe { guard.0.u.hGlobal };
            let len = unsafe { GlobalSize(global) };
            assert!(len >= 20);
            let ptr = unsafe { GlobalLock(global) } as *const u8;
            assert!(!ptr.is_null());
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
            assert_eq!(decode_paths(bytes).unwrap(), paths);
            unsafe {
                let _ = GlobalUnlock(global);
            }
            let _ = &mut guard;
        }
        let enumr = unsafe { data.EnumFormatEtc(DATADIR_GET) }.unwrap();
        let mut one = [FORMATETC::default(); 1];
        let mut fetched = 0u32;
        let _ = unsafe { enumr.Next(&mut one, Some(&mut fetched)) };
        assert!(fetched >= 1);
        assert_eq!(one[0].cfFormat, CF_HDROP.0);
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn drop_source_continues_until_release_and_cancels_on_escape() {
        let source: IDropSource = HdropSource.into();
        let idle = MODIFIERKEYS_FLAGS(0);
        assert_eq!(unsafe { source.QueryContinueDrag(true, idle) }, DRAGDROP_S_CANCEL);
        assert_eq!(unsafe { source.QueryContinueDrag(false, idle) }, DRAGDROP_S_DROP);
        assert_eq!(unsafe { source.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(MK_LBUTTON_BIT)) }, HRESULT(0));
        assert_eq!(unsafe { source.GiveFeedback(DROPEFFECT_COPY) }, DRAGDROP_S_USEDEFAULTCURSORS);
    }

    struct MockSink {
        hit: Option<DropTargetHit>,
        events: Mutex<Vec<String>>,
        accept: bool,
    }
    impl DropSink for MockSink {
        fn hit_test(&self, _x: i32, _y: i32) -> Option<DropTargetHit> {
            self.hit.clone()
        }
        fn highlight(&self, hit: Option<&DropTargetHit>) {
            self.events.lock().unwrap().push(format!("highlight:{:?}", hit.map(|h| h.folder.display().to_string())));
        }
        fn dropped(&self, _hit: &DropTargetHit, paths: Vec<PathBuf>, mode: DropMode) -> bool {
            self.events.lock().unwrap().push(format!("drop:{}:{:?}", paths.len(), mode));
            self.accept
        }
    }

    #[implement(IDataObject)]
    struct RecordingExternalData {
        bytes: Vec<u8>,
        set_data_calls: Arc<Mutex<Vec<u16>>>,
    }

    impl IDataObject_Impl for RecordingExternalData_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            if pformatetcin.is_null() {
                return Err(hresult_err(E_INVALIDARG));
            }
            let format = unsafe { &*pformatetcin };
            if !format_accepts(format) {
                return Err(hresult_err(DV_E_FORMATETC));
            }
            medium_from_bytes(&self.bytes)
        }

        fn GetDataHere(&self, _pformatetc: *const FORMATETC, _pmedium: *mut STGMEDIUM) -> windows::core::Result<()> {
            Err(hresult_err(E_NOTIMPL))
        }

        fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
            if pformatetc.is_null() {
                return E_INVALIDARG;
            }
            if format_accepts(unsafe { &*pformatetc }) {
                HRESULT(0)
            } else {
                DV_E_FORMATETC
            }
        }

        fn GetCanonicalFormatEtc(&self, _pformatectin: *const FORMATETC, _pformatetcout: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }

        fn SetData(&self, pformatetc: *const FORMATETC, _pmedium: *const STGMEDIUM, _frelease: BOOL) -> windows::core::Result<()> {
            if pformatetc.is_null() {
                return Err(hresult_err(E_INVALIDARG));
            }
            // Deliberately accept and record every SetData: a regression that sends
            // Performed DropEffect = MOVE must be observable at the COM boundary.
            self.set_data_calls.lock().unwrap().push(unsafe { &*pformatetc }.cfFormat);
            Ok(())
        }

        fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
            if dwdirection != DATADIR_GET {
                return Err(hresult_err(E_INVALIDARG));
            }
            unsafe { SHCreateStdEnumFmtEtc(&[hdrop_format()]) }
        }

        fn DAdvise(&self, _pformatetc: *const FORMATETC, _advf: u32, _padvsink: windows::core::Ref<IAdviseSink>) -> windows::core::Result<u32> {
            Err(hresult_err(E_NOTIMPL))
        }

        fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
            Err(hresult_err(E_NOTIMPL))
        }

        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(hresult_err(E_NOTIMPL))
        }
    }

    fn drop_fixture() -> (PathBuf, PathBuf, PathBuf) {
        let t = fixture();
        let target_dir = t.join("target");
        std::fs::create_dir_all(&target_dir).unwrap();
        let src = t.join("payload.txt");
        std::fs::write(&src, b"x").unwrap();
        (t, src, target_dir)
    }

    fn recording_data(src: &Path) -> (IDataObject, Arc<Mutex<Vec<u16>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let bytes = encode_paths(std::slice::from_ref(&src.to_path_buf())).unwrap();
        let data: IDataObject = RecordingExternalData { bytes, set_data_calls: calls.clone() }.into();
        (data, calls)
    }

    fn mock_sink(target_dir: &Path, accept: bool) -> Arc<MockSink> {
        Arc::new(MockSink { hit: Some(DropTargetHit { folder: target_dir.to_path_buf() }), events: Mutex::new(Vec::new()), accept })
    }

    #[test]
    fn drop_target_validates_enters_leaves_and_drops_through_cf_hdrop() {
        let (t, src, target_dir) = drop_fixture();
        let sink = mock_sink(&target_dir, true);
        let target = DropTarget::new(sink.clone());
        let data = hdrop_object(std::slice::from_ref(&src)).unwrap();
        let keys = MODIFIERKEYS_FLAGS(0);
        let effect = target.enter(&data, DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0), keys, 10, 10);
        assert_eq!(effect, DROPEFFECT_MOVE, "same-volume cursor negotiation still shows Move");
        assert_eq!(target.over(10, 10, keys), effect);
        assert_eq!(target.drop_now(&data, keys, 10, 10), DROPEFFECT_NONE, "external target-owned Move must not signal source deletion");
        let events = sink.events.lock().unwrap();
        assert!(events.iter().any(|e| e == "drop:1:Move"), "events: {events:?}");
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn external_move_queues_move_returns_none_and_never_sets_performed_effect() {
        let (t, src, target_dir) = drop_fixture();
        let sink = mock_sink(&target_dir, true);
        let target = DropTarget::new(sink.clone());
        let (data, calls) = recording_data(&src);
        let keys = MODIFIERKEYS_FLAGS(0);
        let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        assert_eq!(target.enter(&data, allowed, keys, 10, 10), DROPEFFECT_MOVE);
        assert_eq!(target.over(10, 10, keys), DROPEFFECT_MOVE);
        assert_eq!(target.drop_now(&data, keys, 10, 10), DROPEFFECT_NONE);
        assert!(sink.events.lock().unwrap().iter().any(|e| e == "drop:1:Move"));
        assert!(calls.lock().unwrap().is_empty(), "no Performed DropEffect notification may be sent before completion");
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn external_shift_move_still_queues_move_and_returns_none() {
        let (t, src, target_dir) = drop_fixture();
        let sink = mock_sink(&target_dir, true);
        let target = DropTarget::new(sink.clone());
        let (data, calls) = recording_data(&src);
        let keys = MODIFIERKEYS_FLAGS(MK_SHIFT_BIT);
        let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        assert_eq!(target.enter(&data, allowed, keys, 10, 10), DROPEFFECT_MOVE);
        assert_eq!(target.drop_now(&data, keys, 10, 10), DROPEFFECT_NONE);
        assert!(sink.events.lock().unwrap().iter().any(|e| e == "drop:1:Move"));
        assert!(calls.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn external_ctrl_forces_copy_and_returns_copy() {
        let (t, src, target_dir) = drop_fixture();
        let sink = mock_sink(&target_dir, true);
        let target = DropTarget::new(sink.clone());
        let (data, calls) = recording_data(&src);
        let keys = MODIFIERKEYS_FLAGS(MK_CONTROL_BIT);
        let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        assert_eq!(target.enter(&data, allowed, keys, 10, 10), DROPEFFECT_COPY);
        assert_eq!(target.drop_now(&data, keys, 10, 10), DROPEFFECT_COPY);
        assert!(sink.events.lock().unwrap().iter().any(|e| e == "drop:1:Copy"));
        assert!(calls.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn internal_move_reports_move_because_our_source_never_deletes_from_the_effect() {
        let (t, src, target_dir) = drop_fixture();
        let sink = mock_sink(&target_dir, true);
        let target = DropTarget::new(sink.clone());
        let data = hdrop_object(std::slice::from_ref(&src)).unwrap();
        let keys = MODIFIERKEYS_FLAGS(0);
        let _guard = InternalDragGuard::enter();
        let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        assert_eq!(target.enter(&data, allowed, keys, 10, 10), DROPEFFECT_MOVE);
        assert_eq!(target.drop_now(&data, keys, 10, 10), DROPEFFECT_MOVE);
        assert!(sink.events.lock().unwrap().iter().any(|e| e == "drop:1:Move"));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn rejected_or_invalid_external_drops_return_none_without_dispatch() {
        let (t, src, target_dir) = drop_fixture();
        let rejecting = mock_sink(&target_dir, false);
        let target = DropTarget::new(rejecting.clone());
        let (data, calls) = recording_data(&src);
        let keys = MODIFIERKEYS_FLAGS(0);
        let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        assert_eq!(target.enter(&data, allowed, keys, 10, 10), DROPEFFECT_MOVE);
        assert_eq!(target.drop_now(&data, keys, 10, 10), DROPEFFECT_NONE);
        assert!(rejecting.events.lock().unwrap().iter().any(|e| e.starts_with("drop:")));
        assert!(calls.lock().unwrap().is_empty());

        let unsupported = mock_sink(&target_dir, true);
        let target = DropTarget::new(unsupported.clone());
        assert_eq!(target.enter(&data, DROPEFFECT(0), keys, 10, 10), DROPEFFECT_NONE);
        assert_eq!(target.drop_now(&data, keys, 10, 10), DROPEFFECT_NONE);
        assert!(!unsupported.events.lock().unwrap().iter().any(|e| e.starts_with("drop:")));

        let folder = t.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let self_sink = mock_sink(&folder, true);
        let target = DropTarget::new(self_sink.clone());
        let self_bytes = encode_paths(std::slice::from_ref(&folder)).unwrap();
        let self_calls = Arc::new(Mutex::new(Vec::new()));
        let self_data: IDataObject = RecordingExternalData { bytes: self_bytes, set_data_calls: self_calls.clone() }.into();
        assert_eq!(target.enter(&self_data, allowed, keys, 10, 10), DROPEFFECT_NONE);
        assert_eq!(target.drop_now(&self_data, keys, 10, 10), DROPEFFECT_NONE);
        assert!(!self_sink.events.lock().unwrap().iter().any(|e| e.starts_with("drop:")));
        assert!(self_calls.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&t);
    }
}

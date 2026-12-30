//! Minimal standalone window host: one Files window, workers, clipboard, UIA and file operations.

use crate::files_view::Outcome;
use crate::files_window::{FilesEvent as E, FilesWindow, PointerButton};
use crate::jobs::{Link, Msg};
use crate::settings_ui::SettingsAction;
use crate::state::State;
use crate::transfer::ConflictAnswer;
use crate::transfer_ui::TransferKind;
use smooth_compose::gfx::Gfx;
use smooth_core::config::{AppConfig, TransferVerify};
use smooth_core::i18n::tr;
use smooth_platform::{clipboard, dnd, fastcopy, fileops, shell_menu, startup, util};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::core::*;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, VK_CONTROL, VK_LBUTTON, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::history::{Direction, HistoryRecord, HistoryStore};

#[derive(Default)]
struct DropLayout {
    hwnd: isize,
    zones: Vec<crate::files_view::DropZone>,
}

impl DropLayout {
    fn hit(&self, screen_x: i32, screen_y: i32) -> Option<PathBuf> {
        if self.hwnd == 0 || self.zones.is_empty() {
            return None;
        }
        let hwnd = util::hwnd(self.hwnd);
        let mut point = POINT { x: screen_x, y: screen_y };
        if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
            return None;
        }
        let dpi = (unsafe { GetDpiForWindow(hwnd) }.max(96)) as f32 / 96.0;
        let x = point.x as f32 / dpi;
        let y = point.y as f32 / dpi;
        self.zones.iter().find(|zone| zone.contains(x, y)).map(|zone| zone.folder.clone())
    }
}

struct HostDropSink {
    layout: Arc<Mutex<DropLayout>>,
    link: Mutex<Link>,
}

impl HostDropSink {
    fn send(&self, msg: Msg) -> bool {
        self.link.lock().map(|link| link.try_send(msg)).unwrap_or(false)
    }
}

impl dnd::DropSink for HostDropSink {
    fn hit_test(&self, screen_x: i32, screen_y: i32) -> Option<dnd::DropTargetHit> {
        let folder = self.layout.lock().ok()?.hit(screen_x, screen_y)?;
        Some(dnd::DropTargetHit { folder })
    }

    fn highlight(&self, hit: Option<&dnd::DropTargetHit>) {
        let _ = self.send(Msg::DndHover(hit.map(|h| h.folder.clone())));
    }

    fn dropped(&self, hit: &dnd::DropTargetHit, paths: Vec<PathBuf>, mode: dnd::DropMode) -> bool {
        self.send(Msg::DndDrop { destination: hit.folder.clone(), sources: paths, mode: mode.transfer() })
    }
}

struct PendingHistory {
    id: u64,
    entry_id: u64,
    direction: Direction,
}

pub struct Host {
    gfx: Rc<Gfx>,
    st: State,
    config: AppConfig,
    link: Link,
    files: Option<FilesWindow>,
    files_cut: Option<(u32, Vec<PathBuf>)>,
    files_paste_seq: Option<(u64, u32)>,
    files_op_seq: u64,
    files_op_window: u64,
    transfer_id: u64,
    #[allow(dead_code)]
    transfer_progress: Option<fastcopy::TransferProgress>,
    #[allow(dead_code)]
    transfer_conflicts: Vec<fastcopy::Conflict>,
    #[allow(dead_code)]
    transfer_receipt: Option<fastcopy::TransferReceipt>,
    #[allow(dead_code)]
    transfer_error: Option<String>,
    #[allow(dead_code)]
    transfer_control: Option<Arc<fastcopy::TransferControl>>,
    transfer_pending: Option<Sender<ConflictAnswer>>,
    transfer_timer: bool,
    history: HistoryStore,
    history_window: u64,
    history_seq: u64,
    history_pending: Option<PendingHistory>,
    files_hidden: bool,
    clock: Instant,
    quitting: bool,
    background: bool,
    daemon_hwnd: isize,
    daemon_hook: Option<HHOOK>,
    drop_layout: Arc<Mutex<DropLayout>>,
    drop_registration: Option<dnd::DropRegistration>,
    drag_origin: Option<(i32, i32, Vec<PathBuf>)>,
    search_cancel: Option<(u64, Arc<std::sync::atomic::AtomicBool>)>,
    quicklook_cancel: Option<(u64, Arc<std::sync::atomic::AtomicBool>)>,
    ole: Option<dnd::OleGuard>,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.cancel_deep_search();
        self.cancel_quicklook();
        let _ = self.drop_registration.take();
    }
}

const TRANSFER_TIMER_ID: usize = 0x5346;
const TRANSFER_TIMER_MS: u32 = 100;

fn cursor_outside_client(hwnd: HWND) -> bool {
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return false;
    }
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return false;
    }
    let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
    pt.x < rc.left || pt.y < rc.top || pt.x >= rc.right || pt.y >= rc.bottom
}

pub fn run_mode(explicit_folder: Option<PathBuf>, fallback_home: PathBuf, background: bool) -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let config = crate::storage::load_config();
    let bookmarks = crate::storage::load_bookmarks();
    let (workspace, session_modified) = crate::storage::resolve_startup_workspace_for_mode(&config.startup, explicit_folder, &fallback_home);
    let initial_folder = workspace.pane(0).map(|p| p.active_path().to_path_buf()).unwrap_or_else(|| workspace.active_path().to_path_buf());
    let ole = dnd::ole_initialize().ok();
    let host_hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("Smooth Files host"), WS_POPUP, 0, 0, 0, 0, None, None, None, None)? };
    let (tx, rx) = channel();
    let link = Link::new(host_hwnd.0 as isize, tx);
    let gfx: Rc<Gfx> = Gfx::new()?;
    gfx.shared.set_locale(smooth_core::i18n::tag(), smooth_core::i18n::zero());
    gfx.shared.set_family("Segoe UI Variable Display");
    let st = State::with_config(config.clone());
    let mut host = Host {
        gfx,
        st,
        config,
        link: link.clone(),
        files: None,
        files_cut: None,
        files_paste_seq: None,
        files_op_seq: 0,
        files_op_window: 0,
        transfer_id: 0,
        transfer_progress: None,
        transfer_conflicts: Vec::new(),
        transfer_receipt: None,
        transfer_error: None,
        transfer_control: None,
        transfer_pending: None,
        transfer_timer: false,
        history: HistoryStore::new(),
        history_window: 0,
        history_seq: 0,
        history_pending: None,
        files_hidden: false,
        clock: Instant::now(),
        quitting: false,
        background,
        daemon_hwnd: 0,
        daemon_hook: None,
        drop_layout: Arc::new(Mutex::new(DropLayout::default())),
        drop_registration: None,
        drag_origin: None,
        search_cancel: None,
        quicklook_cancel: None,
        ole,
    };
    if background {
        let daemon = crate::background::create_daemon()?;
        let hook = crate::background::install_hook(daemon)?;
        host.daemon_hwnd = daemon.0 as isize;
        host.daemon_hook = Some(hook);
        if let Err(e) = host.open_hidden(initial_folder, workspace, bookmarks, session_modified) {
            crate::background::uninstall_hook(hook);
            let _ = unsafe { DestroyWindow(daemon) };
            let _ = unsafe { DestroyWindow(host_hwnd) };
            host.gfx.trim();
            util::give_back();
            return Err(e);
        }
    } else {
        host.open(initial_folder, workspace, bookmarks, session_modified)?;
    }
    host.pump(rx)?;
    host.persist_session_now();
    let _ = host.drop_registration.take();
    if let Some(mut w) = host.files.take() {
        w.close();
    }
    if let Some(hook) = host.daemon_hook.take() {
        crate::background::uninstall_hook(hook);
    }
    if host.daemon_hwnd != 0 {
        let _ = unsafe { DestroyWindow(HWND(host.daemon_hwnd as *mut _)) };
    }
    let _ = unsafe { DestroyWindow(host_hwnd) };
    host.ole = None;
    host.gfx.trim();
    util::give_back();
    Ok(())
}

impl Host {
    fn open(&mut self, folder: PathBuf, workspace: smooth_core::workspace::Workspace, bookmarks: smooth_core::bookmarks::BookmarkList, session_modified: bool) -> Result<()> {
        let mut w = crate::files_window::open(folder, None, self.gfx.clone(), &self.st, self.link.clone())?;
        self.apply_restored_state(&mut w, workspace, bookmarks, session_modified);
        self.files = Some(w);
        self.history = HistoryStore::new();
        self.history_window = 0;
        self.history_pending = None;
        self.register_drop_target();
        Ok(())
    }

    fn open_hidden(&mut self, folder: PathBuf, workspace: smooth_core::workspace::Workspace, bookmarks: smooth_core::bookmarks::BookmarkList, session_modified: bool) -> Result<()> {
        let mut w = crate::files_window::open_hidden(folder, self.gfx.clone(), &self.st, self.link.clone())?;
        self.apply_restored_state(&mut w, workspace, bookmarks, session_modified);
        self.files = Some(w);
        self.history = HistoryStore::new();
        self.history_window = 0;
        self.history_pending = None;
        self.register_drop_target();
        Ok(())
    }

    fn apply_restored_state(&self, w: &mut FilesWindow, workspace: smooth_core::workspace::Workspace, bookmarks: smooth_core::bookmarks::BookmarkList, session_modified: bool) {
        w.view_mut().set_show_hidden(self.config.show_hidden);
        w.view_mut().restore_session(workspace, bookmarks);
        if w.view().is_split() {
            let split = w.view().split_path().to_path_buf();
            w.refresh_after_history(Some(&[split]));
        }
        let _ = w.repaint(&self.st);
        if session_modified {
            let _ = crate::storage::save_session(w.view().workspace());
        }
    }

    fn cancel_deep_search(&mut self) {
        if let Some((_, cancel)) = self.search_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn start_deep_search(&mut self, id: u64, root: PathBuf, query: String, show_hidden: bool) {
        self.cancel_deep_search();
        let Some(window) = self.files.as_ref().map(|w| w.session()) else { return };
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.search_cancel = Some((id, cancel.clone()));
        let opts = smooth_platform::search::SearchOptions::new(root, query, show_hidden);
        crate::jobs::files_search(&self.link, window, id, opts, cancel);
    }

    fn persist_dirty(&mut self) {
        let Some(w) = self.files.as_mut() else { return };
        if w.view_mut().take_bookmarks_dirty() {
            let _ = crate::storage::save_bookmarks(w.view().bookmarks());
        }
        if w.view_mut().take_session_dirty() {
            let _ = crate::storage::save_session(w.view().workspace());
        }
    }

    fn persist_session_now(&mut self) {
        let Some(w) = self.files.as_mut() else { return };
        if w.view_mut().take_bookmarks_dirty() {
            let _ = crate::storage::save_bookmarks(w.view().bookmarks());
        }
        let _ = w.view_mut().take_session_dirty();
        let _ = crate::storage::save_session(w.view().workspace());
    }

    fn register_drop_target(&mut self) {
        self.drop_registration = None;
        let Some(w) = self.files.as_ref() else { return };
        if self.ole.is_none() || w.hwnd() == 0 {
            return;
        }
        let sink = Arc::new(HostDropSink { layout: self.drop_layout.clone(), link: Mutex::new(self.link.clone()) });
        if let Ok(registration) = dnd::register_drop_target(util::hwnd(w.hwnd()), sink) {
            self.drop_registration = Some(registration);
        }
    }

    fn sync_drop_layout(&mut self) {
        let Some(w) = self.files.as_ref() else { return };
        if w.hwnd() == 0 {
            return;
        }
        let (lw, lh) = w.logical_size();
        let zones = w.view().drop_zones(lw, lh);
        if let Ok(mut layout) = self.drop_layout.lock() {
            layout.hwnd = w.hwnd();
            layout.zones = zones;
        }
    }

    fn dnd_drop(&mut self, destination: PathBuf, sources: Vec<PathBuf>, mode: fastcopy::TransferMode) {
        if let Some(w) = self.files.as_mut() {
            if w.view_mut().set_drop_highlight(None) {
                let _ = w.repaint(&self.st);
            }
        }
        let drop_mode = match mode {
            fastcopy::TransferMode::Copy => dnd::DropMode::Copy,
            fastcopy::TransferMode::Move => dnd::DropMode::Move,
        };
        if let Err(reject) = dnd::validate_drop(&sources, &destination, drop_mode) {
            let key = match reject {
                dnd::DropReject::IntoSelf => "Cannot move a folder into itself",
                dnd::DropReject::SameParentMove => "Cannot move an item to its current folder",
                dnd::DropReject::MissingSource | dnd::DropReject::MissingTarget | dnd::DropReject::InvalidPath => "Destination is not available",
            };
            if let Some(w) = self.files.as_mut() {
                let now = self.clock.elapsed().as_millis() as u64;
                w.view_mut().show_toast(smooth_core::i18n::tr(key).to_string(), now);
            }
            return;
        }
        let _ = self.files_transfer_submit(mode, sources, destination);
    }

    fn background_hotkey(&mut self) {
        if let Some(w) = self.files.as_mut() {
            w.present();
        }
        self.files_hidden = false;
        self.sync_transfer_timer();
        let now = self.now_ms();
        let changed = self.files.as_mut().is_some_and(|w| w.view_mut().transfer_tick(now));
        if changed {
            if let Some(w) = self.files.as_mut() {
                let _ = w.repaint(&self.st);
            }
        }
    }

    fn now_ms(&self) -> u64 {
        self.clock.elapsed().as_millis() as u64
    }

    fn sync_transfer_timer(&mut self) {
        let want = !self.files_hidden && self.files.as_ref().is_some_and(|w| w.view().transfer_timer_needed());
        if want == self.transfer_timer {
            return;
        }
        if let Some(w) = self.files.as_ref() {
            let hwnd = util::hwnd(w.hwnd());
            unsafe {
                if want {
                    let _ = SetTimer(Some(hwnd), TRANSFER_TIMER_ID, TRANSFER_TIMER_MS, None);
                } else {
                    let _ = KillTimer(Some(hwnd), TRANSFER_TIMER_ID);
                }
            }
        }
        self.transfer_timer = want;
    }

    fn stop_transfer_timer(&mut self) {
        if self.transfer_timer {
            if let Some(w) = self.files.as_ref() {
                let hwnd = util::hwnd(w.hwnd());
                unsafe {
                    let _ = KillTimer(Some(hwnd), TRANSFER_TIMER_ID);
                }
            }
            self.transfer_timer = false;
        }
    }

    fn cancel_pending_conflict(&mut self) {
        if let Some(reply) = self.transfer_pending.take() {
            let _ = reply.send(ConflictAnswer { choice: fastcopy::ConflictChoice::Skip, apply_to_all: false, cancel: true });
        }
        if let Some(control) = &self.transfer_control {
            control.cancel();
        }
        if let Some(w) = self.files.as_mut() {
            w.view_mut().transfer_close_conflict();
        }
    }

    fn pump(&mut self, rx: Receiver<Msg>) -> Result<()> {
        // Touch the message queue before workers post their first wake-up.
        let mut msg = MSG::default();
        let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
        loop {
            self.drain(rx.try_iter())?;
            while !self.quitting {
                let Some((h, e)) = crate::files_window::next_event() else { break };
                self.on_event(h, e);
            }
            self.sync_drop_layout();
            if self.quitting {
                break;
            }
            let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if r.0 == 0 {
                break;
            }
            if r.0 == -1 {
                return Err(Error::from_thread());
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }

    fn drain(&mut self, it: impl Iterator<Item = Msg>) -> Result<()> {
        for m in it {
            match m {
                Msg::Listing { window, id, folder, result } => {
                    let Some(w) = self.files.as_mut() else { continue };
                    let h = w.logical_size().1;
                    if w.on_listing(window, id, folder, result, h) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::SplitListing { window, id, folder, result } => {
                    let Some(w) = self.files.as_mut() else { continue };
                    let h = w.logical_size().1;
                    if w.on_split_listing(window, id, folder, result, h) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::Watch { window, folder, watch } => {
                    let Some(w) = self.files.as_mut() else { continue };
                    let h = w.logical_size().1;
                    if w.on_watch(window, folder, watch, h) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::Places { window, places } => {
                    let Some(w) = self.files.as_mut() else { continue };
                    if w.on_places(window, places) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::DriveSpace { window, values } => {
                    let Some(w) = self.files.as_mut() else { continue };
                    if w.on_drive_space(window, values) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::ThumbnailBatch { window, generation, results } => {
                    let Some(w) = self.files.as_mut() else { continue };
                    if w.on_thumbnail_batch(window, generation, results) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::Op(done, history) => self.files_op_done(done, history),
                Msg::HistoryDone { id, result } => self.history_done(id, result),
                Msg::TransferStarted { id, conflicts } => self.transfer_started(id, conflicts),
                Msg::TransferProgress { id, progress } => self.transfer_progress(id, progress),
                Msg::TransferDone { id, result } => self.transfer_done(id, result),
                Msg::TransferConflict { id, conflict, src_modified, dst_modified, reply } => self.transfer_conflict(id, conflict, src_modified, dst_modified, reply),
                Msg::DndHover(folder) => {
                    if let Some(w) = self.files.as_mut() {
                        if w.view_mut().set_drop_highlight(folder) {
                            let _ = w.repaint(&self.st);
                        }
                    }
                }
                Msg::DndDrop { destination, sources, mode } => self.dnd_drop(destination, sources, mode),
                Msg::SearchBatch { window, id, batch } => {
                    let Some(w) = self.files.as_mut() else { continue };
                    if w.view_mut().on_search_batch(window, id, batch) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::SearchDone { window, id, done } => {
                    if self.search_cancel.as_ref().is_some_and(|(active_id, _)| *active_id == id) {
                        self.search_cancel = None;
                    }
                    let Some(w) = self.files.as_mut() else { continue };
                    if w.view_mut().on_search_done(window, id, done) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::ArchiveListing { window, id, archive, prefix, result } => {
                    let Some(w) = self.files.as_mut() else { continue };
                    if w.on_archive_listing(window, id, archive, prefix, result) {
                        let _ = w.repaint(&self.st);
                    }
                }
                Msg::ArchiveDone { window, action, result } => {
                    let now = self.now_ms();
                    let Some(w) = self.files.as_mut() else { continue };
                    if w.view().session() != window {
                        continue;
                    }
                    match &result {
                        Ok(path) => {
                            let toast = match action {
                                crate::jobs::ArchiveDoneKind::Compress => tr("ZIP archive created"),
                                _ => tr("Archive extracted"),
                            };
                            w.view_mut().show_toast(toast.to_string(), now);
                            if action == crate::jobs::ArchiveDoneKind::Compress {
                                let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
                                if w.view().archive_view().is_none() && w.view().folder() == parent {
                                    w.refresh_select(Some(path.clone()));
                                } else {
                                    w.refresh();
                                }
                            } else {
                                w.refresh();
                            }
                        }
                        Err(err) => {
                            let detail = err.detail();
                            let text = if detail.is_empty() { tr(err.key()).to_string() } else { format!("{}: {}", tr(err.key()), detail) };
                            w.view_mut().show_toast(text, now);
                        }
                    }
                    let _ = w.repaint(&self.st);
                }
                Msg::QuickLookReady { window, id, result } => {
                    if self.quicklook_cancel.as_ref().is_some_and(|(active_id, _)| *active_id == id) {
                        self.quicklook_cancel = None;
                    }
                    let Some(w) = self.files.as_mut() else { continue };
                    if w.view_mut().on_quicklook_ready(window, id, result) {
                        let _ = w.repaint(&self.st);
                    }
                }
            }
            if self.quitting {
                break;
            }
        }
        Ok(())
    }

    fn on_event(&mut self, h: isize, e: E) {
        if h == 0 || (self.daemon_hwnd != 0 && h == self.daemon_hwnd) {
            match e {
                E::BackgroundHotkey => self.background_hotkey(),
                E::BackgroundQuit => {
                    self.cancel_deep_search();
                    self.cancel_quicklook();
                    self.persist_session_now();
                    self.quitting = true;
                }
                _ => {}
            }
            return;
        }
        if !self.files.as_ref().is_some_and(|w| w.hwnd() == h) {
            return;
        }
        match e {
            E::Close => {
                self.cancel_deep_search();
                self.cancel_quicklook();
                if let Some(w) = self.files.as_mut() {
                    let _ = w.view_mut().close_quicklook();
                }
                self.persist_session_now();
                if self.background {
                    if self.transfer_pending.is_some() {
                        self.cancel_pending_conflict();
                    }
                    if let Some(w) = self.files.as_mut() {
                        w.hide();
                    }
                    self.files_hidden = true;
                    self.sync_transfer_timer();
                } else {
                    if self.transfer_pending.is_some() {
                        self.cancel_pending_conflict();
                    }
                    self.stop_transfer_timer();
                    if let Some(mut w) = self.files.take() {
                        w.close();
                    }
                    self.gfx.trim();
                    util::give_back();
                    self.quitting = true;
                }
            }
            E::Timer => {
                let mut repaint = false;
                if let Some(w) = self.files.as_mut() {
                    let hwnd = util::hwnd(w.hwnd());
                    if cursor_outside_client(hwnd) && w.view_mut().hover_left() {
                        repaint = true;
                    }
                }
                let now = self.now_ms();
                if self.files.as_mut().is_some_and(|w| w.view_mut().transfer_tick(now)) {
                    repaint = true;
                }
                if repaint {
                    if let Some(w) = self.files.as_mut() {
                        let _ = w.repaint(&self.st);
                    }
                }
                self.sync_transfer_timer();
            }
            E::Size(..) | E::Dpi(_) => {
                if let Some(w) = self.files.as_mut() {
                    let _ = w.repaint(&self.st);
                }
            }
            E::Appearance => {
                self.st.refresh();
                if let Some(w) = self.files.as_mut() {
                    let _ = w.resync_appearance(&self.st);
                    let _ = w.repaint(&self.st);
                }
            }
            E::Uia(act) => {
                let event_path = match &act {
                    crate::files_uia::UiaAct::Invoke(p) | crate::files_uia::UiaAct::Select(p, _) | crate::files_uia::UiaAct::Focus(p) => p.clone(),
                };
                let uia_event = crate::files_uia::event_for(&act);
                let outcome = {
                    let Some(w) = self.files.as_mut() else { return };
                    match act {
                        crate::files_uia::UiaAct::Invoke(path) => w.view_mut().uia_invoke(&path),
                        crate::files_uia::UiaAct::Select(path, mode) => w.view_mut().uia_select(&path, mode),
                        crate::files_uia::UiaAct::Focus(path) => w.view_mut().uia_focus(&path),
                    }
                };
                self.files_outcome(outcome);
                if let Some(w) = self.files.as_mut() {
                    let _ = w.repaint(&self.st);
                    if let Some(event) = uia_event {
                        w.raise_uia_event(&event_path, event);
                    }
                }
            }
            E::Active(active) => {
                if !active {
                    let changed = self.files.as_mut().is_some_and(|w| w.view_mut().focus_lost());
                    if changed {
                        if let Some(w) = self.files.as_mut() {
                            let _ = w.repaint(&self.st);
                        }
                    }
                } else {
                    self.sync_files_cut();
                }
            }
            E::Release(..) => {
                self.drag_origin = None;
            }
            E::BackgroundHotkey | E::BackgroundQuit => {}
            E::ClipboardChanged => {
                self.refresh_clipboard_capability();
                self.sync_files_cut();
            }
            E::Move(x, y) => {
                if self.drag_origin.is_some() && !crate::win::held(VK_LBUTTON) {
                    self.drag_origin = None;
                }
                if let Some((ox, oy, paths)) = self.drag_origin.as_ref() {
                    let threshold_x = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(1);
                    let threshold_y = unsafe { GetSystemMetrics(SM_CYDRAG) }.max(1);
                    if (x - *ox).abs() >= threshold_x || (y - *oy).abs() >= threshold_y {
                        let paths = paths.clone();
                        self.drag_origin = None;
                        let _ = unsafe { ReleaseCapture() };
                        match dnd::drag_files(&paths) {
                            Ok(_) => {
                                if let Some(w) = self.files.as_mut() {
                                    w.refresh();
                                }
                            }
                            Err(error) => {
                                if let Some(w) = self.files.as_mut() {
                                    let now = self.clock.elapsed().as_millis() as u64;
                                    let text = smooth_core::i18n::tr("Drop failed: {}").replace("{}", &error);
                                    w.view_mut().show_toast(text, now);
                                }
                            }
                        }
                        return;
                    }
                }
                if let Some(w) = self.files.as_mut() {
                    let s = w.scale();
                    if w.view_mut().hover_at(x as f32 / s, y as f32 / s) {
                        let _ = w.repaint(&self.st);
                    }
                }
            }
            E::Press(button, x, y) => {
                self.refresh_clipboard_capability();
                let mut pre_drag = None;
                let outcome = {
                    let Some(w) = self.files.as_mut() else { return };
                    let engine = &self.gfx.shared;
                    let (lw, lh) = w.logical_size();
                    let s = w.scale();
                    let lx = x as f32 / s;
                    let ly = y as f32 / s;
                    if button == PointerButton::Left {
                        // Capture the complete selection before press() collapses multi-selection on a
                        // selected row, so dragging any selected member moves the whole selection.
                        pre_drag = w.view().drag_candidates(lx, ly, lw, lh);
                    }
                    w.view_mut().press(
                        crate::files_view::Pointer { x: lx, y: ly, w: lw, h: lh, right: button == PointerButton::Right, ctrl: crate::win::held(VK_CONTROL), shift: crate::win::held(VK_SHIFT) },
                        engine,
                    )
                };
                self.files_outcome(outcome);
                if let Some(w) = self.files.as_mut() {
                    let _ = w.repaint(&self.st);
                }
                self.drag_origin = None;
                if button == PointerButton::Left {
                    if let Some(paths) = pre_drag {
                        self.drag_origin = Some((x, y, paths));
                    } else if let Some(w) = self.files.as_ref() {
                        let (lw, lh) = w.logical_size();
                        let s = w.scale();
                        if let Some(paths) = w.view().drag_candidates(x as f32 / s, y as f32 / s, lw, lh) {
                            self.drag_origin = Some((x, y, paths));
                        }
                    }
                }
            }
            E::DoubleClick(button, x, y) => {
                if button != PointerButton::Left {
                    return;
                }
                let outcome = {
                    let Some(w) = self.files.as_mut() else { return };
                    let (lw, lh) = w.logical_size();
                    let s = w.scale();
                    w.view_mut().double_click(x as f32 / s, y as f32 / s, lw, lh)
                };
                self.files_outcome(outcome);
                self.drag_origin = None;
                if let Some(w) = self.files.as_mut() {
                    let _ = w.repaint(&self.st);
                }
            }
            E::Wheel(delta) => {
                let outcome = {
                    let Some(w) = self.files.as_mut() else { return };
                    let (_, lh) = w.logical_size();
                    w.view_mut().wheel(delta, lh)
                };
                if outcome != Outcome::None {
                    if let Some(w) = self.files.as_mut() {
                        let _ = w.repaint(&self.st);
                    }
                }
            }
            E::Key(vk, false) => {
                self.refresh_clipboard_capability();
                let outcome = {
                    let Some(w) = self.files.as_mut() else { return };
                    let (_, lh) = w.logical_size();
                    w.view_mut().key_with_height(vk, crate::win::held(VK_CONTROL), crate::win::held(VK_SHIFT), crate::win::held(VK_MENU), lh)
                };
                self.files_outcome(outcome);
                if let Some(w) = self.files.as_mut() {
                    let _ = w.repaint(&self.st);
                }
            }
            E::Key(_, true) => {}
            E::Char(c) => {
                let Some(w) = self.files.as_mut() else { return };
                if w.view_mut().char_input(c) != Outcome::None {
                    let _ = w.repaint(&self.st);
                }
            }
        }
    }

    fn files_shell_menu(&mut self, paths: Vec<PathBuf>, folder: PathBuf, x: f32, y: f32) {
        let Some((raw_hwnd, scale)) = self.files.as_ref().map(|w| (w.hwnd(), w.scale())) else {
            return;
        };
        if raw_hwnd == 0 {
            return;
        }
        let hwnd = util::hwnd(raw_hwnd);
        let mut point = POINT { x: (x * scale).round() as i32, y: (y * scale).round() as i32 };
        if !unsafe { ClientToScreen(hwnd, &mut point) }.as_bool() {
            let _ = unsafe { GetCursorPos(&mut point) };
        }
        match shell_menu::show_shell_menu(hwnd, &paths, &folder, point.x, point.y) {
            Ok(shell_menu::ShellMenuOutcome::Invoked(_)) => {
                if let Some(w) = self.files.as_mut() {
                    w.refresh();
                }
            }
            Ok(shell_menu::ShellMenuOutcome::Cancelled) => {}
            Err(error) => {
                if let Some(w) = self.files.as_mut() {
                    let text = smooth_core::i18n::tr("Shell menu failed: {}").replace("{}", &error);
                    let now = self.clock.elapsed().as_millis() as u64;
                    w.view_mut().show_toast(text, now);
                }
            }
        }
    }

    fn files_outcome(&mut self, outcome: Outcome) {
        let clip_owner = self.files.as_ref().map(|w| w.hwnd()).filter(|&h| h != 0).unwrap_or(0);
        match outcome {
            Outcome::None | Outcome::Changed | Outcome::Deferred(_) => {}
            Outcome::Navigate(path) => {
                self.cancel_deep_search();
                self.cancel_quicklook();
                if let Some(w) = self.files.as_mut() {
                    w.show(path, None);
                }
            }
            Outcome::Refresh => {
                if let Some(w) = self.files.as_mut() {
                    w.refresh();
                }
            }
            Outcome::ArchiveLoad { id, archive, prefix } => {
                if let Some(w) = self.files.as_mut() {
                    w.start_archive(id, archive, prefix);
                }
            }
            Outcome::ArchiveExtractHere { archives } => {
                let now = self.now_ms();
                if let Some(w) = self.files.as_mut() {
                    w.view_mut().show_toast(tr("Extracting…").to_string(), now);
                    for archive in archives {
                        w.start_extract(archive, false);
                    }
                }
            }
            Outcome::ArchiveExtractToFolder { archives } => {
                let now = self.now_ms();
                if let Some(w) = self.files.as_mut() {
                    w.view_mut().show_toast(tr("Extracting to its own folder…").to_string(), now);
                    for archive in archives {
                        w.start_extract(archive, true);
                    }
                }
            }
            Outcome::CompressZip { sources, destination } => {
                let now = self.now_ms();
                if let Some(w) = self.files.as_mut() {
                    w.view_mut().show_toast(tr("Compressing to ZIP…").to_string(), now);
                    w.start_compress_zip(sources, destination);
                }
            }
            Outcome::OpenPath(path) => {
                self.cancel_quicklook();
                if smooth_core::archive::is_browseable_zip(&path) {
                    if let Some(w) = self.files.as_mut() {
                        w.open_archive(path);
                    }
                } else {
                    util::thread("files-open", move || {
                        let _ = util::open_path(&path);
                    });
                }
            }
            Outcome::Explore { path, select } => util::thread("files-explore", move || {
                let _ = util::explore(&path, select.as_deref());
            }),
            Outcome::CopyPath(path) => {
                let _ = clipboard::write(clip_owner, &clipboard::Clip::Text(path.display().to_string()));
            }
            Outcome::CopyPathText(text) => {
                let _ = clipboard::write(clip_owner, &clipboard::Clip::Text(text));
            }
            Outcome::OpenTerminal(path) => util::thread("files-terminal", move || {
                let _ = util::open_terminal(&path);
            }),
            Outcome::ShellMenu { paths, folder, x, y } => self.files_shell_menu(paths, folder, x, y),
            Outcome::CopyFiles(paths) => {
                if clipboard::write_files(clip_owner, &paths, smooth_core::files::DropEffect::Copy).is_some() {
                    self.files_cut = None;
                    if let Some(w) = self.files.as_mut() {
                        w.view_mut().set_cut_paths(Vec::new());
                        w.view_mut().set_op_error(None);
                    }
                } else if let Some(w) = self.files.as_mut() {
                    w.view_mut().set_op_error(Some("Could not copy the selection to the clipboard".into()));
                }
            }
            Outcome::CutFiles(paths) => {
                if let Some(seq) = clipboard::write_files(clip_owner, &paths, smooth_core::files::DropEffect::Move) {
                    self.files_cut = Some((seq, paths.clone()));
                    if let Some(w) = self.files.as_mut() {
                        w.view_mut().set_cut_paths(paths);
                        w.view_mut().set_op_error(None);
                    }
                } else if let Some(w) = self.files.as_mut() {
                    w.view_mut().set_cut_paths(Vec::new());
                    w.view_mut().set_op_error(Some("Could not cut the selection to the clipboard".into()));
                }
            }
            Outcome::Paste { destination } => {
                let Some(clip) = clipboard::read_files(clip_owner) else {
                    if let Some(w) = self.files.as_mut() {
                        w.view_mut().set_op_error(Some("The clipboard does not contain files".into()));
                    }
                    return;
                };
                match clip.effect {
                    smooth_core::files::DropEffect::Copy => {
                        let _ = self.files_transfer_submit(fastcopy::TransferMode::Copy, clip.paths, destination);
                    }
                    smooth_core::files::DropEffect::Move => {
                        let mut sources = clip.paths;
                        sources.retain(|p| p.parent() != Some(destination.as_path()));
                        if sources.is_empty() {
                            if let Some(w) = self.files.as_mut() {
                                w.view_mut().set_op_error(None);
                            }
                        } else {
                            let seq = clip.sequence;
                            if let Some(op_id) = self.files_transfer_submit(fastcopy::TransferMode::Move, sources, destination) {
                                self.files_paste_seq = Some((op_id, seq));
                            }
                        }
                    }
                }
            }
            Outcome::Rename { source, name } => {
                let _ = self.files_submit(fileops::FileOp::Rename { source, name });
            }
            Outcome::NewFolder { folder, base } => {
                let _ = self.files_submit(fileops::FileOp::NewFolder { folder, base });
            }
            Outcome::Delete { paths, permanent } => {
                let _ = self.files_submit(fileops::FileOp::Delete { paths, permanent });
            }
            Outcome::ConflictsResolve(decision) => {
                if let Some(reply) = self.transfer_pending.take() {
                    let _ = reply.send(ConflictAnswer { choice: decision.choice, apply_to_all: decision.apply_to_all, cancel: decision.cancel });
                }
                if decision.cancel {
                    if let Some(control) = &self.transfer_control {
                        control.cancel();
                    }
                }
                if let Some(w) = self.files.as_mut() {
                    w.view_mut().transfer_close_conflict();
                }
            }
            Outcome::TransferPause => {
                if let Some(control) = &self.transfer_control {
                    control.pause();
                }
            }
            Outcome::TransferResume => {
                if let Some(control) = &self.transfer_control {
                    control.resume();
                }
            }
            Outcome::TransferCancel => {
                if let Some(control) = &self.transfer_control {
                    control.cancel();
                }
            }
            Outcome::TransferDismiss => {
                self.sync_transfer_timer();
            }
            Outcome::Undo => self.history_step(Direction::Undo),
            Outcome::Redo => self.history_step(Direction::Redo),
            Outcome::OpenSettings => {
                // Read-only query of live HKCU Run state when opening Settings.
                let mut cfg = self.config.clone();
                cfg.win_e_background = startup::is_enabled();
                if let Some(w) = self.files.as_mut() {
                    w.view_mut().open_settings(cfg);
                }
            }
            Outcome::ToggleHiddenFiles => {
                let next = !self.config.show_hidden;
                self.config.show_hidden = next;
                let restart = if let Some(w) = self.files.as_mut() {
                    w.view_mut().set_show_hidden(next);
                    w.view_mut().deep_search_restart_if_active()
                } else {
                    None
                };
                if let Some(Outcome::StartDeepSearch { id, root, query, show_hidden }) = restart {
                    self.start_deep_search(id, root, query, show_hidden);
                }
                let _ = crate::storage::save_config(&self.config);
            }
            Outcome::SettingsChanged(action) => self.apply_settings_action(action),
            Outcome::StartDeepSearch { id, root, query, show_hidden } => self.start_deep_search(id, root, query, show_hidden),
            Outcome::CancelDeepSearch => self.cancel_deep_search(),
            Outcome::RevealInFolder { folder, item } => {
                self.cancel_deep_search();
                if let Some(w) = self.files.as_mut() {
                    w.show(folder, Some(item));
                }
            }
            Outcome::OpenFolderNewTab { folder, select } => {
                self.cancel_deep_search();
                self.cancel_quicklook();
                if let Some(w) = self.files.as_mut() {
                    w.show(folder, select);
                }
            }
            Outcome::QuickLookLoad { id, path, is_folder } => self.start_quicklook(id, path, is_folder),
            Outcome::QuickLookClose => self.cancel_quicklook(),
        }
        self.persist_dirty();
    }

    fn cancel_quicklook(&mut self) {
        if let Some((_, cancel)) = self.quicklook_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    fn start_quicklook(&mut self, id: u64, path: PathBuf, is_folder: bool) {
        self.cancel_quicklook();
        let Some(session) = self.files.as_ref().map(|w| w.session()) else {
            return;
        };
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.quicklook_cancel = Some((id, cancel.clone()));
        crate::jobs::files_quicklook(&self.link, session, id, path, is_folder, smooth_core::quicklook::MAX_IMAGE_DIM, cancel);
    }

    fn apply_settings_action(&mut self, action: SettingsAction) {
        match action {
            SettingsAction::SetTheme(theme) => {
                self.config.theme = theme;
                self.st.apply_config(self.config.clone());
                if let Some(w) = self.files.as_mut() {
                    let _ = w.resync_appearance(&self.st);
                }
                let _ = crate::storage::save_config(&self.config);
            }
            SettingsAction::SetGlass(glass) => {
                self.config.glass = glass;
                self.st.apply_config(self.config.clone());
                if let Some(w) = self.files.as_mut() {
                    let _ = w.resync_appearance(&self.st);
                }
                let _ = crate::storage::save_config(&self.config);
            }
            SettingsAction::SetStartup(mode) => {
                self.config.startup = mode;
                let _ = crate::storage::save_config(&self.config);
            }
            SettingsAction::SetShowHidden(show) => {
                self.config.show_hidden = show;
                let restart = if let Some(w) = self.files.as_mut() {
                    w.view_mut().set_show_hidden(show);
                    w.view_mut().deep_search_restart_if_active()
                } else {
                    None
                };
                if let Some(Outcome::StartDeepSearch { id, root, query, show_hidden }) = restart {
                    self.start_deep_search(id, root, query, show_hidden);
                }
                let _ = crate::storage::save_config(&self.config);
            }
            SettingsAction::SetTransferVerify(verify) => {
                self.config.transfer_verify = verify;
                let _ = crate::storage::save_config(&self.config);
            }
            SettingsAction::SetTransferConcurrency(concurrency) => {
                self.config.transfer_concurrency = concurrency;
                let _ = crate::storage::save_config(&self.config);
            }
            SettingsAction::SetWinEBackground(enabled) => {
                let applied = std::env::current_exe().ok().is_some_and(|exe| startup::set_enabled(enabled, &exe).is_ok());
                if applied {
                    self.config.win_e_background = enabled;
                    let _ = crate::storage::save_config(&self.config);
                } else {
                    let actual = startup::is_enabled();
                    self.config.win_e_background = actual;
                    if let Some(w) = self.files.as_mut() {
                        w.view_mut().sync_settings_win_e(actual);
                    }
                    self.show_notice(smooth_core::i18n::tr("That did not work").to_string());
                }
            }
            SettingsAction::None | SettingsAction::Consumed | SettingsAction::Changed | SettingsAction::Close => {}
        }
    }

    fn refresh_clipboard_capability(&mut self) {
        let has = clipboard::has_files();
        let Some(w) = self.files.as_mut() else { return };
        if w.view_mut().set_clipboard_has_files(has) {
            let _ = w.repaint(&self.st);
        }
    }

    fn sync_files_cut(&mut self) {
        self.refresh_clipboard_capability();
        let Some((seq, _)) = self.files_cut else { return };
        if clipboard::sequence() == seq {
            return;
        }
        self.files_cut = None;
        if let Some(w) = self.files.as_mut() {
            if w.view_mut().set_cut_paths(Vec::new()) {
                let _ = w.repaint(&self.st);
            }
        }
    }

    fn files_submit(&mut self, op: fileops::FileOp) -> Option<u64> {
        let (session, busy) = self.files.as_ref().map(|w| (w.session(), w.busy()))?;
        if busy {
            if let Some(w) = self.files.as_mut() {
                w.view_mut().set_op_error(Some("Another file operation is still running".into()));
                let _ = w.repaint(&self.st);
            }
            return None;
        }
        let id = self.files_op_seq.wrapping_add(1).max(1);
        self.files_op_seq = id;
        self.files_op_window = session;
        if let Some(w) = self.files.as_mut() {
            w.set_busy(true);
            w.view_mut().set_op_error(None);
        }
        if let Err(err) = crate::jobs::files_op(&self.link, id, op) {
            if let Some(w) = self.files.as_mut() {
                w.set_busy(false);
                w.view_mut().set_op_error(Some(err));
                let _ = w.repaint(&self.st);
            }
            return None;
        }
        Some(id)
    }

    fn files_transfer_submit(&mut self, mode: fastcopy::TransferMode, sources: Vec<PathBuf>, destination: PathBuf) -> Option<u64> {
        let (session, busy) = self.files.as_ref().map(|w| (w.session(), w.busy()))?;
        if busy {
            if let Some(w) = self.files.as_mut() {
                w.view_mut().set_op_error(Some("Another file operation is still running".into()));
                let _ = w.repaint(&self.st);
            }
            return None;
        }
        let id = self.files_op_seq.wrapping_add(1).max(1);
        self.files_op_seq = id;
        self.files_op_window = session;
        let control = Arc::new(fastcopy::TransferControl::new());
        self.transfer_id = id;
        self.transfer_control = Some(control.clone());
        self.transfer_pending = None;
        self.transfer_progress = None;
        self.transfer_conflicts = Vec::new();
        self.transfer_receipt = None;
        self.transfer_error = None;
        let kind = match &mode {
            fastcopy::TransferMode::Copy => TransferKind::Copy,
            fastcopy::TransferMode::Move => TransferKind::Move,
        };
        let from_label = sources.first().and_then(|p| p.parent()).and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "—".into());
        let to_label = destination.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| destination.display().to_string());
        let now = self.now_ms();
        if let Some(w) = self.files.as_mut() {
            w.set_busy(true);
            w.view_mut().set_op_error(None);
            w.view_mut().transfer_begin(kind, from_label, to_label, now);
        }
        let request = crate::transfer::TransferRequest { mode, sources, destination };
        let prefs = crate::transfer::TransferPrefs {
            verify: match self.config.transfer_verify {
                TransferVerify::Off => fastcopy::VerifyMode::Off,
                TransferVerify::Quick => fastcopy::VerifyMode::Quick,
            },
            threads: self.config.transfer_concurrency.threads(),
        };
        if let Err(err) = crate::jobs::files_transfer_with_prefs(&self.link, id, request, prefs, control) {
            self.transfer_control = None;
            self.transfer_progress = None;
            self.transfer_conflicts.clear();
            self.transfer_error = Some(err.clone());
            if let Some(w) = self.files.as_mut() {
                w.set_busy(false);
                w.view_mut().transfer_clear();
                w.view_mut().set_op_error(Some(err));
                let _ = w.repaint(&self.st);
            }
            self.sync_transfer_timer();
            return None;
        }
        if let Some(w) = self.files.as_mut() {
            let _ = w.repaint(&self.st);
        }
        self.sync_transfer_timer();
        Some(id)
    }

    fn transfer_started(&mut self, id: u64, conflicts: Vec<fastcopy::Conflict>) {
        if id != self.transfer_id {
            return;
        }
        self.transfer_conflicts = conflicts;
    }

    fn transfer_progress(&mut self, id: u64, progress: fastcopy::TransferProgress) {
        if id != self.transfer_id {
            return;
        }
        let now = self.now_ms();
        if let Some(w) = self.files.as_mut() {
            if w.busy() && w.session() == self.files_op_window {
                w.view_mut().transfer_progress(&progress, now);
                let _ = w.repaint(&self.st);
            }
        }
        self.transfer_progress = Some(progress);
        self.sync_transfer_timer();
    }

    fn transfer_conflict(&mut self, id: u64, conflict: fastcopy::Conflict, src_modified: Option<i64>, dst_modified: Option<i64>, reply: Sender<ConflictAnswer>) {
        let valid = id == self.transfer_id && self.files.as_ref().is_some_and(|w| w.busy() && w.session() == self.files_op_window);
        if !valid {
            let _ = reply.send(ConflictAnswer { choice: fastcopy::ConflictChoice::Skip, apply_to_all: false, cancel: true });
            return;
        }
        if let Some(old) = self.transfer_pending.take() {
            let _ = old.send(ConflictAnswer { choice: fastcopy::ConflictChoice::Skip, apply_to_all: false, cancel: true });
        }
        self.transfer_pending = Some(reply);
        let now = self.now_ms();
        if let Some(w) = self.files.as_mut() {
            w.view_mut().transfer_open_conflict(conflict, src_modified, dst_modified, now);
            let _ = w.repaint(&self.st);
        }
        self.sync_transfer_timer();
    }

    fn transfer_done(&mut self, id: u64, result: std::result::Result<(fastcopy::TransferReceipt, Option<HistoryRecord>), String>) {
        if id != self.transfer_id {
            return;
        }
        self.transfer_pending = None;
        let now = self.now_ms();
        let Some(session) = self.files.as_ref().map(|w| w.session()) else { return };
        let valid = self.files.as_ref().is_some_and(|w| w.busy() && id == self.files_op_seq && w.session() == self.files_op_window);
        if !valid {
            if let Some(w) = self.files.as_mut() {
                w.view_mut().transfer_clear();
                let _ = w.repaint(&self.st);
            }
            return;
        }
        if self.history_window != session {
            self.history = HistoryStore::new();
            self.history_window = session;
            self.history_pending = None;
        }
        let (receipt_result, history) = match result {
            Ok((receipt, history)) => (Ok(receipt), history),
            Err(err) => (Err(err), None),
        };
        let successful = receipt_result.is_ok();
        if let Some(record) = history {
            self.history.record(record);
        } else if successful {
            self.history.invalidate_redo();
        }
        let Some(w) = self.files.as_mut() else { return };
        w.set_busy(false);
        w.view_mut().transfer_close_conflict();
        match receipt_result {
            Ok(receipt) => {
                let fully_moved = !receipt.cancelled && receipt.skipped.is_empty();
                w.view_mut().transfer_finish_ok(&receipt, now);
                self.transfer_receipt = Some(receipt);
                self.transfer_error = None;
                self.transfer_control = None;
                w.view_mut().set_op_error(None);
                if self.files_paste_seq.is_some_and(|(op, _)| op == id) {
                    if let Some((_, seq)) = self.files_paste_seq.take() {
                        if fully_moved {
                            let owner = w.hwnd();
                            clipboard::clear_if_sequence(owner, seq);
                            if self.files_cut.as_ref().is_some_and(|(s, _)| *s == seq) {
                                self.files_cut = None;
                                w.view_mut().set_cut_paths(Vec::new());
                            }
                        }
                    }
                }
                w.refresh();
            }
            Err(err) => {
                w.view_mut().transfer_finish_err(&err, now);
                let cancelled = err.eq_ignore_ascii_case("cancelled") || err.eq_ignore_ascii_case("canceled");
                self.transfer_error = Some(err.clone());
                self.transfer_control = None;
                self.files_paste_seq = None;
                if cancelled {
                    w.view_mut().set_op_error(None);
                } else {
                    w.view_mut().set_op_error(Some(err));
                }
                w.refresh();
            }
        }
        let _ = w.repaint(&self.st);
        self.sync_transfer_timer();
    }

    fn show_notice(&mut self, text: String) {
        let now = self.now_ms();
        if let Some(w) = self.files.as_mut() {
            w.view_mut().show_toast(text, now);
            let _ = w.repaint(&self.st);
        }
        self.sync_transfer_timer();
    }

    fn history_step(&mut self, direction: Direction) {
        let Some((session, busy)) = self.files.as_ref().map(|w| (w.session(), w.busy())) else { return };
        if busy {
            self.show_notice(smooth_core::i18n::tr("Another file operation is still running").to_string());
            return;
        }
        if self.history_window != session {
            self.history = HistoryStore::new();
            self.history_window = session;
            self.history_pending = None;
        }
        let available = match direction {
            Direction::Undo => self.history.can_undo(),
            Direction::Redo => self.history.can_redo(),
        };
        let candidate = if available {
            match direction {
                Direction::Undo => self.history.peek_undo(),
                Direction::Redo => self.history.peek_redo(),
            }
        } else {
            None
        };
        let Some((entry_id, _label, record)) = candidate else {
            let text = match direction {
                Direction::Undo => smooth_core::i18n::tr("Nothing to undo"),
                Direction::Redo => smooth_core::i18n::tr("Nothing to redo"),
            };
            self.show_notice(text.to_string());
            return;
        };
        let id = self.files_op_seq.wrapping_add(1).max(1);
        self.files_op_seq = id;
        self.history_seq = id;
        self.files_op_window = session;
        if let Some(w) = self.files.as_mut() {
            w.set_busy(true);
            w.view_mut().set_op_error(None);
        }
        if let Err(_err) = crate::jobs::history_replay(&self.link, id, record, direction) {
            if let Some(w) = self.files.as_mut() {
                w.set_busy(false);
            }
            self.history_pending = None;
            self.show_notice(smooth_core::i18n::tr("The file operation failed").to_string());
            return;
        }
        self.history_pending = Some(PendingHistory { id, entry_id, direction });
        if let Some(w) = self.files.as_mut() {
            let _ = w.repaint(&self.st);
        }
    }

    fn history_done(&mut self, id: u64, result: std::result::Result<crate::history::ReplayOutcome, smooth_platform::undo::HistoryError>) {
        if id != self.history_seq {
            return;
        }
        let Some(pending) = self.history_pending.take() else { return };
        if pending.id != id {
            return;
        }
        let Some(session) = self.files.as_ref().map(|w| w.session()) else { return };
        if session != self.files_op_window {
            return;
        }
        let now = self.now_ms();
        let (text, affected) = match result {
            Ok(outcome) => {
                let crate::history::ReplayOutcome { record, affected } = outcome;
                let committed = match pending.direction {
                    Direction::Undo => self.history.commit_undo(pending.entry_id, record),
                    Direction::Redo => self.history.commit_redo(pending.entry_id, record),
                };
                match committed {
                    Some(label) => {
                        let text = match pending.direction {
                            Direction::Undo => smooth_core::i18n::tr("Undone: {}").replace("{}", smooth_core::i18n::tr(label)),
                            Direction::Redo => smooth_core::i18n::tr("Redone: {}").replace("{}", smooth_core::i18n::tr(label)),
                        };
                        (text, Some(affected))
                    }
                    None => {
                        let reason = smooth_core::i18n::tr("The file operation failed");
                        let text = match pending.direction {
                            Direction::Undo => smooth_core::i18n::tr("Undo failed: {}").replace("{}", reason),
                            Direction::Redo => smooth_core::i18n::tr("Redo failed: {}").replace("{}", reason),
                        };
                        (text, Some(affected))
                    }
                }
            }
            Err(err) => {
                let reason = smooth_core::i18n::tr(err.message_key());
                let text = match pending.direction {
                    Direction::Undo => smooth_core::i18n::tr("Undo failed: {}").replace("{}", reason),
                    Direction::Redo => smooth_core::i18n::tr("Redo failed: {}").replace("{}", reason),
                };
                (text, None)
            }
        };
        if let Some(w) = self.files.as_mut() {
            w.set_busy(false);
            w.view_mut().set_op_error(None);
            w.view_mut().show_toast(text, now);
            w.refresh_after_history(affected.as_deref());
            let _ = w.repaint(&self.st);
        }
        self.sync_transfer_timer();
    }

    fn files_op_done(&mut self, done: fileops::OpDone, history: Option<HistoryRecord>) {
        use fileops::OpKind;
        let valid = self.files.as_ref().is_some_and(|w| w.busy() && done.id == self.files_op_seq && w.session() == self.files_op_window);
        if !valid {
            return;
        }
        let Some(session) = self.files.as_ref().map(|w| w.session()) else { return };
        if self.history_window != session {
            self.history = HistoryStore::new();
            self.history_window = session;
            self.history_pending = None;
        }
        if done.result.is_ok() {
            if let Some(record) = history {
                self.history.record(record);
            } else {
                self.history.invalidate_redo();
            }
        }
        let Some(w) = self.files.as_mut() else { return };
        w.set_busy(false);
        match done.result {
            Ok(outcome) => {
                w.view_mut().set_op_error(None);
                match done.kind {
                    OpKind::NewFolder => {
                        if let Some(created) = outcome.created {
                            let parent = created.parent().map(Path::to_path_buf);
                            let same_folder = parent.as_deref() == Some(w.view_mut().folder());
                            if same_folder {
                                w.arm_pending_edit(created.clone());
                                w.show(parent.unwrap_or_default(), Some(created));
                            } else {
                                w.refresh();
                            }
                        } else {
                            w.refresh();
                        }
                    }
                    OpKind::Move => {
                        if self.files_paste_seq.is_some_and(|(op, _)| op == done.id) {
                            if let Some((_, seq)) = self.files_paste_seq.take() {
                                let owner = w.hwnd();
                                clipboard::clear_if_sequence(owner, seq);
                                if self.files_cut.as_ref().is_some_and(|(s, _)| *s == seq) {
                                    self.files_cut = None;
                                    w.view_mut().set_cut_paths(Vec::new());
                                }
                            }
                        }
                        w.refresh();
                    }
                    _ => w.refresh(),
                }
            }
            Err(err) => {
                if self.files_paste_seq.is_some_and(|(op, _)| op == done.id) {
                    self.files_paste_seq = None;
                }
                w.view_mut().set_op_error(Some(err));
                w.refresh();
            }
        }
        let _ = w.repaint(&self.st);
    }
}

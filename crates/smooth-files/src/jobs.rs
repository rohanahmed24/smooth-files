//! Worker threads and typed messages back to the UI thread. No shell jobs are included.

use smooth_platform::{fileops, folder, util, Post};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

#[derive(Clone)]
pub struct Link {
    tx: Sender<Msg>,
    host: isize,
}

impl Link {
    pub fn new(host: isize, tx: Sender<Msg>) -> Self {
        Self { tx, host }
    }

    pub fn send(&self, msg: Msg) {
        if self.tx.send(msg).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(util::hwnd(self.host)), crate::win::WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn post<T: Send + 'static>(&self, f: fn(T) -> Msg) -> Post<T> {
        let link = self.clone();
        Arc::new(move |v| link.send(f(v)))
    }
}

pub enum Msg {
    Listing { window: u64, id: u64, folder: PathBuf, result: Result<Vec<folder::Row>, folder::ListError> },
    Watch { window: u64, folder: PathBuf, watch: u64 },
    Places { window: u64, places: Vec<folder::Place> },
    Op(fileops::OpDone),
}

pub fn files_list(link: &Link, window: u64, id: u64, folder: PathBuf, cancel: Arc<std::sync::atomic::AtomicBool>) {
    let link = link.clone();
    util::thread("files-list", move || {
        let result = folder::list(&folder, &cancel);
        link.send(Msg::Listing { window, id, folder, result });
    });
}

pub fn files_watch(link: &Link, window: u64, folder: PathBuf, watch: u64, stop: Receiver<()>) {
    let link = link.clone();
    util::thread("files-watch", move || {
        let post_link = link.clone();
        let post_folder = folder.clone();
        let Some(handle) = folder::watch(&folder, Arc::new(move |_| post_link.send(Msg::Watch { window, folder: post_folder.clone(), watch }))) else {
            return;
        };
        let _ = stop.recv();
        drop(handle);
    });
}

pub fn files_op(link: &Link, id: u64, op: fileops::FileOp) -> Result<(), String> {
    let post = link.post(Msg::Op);
    fileops::submit(id, op, move |done| post(done))
}

pub fn files_places(link: &Link, window: u64) {
    let link = link.clone();
    util::thread("files-places", move || {
        link.send(Msg::Places { window, places: folder::places() });
    });
}

//! Smooth Files — standalone native Windows 11 companion explorer.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod background;
mod cli;
mod context_menu;
mod files_uia;
mod files_view;
mod files_window;
mod grid;
mod history;
mod host;
mod jobs;
mod quicklook_ui;
mod render;
mod semantic;
mod settings_ui;
mod state;
mod storage;
mod transfer;
mod transfer_ui;
mod ui;
mod win;

use std::path::PathBuf;
use std::process::ExitCode;

fn attach_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn home() -> Result<PathBuf, String> {
    smooth_platform::util::home()
        .or_else(|| std::env::var("USERPROFILE").ok())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .ok_or_else(|| "Could not resolve the Home folder".to_string())
}

fn default_lang() -> String {
    if let Ok(over) = std::env::var("SMOOTH_FILES_LANG") {
        if let Some(l) = smooth_core::i18n::find(&over) {
            return l.code.to_owned();
        }
    }
    smooth_core::i18n::from_langid(smooth_platform::util::ui_language_id()).to_owned()
}

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let parsed = match cli::parse(args) {
        Ok(c) => c,
        Err(e) if e == "HELP" => cli::Cli::Help,
        Err(e) => {
            attach_console();
            eprintln!("smooth-files: {e}\n\n{}", cli::usage());
            return ExitCode::from(2);
        }
    };
    match parsed {
        cli::Cli::Help => {
            attach_console();
            println!("{}", cli::usage());
            ExitCode::SUCCESS
        }
        cli::Cli::Version => {
            attach_console();
            println!("smooth-files {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        cli::Cli::Background(folder) => {
            if let Some(existing) = background::find_daemon() {
                background::signal_show(existing);
                return ExitCode::SUCCESS;
            }
            let lang = default_lang();
            if smooth_core::i18n::find(&lang).is_none() {
                smooth_core::i18n::set_language("en");
            } else {
                smooth_core::i18n::set_language(&lang);
            }
            let fallback = match home() {
                Ok(p) => p,
                Err(_) if folder.is_some() => folder.clone().unwrap_or_default(),
                Err(e) => {
                    attach_console();
                    eprintln!("smooth-files: {e}");
                    return ExitCode::from(1);
                }
            };
            let _queue = unsafe {
                use windows::Win32::System::WinRT::*;
                if let Err(e) = RoInitialize(RO_INIT_SINGLETHREADED) {
                    attach_console();
                    eprintln!("smooth-files: COM init failed: {e}");
                    return ExitCode::from(1);
                }
                let opts = DispatcherQueueOptions { dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_STA };
                match CreateDispatcherQueueController(opts) {
                    Ok(q) => q,
                    Err(e) => {
                        attach_console();
                        eprintln!("smooth-files: dispatcher init failed: {e}");
                        return ExitCode::from(1);
                    }
                }
            };
            match host::run_mode(folder, fallback, true) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    attach_console();
                    eprintln!("smooth-files: {e}");
                    ExitCode::from(1)
                }
            }
        }
        cli::Cli::Quit => {
            let code = match background::find_daemon() {
                Some(hwnd) => {
                    background::signal_quit(hwnd);
                    0
                }
                None => 1,
            };
            ExitCode::from(code)
        }
        cli::Cli::Render(a) => {
            if let Err(e) = render::run(&a) {
                attach_console();
                eprintln!("smooth-files: render failed: {e}");
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        cli::Cli::Open(folder) => {
            let lang = default_lang();
            if smooth_core::i18n::find(&lang).is_none() {
                smooth_core::i18n::set_language("en");
            } else {
                smooth_core::i18n::set_language(&lang);
            }
            let fallback = match home() {
                Ok(p) => p,
                Err(_) if folder.is_some() => folder.clone().unwrap_or_default(),
                Err(e) => {
                    attach_console();
                    eprintln!("smooth-files: {e}");
                    return ExitCode::from(1);
                }
            };
            // COM/WinRT apartment and dispatcher must live until host teardown; process exit cleans up,
            // matching the donor render path (explicit RoUninitialize while Gfx is alive crashed at exit).
            let _queue = unsafe {
                use windows::Win32::System::WinRT::*;
                if let Err(e) = RoInitialize(RO_INIT_SINGLETHREADED) {
                    attach_console();
                    eprintln!("smooth-files: COM init failed: {e}");
                    return ExitCode::from(1);
                }
                let opts = DispatcherQueueOptions { dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_STA };
                match CreateDispatcherQueueController(opts) {
                    Ok(q) => q,
                    Err(e) => {
                        attach_console();
                        eprintln!("smooth-files: dispatcher init failed: {e}");
                        return ExitCode::from(1);
                    }
                }
            };
            match host::run_mode(folder, fallback, false) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    attach_console();
                    eprintln!("smooth-files: {e}");
                    ExitCode::from(1)
                }
            }
        }
    }
}

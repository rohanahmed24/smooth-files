//! Headless Files regression renderer. Uses the real D2D/DWrite/glass pipeline and the fixture view.

use crate::cli::{RenderArgs, Theme};
use smooth_compose::gfx::Gfx;
use smooth_core::color::{rgb, Palette};
use smooth_platform::image::{save_png, Pixels};
use smooth_platform::Result;
use windows::Win32::System::WinRT::*;

pub fn run(args: &RenderArgs) -> Result<()> {
    let _queue = unsafe {
        RoInitialize(RO_INIT_SINGLETHREADED)?;
        CreateDispatcherQueueController(DispatcherQueueOptions { dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_STA })?
    };
    smooth_core::i18n::set_language(&args.lang);
    let gfx = Gfx::new()?;
    gfx.shared.set_locale(smooth_core::i18n::tag(), smooth_core::i18n::zero());
    gfx.shared.set_family("Segoe UI Variable Display");
    let hc = args.theme == Theme::Hc;
    let pal: Palette = if hc { crate::files_view::high_contrast_palette() } else { Palette::new(args.theme == Theme::Dark, rgb(0x2f7cf6), 0.62) };
    let (w, h) = if args.narrow { (640u32, 420u32) } else { (1000u32, 680u32) };
    let scale = args.scale;
    let pw = (w as f32 * scale).round().max(1.0) as u32;
    let ph = (h as f32 * scale).round().max(1.0) as u32;
    let mut view = crate::files_view::FilesView::fixture();
    view.set_high_contrast(hc);
    if let Some(kind) = args.menu {
        view.preview_menu(kind, w as f32, h as f32);
    }
    if let Some(kind) = args.preview {
        view.preview_workspace(kind, w as f32, h as f32);
    }
    let base = crate::files_view::glass_surface(&pal, args.glass);
    let mut last = Vec::new();
    for _ in 0..2 {
        last = gfx.offscreen(pw, ph, scale, |p| {
            if args.glass {
                let (wf, hf) = (w as f32, h as f32);
                p.fill(smooth_core::rect(0.0, 0.0, wf, hf), 0.0, pal.solid);
                p.fill(smooth_core::rect(0.0, 0.0, wf * 0.55, hf), 0.0, pal.accent.alpha(0.78));
                p.fill(smooth_core::rect(wf * 0.45, 0.0, wf * 0.55, hf * 0.62), 0.0, pal.text.alpha(0.55));
                p.fill(smooth_core::rect(0.0, hf * 0.56, wf * 0.52, hf * 0.44), 0.0, pal.good.alpha(0.68));
            }
            p.fill(smooth_core::rect(0.0, 0.0, w as f32, h as f32), 0.0, base);
            view.paint(p, w as f32, h as f32, &pal, args.glass);
        })?;
    }
    save_png(&args.out, &Pixels { w: pw, h: ph, bgra: last })?;
    Ok(())
}

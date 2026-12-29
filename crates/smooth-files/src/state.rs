use smooth_core::color::{rgb, Palette};
use smooth_core::config::Glass;

pub struct LookCfg {
    pub glass: Glass,
}

pub struct Config {
    pub look: LookCfg,
}

pub struct SystemLook {
    pub transparency: bool,
}

/// Minimal UI-thread state needed by the standalone Files window.
pub struct State {
    pub cfg: Config,
    pub look: SystemLook,
    pub pal: Palette,
}

fn palette(dark: bool) -> Palette {
    Palette::new(dark, rgb(0x2f7cf6), 0.62)
}

/// `SMOOTH_FILES_GLASS=off|solid` forces the fail-closed opaque surface. The default is live glass;
/// the knob exists for the live Glass A/B probe and never changes stored user settings.
fn configured_glass() -> Glass {
    match std::env::var("SMOOTH_FILES_GLASS") {
        Ok(v) if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("solid") || v == "0" => Glass::Solid,
        _ => Glass::Live,
    }
}

impl State {
    pub fn new() -> Self {
        let dark = smooth_platform::util::all_dark();
        let hc = smooth_platform::util::high_contrast();
        Self { cfg: Config { look: LookCfg { glass: configured_glass() } }, look: SystemLook { transparency: !hc && smooth_platform::util::win11() }, pal: palette(dark) }
    }

    pub fn refresh(&mut self) {
        let hc = smooth_platform::util::high_contrast();
        self.look.transparency = !hc && smooth_platform::util::win11();
        self.cfg.look.glass = configured_glass();
        self.pal = palette(smooth_platform::util::all_dark());
    }
}

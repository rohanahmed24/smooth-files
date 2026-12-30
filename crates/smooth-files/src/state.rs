use smooth_core::color::{rgb, Palette};
use smooth_core::config::{AppConfig, Glass, ThemePreference};

pub struct LookCfg {
    pub glass: Glass,
}

pub struct Config {
    pub look: LookCfg,
    pub app: AppConfig,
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

pub fn resolve_dark(pref: ThemePreference, system_dark: bool) -> bool {
    match pref {
        ThemePreference::System => system_dark,
        ThemePreference::Dark => true,
        ThemePreference::Light => false,
    }
}

/// `SMOOTH_FILES_GLASS=off|solid|0` forces fail-closed opaque; `live|on|1` forces live glass.
/// The env knob exists for Glass A/B probes and overrides stored settings only for the current process.
pub fn resolve_glass(configured: Glass, env_override: Option<&str>) -> Glass {
    if let Some(v) = env_override {
        if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("solid") || v == "0" {
            return Glass::Solid;
        }
        if v.eq_ignore_ascii_case("live") || v.eq_ignore_ascii_case("on") || v == "1" {
            return Glass::Live;
        }
        if v.eq_ignore_ascii_case("wallpaper") {
            return Glass::Wallpaper;
        }
    }
    configured
}

fn configured_glass(configured: Glass) -> Glass {
    let env_val = std::env::var("SMOOTH_FILES_GLASS").ok();
    resolve_glass(configured, env_val.as_deref())
}

impl State {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::with_config(AppConfig::default())
    }

    pub fn with_config(app: AppConfig) -> Self {
        let dark = resolve_dark(app.theme, smooth_platform::util::all_dark());
        let hc = smooth_platform::util::high_contrast();
        let glass = configured_glass(app.glass);
        Self { cfg: Config { look: LookCfg { glass }, app }, look: SystemLook { transparency: !hc && smooth_platform::util::win11() }, pal: palette(dark) }
    }

    pub fn apply_config(&mut self, app: AppConfig) {
        self.cfg.app = app;
        self.refresh();
    }

    pub fn refresh(&mut self) {
        let hc = smooth_platform::util::high_contrast();
        self.look.transparency = !hc && smooth_platform::util::win11();
        self.cfg.look.glass = configured_glass(self.cfg.app.glass);
        let dark = resolve_dark(self.cfg.app.theme, smooth_platform::util::all_dark());
        self.pal = palette(dark);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_override_and_glass_env_override_behave_deterministically() {
        assert!(resolve_dark(ThemePreference::System, true));
        assert!(!resolve_dark(ThemePreference::System, false));
        assert!(resolve_dark(ThemePreference::Dark, false));
        assert!(!resolve_dark(ThemePreference::Light, true));

        assert_eq!(resolve_glass(Glass::Live, None), Glass::Live);
        assert_eq!(resolve_glass(Glass::Solid, None), Glass::Solid);
        assert_eq!(resolve_glass(Glass::Live, Some("off")), Glass::Solid);
        assert_eq!(resolve_glass(Glass::Live, Some("solid")), Glass::Solid);
        assert_eq!(resolve_glass(Glass::Live, Some("0")), Glass::Solid);
        assert_eq!(resolve_glass(Glass::Solid, Some("live")), Glass::Live);
        assert_eq!(resolve_glass(Glass::Solid, Some("wallpaper")), Glass::Wallpaper);
    }
}

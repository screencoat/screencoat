//! UI locale resolution and switching.
//!
//! English is the only bundled locale today. The `general.language` setting and
//! the runtime switching plumbing stay in place so more locales can be added to
//! `locales/` later.

use screencoat_store::Config;

/// Maps a `general.language` setting to a bundled locale. `auto`, `en` and any
/// legacy or unknown value all resolve to `en`, the only bundled locale.
pub fn resolve(_setting: &str) -> &'static str {
    "en"
}

pub fn apply(config: &Config) {
    let locale = resolve(&config.general.language);
    rust_i18n::set_locale(locale);
    log::info!("ui locale: {locale}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_resolves_to_english() {
        for setting in ["auto", "en", "zh-CN", "fr", ""] {
            assert_eq!(resolve(setting), "en");
        }
    }

    #[test]
    fn english_has_the_interface_strings() {
        assert_eq!(
            t!("action.screenshot", locale = "en").as_ref(),
            "Screenshot"
        );
        assert_eq!(t!("overlay.tool.line", locale = "en").as_ref(), "Line");
    }
}

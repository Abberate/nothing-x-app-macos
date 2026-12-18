//! egui front-end.

mod app;
mod assets;
pub mod dmg_bg;
pub mod dotmatrix;
mod i18n;
mod icons;
mod images_table;
mod pages;
mod theme;
mod widgets;

pub use app::{APP_NAME, MENU_ACCENT, NothingApp, menu_model};

/// Applies the saved/system language outside the window (offscreen renders).
pub fn use_language(code: Option<&str>) {
    let lang = code.and_then(i18n::Lang::from_code).unwrap_or_else(i18n::Lang::system);
    i18n::set_lang(lang);
}

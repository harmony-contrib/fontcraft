#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

//! FontCraft: the fonts the Craft App Suite's apps can use, and the font collections to
//! add to the suite's font store.
//!
//! Downstream hosts (such as HarmonyOS abilities) embed [`FontCraft`] via this library target,
//! passing custom [`Branding`] and platform hooks through [`Services`].

pub mod app;
mod filter_rows;
mod fonts;
mod language;
mod library;
mod look;
mod menus;
pub mod prefs;
mod remote;
mod settings;
mod shortcuts;
mod startup;
mod words;

pub use app::{Branding, FontCraft, OpenUrl, Services};
pub use craft;
pub use craft_font_activation;
pub use craft_font_library;
pub use library::reveal::Revealer;
pub use prefs::SETTINGS_ID;

/// The Wayland app id and the name eframe keeps the app under by default.
pub const APP_ID: &str = "ai.storyteller.fontcraft";

/// The upstream product name, used when no custom [`Branding`] is supplied.
pub const NAME: &str = "FontCraft";

/// The window and Dock icon (assets/app-icon/README.md): macOS gets the tile on Apple's grid.
#[cfg(all(feature = "upstream-branding", target_os = "macos"))]
pub const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/app-icon/fontcraft-macos-512.png");

/// The window icon on non-macOS targets when upstream branding is enabled.
#[cfg(all(feature = "upstream-branding", not(target_os = "macos")))]
pub const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/app-icon/hicolor/256x256/apps/ai.storyteller.fontcraft.png");

/// Empty icon bytes when `upstream-branding` is disabled; hosts supply their own icon via [`Branding`].
#[cfg(not(feature = "upstream-branding"))]
pub const APP_ICON_PNG: &[u8] = &[];

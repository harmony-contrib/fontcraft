#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
// No console window behind the app in Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Desktop entry point for FontCraft. Embedders (such as HarmonyOS abilities) use the
//! `fontcraft` library target directly.

#[cfg(not(target_env = "ohos"))]
use std::process::ExitCode;

#[cfg(not(target_env = "ohos"))]
fn main() -> ExitCode {
    use std::sync::{Arc, Mutex};

    use craft::behavior::placement::Defaults;
    use craft::ui::shell::app::{AppSpec, run};
    use craft::window::restore::Store;

    // The launcher reads the installed version from this line.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("fontcraft {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    env_logger::init();
    if std::env::args().nth(1).as_deref() == Some("--deactivate-all") {
        return deactivate_all();
    }
    let placement = Arc::new(Mutex::new(Store::open(fontcraft::SETTINGS_ID)));
    let mut spec = AppSpec::new(fontcraft::APP_ID, fontcraft::NAME, Defaults::new([1180.0, 760.0], [720.0, 480.0])).placement(placement);
    if !fontcraft::APP_ICON_PNG.is_empty() {
        spec = spec.icon(fontcraft::APP_ICON_PNG);
    }
    match run(spec, fontcraft::FontCraft::new) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fontcraft: {e}");
            ExitCode::FAILURE
        }
    }
}

/// OpenHarmony builds embed the `fontcraft` library inside an Ability; this binary stub keeps
/// workspace-wide `cargo check --target aarch64-unknown-linux-ohos` compiling cleanly.
#[cfg(target_env = "ohos")]
fn main() {}

/// `--deactivate-all`: deactivates every font the app activated, without a window, for
/// uninstallers. Fails while the app runs.
#[cfg(not(target_env = "ohos"))]
fn deactivate_all() -> ExitCode {
    let data = match fontcraft::prefs::data_place() {
        fontcraft::prefs::DataPlace::Nowhere => None,
        fontcraft::prefs::DataPlace::At { .. } => craft::settings::paths::data_dir(fontcraft::SETTINGS_ID),
    };
    let Some(dir) = data.map(|d| d.join(craft_font_activation::FOLDER)).filter(|d| d.is_dir()) else {
        println!("fontcraft: no fonts are active");
        return ExitCode::SUCCESS;
    };
    match craft_font_activation::deactivate_everything(dir, &*craft_font_activation::for_this_system()) {
        Ok(files) => {
            println!("fontcraft: deactivated every font ({files} files)");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("fontcraft: fonts could not be deactivated: {e}");
            ExitCode::FAILURE
        }
    }
}

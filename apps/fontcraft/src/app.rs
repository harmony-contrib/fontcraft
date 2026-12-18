//! The app: the services it installs (the Host, settings, the suite's appearance) and the window's shell over its views.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[cfg(not(target_env = "ohos"))]
use craft::dialogs::service::{FilePanels, FileService};
use craft::egui::{ColorImage, Context, RawInput, Ui};
#[cfg(target_env = "ohos")]
use craft::host::NoPickFiles;
#[cfg(not(target_env = "ohos"))]
use craft::host::Wake;
use craft::host::{Files, Jobs, ThreadJobs};
use craft::i18n::{Direction, I18n, Lang};
use craft::keymap::KeymapCommands;
use craft::platform::appearance::{SystemReader, Theme};
use craft::platform::clipboard::Clipboard;
use craft::prelude::{AppInfo, Host};
use craft::settings::{SaveStatus, SharedSettings};
use craft::theme::Mode;
use craft::ui::contract::CommandSet as _;
use craft::ui::fonts::EmbeddedFace;
use craft::ui::runtime::commands::CommandInput;
use craft::ui::runtime::env::{Env, WindowKey};
use craft::ui::runtime::frame::{FrameInput, FrameOutput, request_repaint_after};
use craft::ui::runtime::words::CommonWords;
use craft::ui::runtime::{InstallError, InstallSpec};
#[cfg(not(target_env = "ohos"))]
use craft::ui::shell::app::ShellApp;
use craft::ui::shell::embed::{self, CloseDecision};
use craft::ui::shell::{AppShell, Slot, SlotSize, WindowDialogs};
use craft::window::restore::Store;
use craft::window::system::SystemWindows;
use craft_font_library::View;

use crate::fonts::{FontsView, build_catalog};
use crate::language::Language;
use crate::library::commands::{Commands, LibraryCommand};
use crate::library::reveal::Revealer;
use crate::library::{self, Action, Library, Place};
use crate::look::SuiteLook;
use crate::menus::Menus;
use crate::prefs::{self, Prefs};
use crate::remote::{FontsPanelWords, install_interface_fonts, ui_fonts};
use crate::words::{self, LibraryWords};

/// craft-fonts' interface faces (build.rs); empty unless built with `CRAFT_FONTS_DIR`.
static CRAFT_FONTS: &[EmbeddedFace] = include!(concat!(env!("OUT_DIR"), "/craft_fonts.rs"));

/// Host-provided branding that overrides upstream FontCraft defaults while preserving
/// upstream credits and license notices in the About dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Branding {
    /// Product display name shown in menus, Host metadata, and the About dialog.
    pub name: &'static str,
    /// Encoded PNG icon bytes shown in the About dialog (empty slice for none).
    pub icon_png: &'static [u8],
    /// Attribution line shown in the About dialog alongside upstream license texts.
    pub attribution: &'static str,
}

impl Branding {
    /// Upstream FontCraft branding (embeds the upstream icon only when the `upstream-branding`
    /// Cargo feature is enabled).
    pub const fn upstream() -> Self {
        Self { name: crate::NAME, icon_png: crate::APP_ICON_PNG, attribution: "FontCraft — part of the Craft App Suite. MIT OR Apache-2.0." }
    }
}

impl Default for Branding {
    fn default() -> Self {
        Self::upstream()
    }
}

/// Host URL opener callback installed via [`InstallSpec::open_links`].
pub type OpenUrl = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Host-injected platform hooks and configuration for embedding [`FontCraft`].
///
/// Desktop runs pass [`Services::default()`]; HarmonyOS abilities inject custom [`Branding`],
/// a sandboxed `data_dir`, non-blocking [`Files`] dialogs, clipboard, URL opener, locale, and
/// initial system theme.
#[derive(Default)]
pub struct Services {
    /// Custom product branding; defaults to [`Branding::upstream()`] when `None`.
    pub branding: Option<Branding>,
    /// Application identifier passed to the Craft runtime (e.g. `"com.richerfu.glyphune"`).
    /// Defaults to [`crate::APP_ID`].
    pub app_id: Option<&'static str>,
    /// Writable application data directory for settings, library marks, index cache, theme
    /// selection, imported fonts, activation ledger, and the font store. When `None`, standard
    /// platform directories are used.
    pub data_dir: Option<PathBuf>,
    /// Non-blocking file picker service (`craft::host::Files`), replacing the desktop
    /// `craft-dialogs`/`rfd` file panels.
    pub files: Option<Arc<dyn Files>>,
    /// Host clipboard backend installed via [`InstallSpec::clipboard`].
    pub clipboard: Option<Clipboard>,
    /// Host URL opener installed via [`InstallSpec::open_links`].
    pub open_url: Option<OpenUrl>,
    /// Optional "Show in Folder" handler replacing OS file-manager spawning.
    pub revealer: Option<Arc<dyn Revealer>>,
    /// Optional initial BCP-47 language tag (e.g. `"zh-CN"`, `"en"`) used when the saved
    /// language preference is `"auto"`.
    pub initial_language: Option<String>,
    /// Optional initial system color mode reported to the runtime's [`SystemReader`].
    pub initial_theme: Option<Mode>,
}

/// Decodes an encoded PNG icon into an [`egui::ColorImage`] for the About dialog.
pub(crate) fn decode_png_icon(bytes: &[u8]) -> Option<Arc<ColorImage>> {
    if bytes.is_empty() {
        return None;
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0_u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let pixels = &buf[..info.buffer_size()];
    let (w, h) = (info.width as usize, info.height as usize);
    let expected = w.checked_mul(h)?.checked_mul(4)?;
    if pixels.len() == expected {
        Some(Arc::new(ColorImage::from_rgba_unmultiplied([w, h], pixels)))
    } else if info.color_type == png::ColorType::GrayscaleAlpha {
        let mut rgba = Vec::with_capacity(expected);
        for &[lum, alpha] in pixels.as_chunks::<2>().0 {
            rgba.extend_from_slice(&[lum, lum, lum, alpha]);
        }
        (rgba.len() == expected).then(|| Arc::new(ColorImage::from_rgba_unmultiplied([w, h], &rgba)))
    } else {
        None
    }
}

/// What the window shows. The shell hands it to each region it lays out.
pub struct Views {
    fonts: FontsView,
    library: Library,
}

/// What the Host is made of, kept to make it again in another language.
struct HostParts {
    app: AppInfo,
    icon_png: Option<&'static [u8]>,
    i18n: Arc<I18n>,
    settings: SharedSettings<Prefs>,
    jobs: Arc<dyn Jobs>,
    files: Arc<dyn Files>,
}

impl HostParts {
    /// The Host in `lang`, with the command labels in it too.
    fn host(&self, lang: Lang) -> Host {
        let mut builder = Host::builder(self.app.clone())
            .i18n(Arc::clone(&self.i18n))
            .lang(lang)
            .commands(Arc::new(KeymapCommands::new(Arc::clone(&self.i18n), lang)))
            .settings(Arc::new(self.settings.clone()))
            .jobs(Arc::clone(&self.jobs))
            .files(Arc::clone(&self.files));
        if let Some(icon_png) = self.icon_png {
            builder = builder.icon_png(icon_png);
        }
        builder.build()
    }

    /// The text direction of `lang`.
    fn direction(&self, lang: Lang) -> Direction {
        if self.i18n.rtl(lang) { Direction::Rtl } else { Direction::Ltr }
    }
}

/// The app `run` or an embedded host drives.
pub struct FontCraft {
    ctx: Context,
    branding: Branding,
    host: Arc<Host>,
    parts: HostParts,
    language: Language,
    settings: SharedSettings<Prefs>,
    look: SuiteLook,
    direction: Direction,
    /// The native folder picker, which runs on the main thread (desktop only when no host `Files`
    /// is injected).
    #[cfg(not(target_env = "ohos"))]
    panels: Option<FilePanels>,
    views: Views,
    /// The library commands' states, handed to the runtime each frame.
    commands: Commands,
    menus: Menus,
}

impl FontCraft {
    /// Installs the Craft UI runtime and interface fonts on `ctx` using the host hooks in
    /// `services` (clipboard, URL opener, initial theme/locale, and app id).
    ///
    /// Call once from the host's `eframe::CreationContext` callback before
    /// [`FontCraft::new_with_services`], or call [`FontCraft::install_and_new`] to perform both
    /// steps in one call.
    pub fn install_runtime(ctx: &Context, services: &mut Services) -> Result<(), InstallError> {
        use craft::host::target::ShellInfo;

        let shell_info = {
            #[cfg(target_env = "ohos")]
            {
                ShellInfo::default()
            }
            #[cfg(not(target_env = "ohos"))]
            {
                use craft::host::target::Backend;
                ShellInfo::default().backend(Backend::from_env()).double_click(craft::window::desktop::double_click())
            }
        };
        let placement = Arc::new(Mutex::new(match &services.data_dir {
            Some(_) => Store::in_memory(),
            None => Store::open(prefs::SETTINGS_ID),
        }));
        let reader = {
            #[cfg(target_env = "ohos")]
            {
                SystemReader::unwatched()
            }
            #[cfg(not(target_env = "ohos"))]
            {
                let wake = ctx.clone();
                SystemReader::start(move || wake.request_repaint())
            }
        };
        if let Some(mode) = services.initial_theme {
            reader.report_theme(match mode {
                Mode::Dark => Theme::Dark,
                Mode::Light => Theme::Light,
            });
        }
        let app_id = services.app_id.unwrap_or(crate::APP_ID);
        let mut install = InstallSpec::new(shell_info, Arc::new(SystemWindows)).placement(placement).system(reader).app_id(app_id);
        if let Some(clipboard) = services.clipboard.take() {
            install = install.clipboard(clipboard);
        }
        if let Some(open_url) = services.open_url.clone() {
            install = install.open_links(move |url| open_url(url));
        } else {
            #[cfg(not(any(target_arch = "wasm32", target_env = "ohos")))]
            {
                install = install.open_links(craft::platform::open::open_external);
            }
        }
        let lang = services.initial_language.as_deref().unwrap_or("en");
        let fonts = ui_fonts(lang, CRAFT_FONTS);
        embed::install(ctx, install, &fonts).map(|_| ())
    }

    /// Installs the Craft UI runtime on `ctx` and constructs [`FontCraft`] with `services`.
    /// Intended for embedding hosts such as HarmonyOS `eframe` abilities.
    pub fn install_and_new(ctx: &Context, mut services: Services) -> Result<Self, InstallError> {
        Self::install_runtime(ctx, &mut services)?;
        Ok(Self::new_with_services(ctx, services))
    }

    /// Builds the app on `ctx`, where the runtime is installed already, with default desktop
    /// services and upstream branding.
    pub fn new(ctx: &Context) -> Self {
        Self::new_with_services(ctx, Services::default())
    }

    /// Builds the app on `ctx`, where the runtime is installed already, using host-injected
    /// `services`.
    pub fn new_with_services(ctx: &Context, services: Services) -> Self {
        let branding = services.branding.unwrap_or_default();
        let data_dir = services.data_dir.as_deref();
        if let Some(dir) = data_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let settings = prefs::open_at(data_dir);
        let i18n = Arc::new(words::catalogs());
        let app = AppInfo { id: prefs::SETTINGS_ID, name: branding.name, version: env!("CARGO_PKG_VERSION") };
        let icon_png = (!branding.icon_png.is_empty()).then_some(branding.icon_png);
        #[cfg(not(target_env = "ohos"))]
        let (files, panels): (Arc<dyn Files>, Option<FilePanels>) = match services.files {
            Some(files) => (files, None),
            None => {
                let wake = ctx.clone();
                let (service, panels) = FileService::new(Wake::new(move || wake.request_repaint()));
                (Arc::new(service), Some(panels))
            }
        };
        #[cfg(target_env = "ohos")]
        let files: Arc<dyn Files> = services.files.unwrap_or_else(|| Arc::new(NoPickFiles::default()));
        // The language the user chose, else the host/system's, among the ones the catalogs offer.
        let chosen = Language::new_with_fallback(Arc::clone(&i18n), &settings.lock().get().interface.language, services.initial_language.as_deref());
        let lang = chosen.lang();
        let parts = HostParts { app, icon_png, i18n: Arc::clone(&i18n), settings: settings.clone(), jobs: Arc::new(ThreadJobs), files };
        let host = parts.host(lang);
        let language = host.language_code().to_owned();
        let direction = parts.direction(lang);
        install_interface_fonts(ctx, &language, CRAFT_FONTS);
        let (catalog, font_env) = build_catalog(data_dir);
        let fonts = FontsView::new_with_catalog(ctx, &language, Arc::clone(&catalog));
        let has_revealer = !cfg!(target_env = "ohos") || services.revealer.is_some();
        let mut library = Library::new_with_services(ctx, &language, settings.clone(), data_dir, catalog, font_env, branding, services.revealer);
        library.set_collections(fonts.collections());
        library.set_class_hints(fonts.class_hints());
        library.set_index(fonts.index());
        let mut commands = Commands::default();
        commands.language(&chosen);
        FontCraft {
            ctx: ctx.clone(),
            branding,
            host: Arc::new(host),
            parts,
            language: chosen,
            settings,
            look: SuiteLook::open_at(ctx, data_dir),
            direction,
            #[cfg(not(target_env = "ohos"))]
            panels,
            views: Views { fonts, library },
            commands,
            menus: Menus::new_branded(i18n, lang, branding.name, has_revealer),
        }
    }

    /// Returns the active [`Branding`].
    pub fn branding(&self) -> Branding {
        self.branding
    }

    /// Opens or imports a font file or font directory delivered by the host (for example, via
    /// HarmonyOS "Open With" `Want` grants or drag-and-drop).
    ///
    /// Directories are added to the library (or copied according to import settings); font files
    /// are imported into the library's import folder.
    pub fn open_file(&mut self, path: PathBuf) {
        if !matches!(self.views.library.place, Place::Library(_)) {
            self.views.library.place = Place::Library(View::All);
        }
        self.views.library.ask(Action::Import { paths: vec![path], mark: None });
        self.ctx.request_repaint();
    }

    /// Runs the Craft pre-frame input hook (`embed::before_input`), feeding runtime output
    /// (fired commands, open requests) into the app and supplying the next frame's [`FrameInput`].
    /// Call from the embedding host's `eframe::App::raw_input_hook`.
    pub fn raw_input_hook(&mut self, ctx: &Context, _raw: &mut RawInput) {
        embed::before_input(ctx, |output| {
            for (request, error) in &output.open_failures {
                log::warn!("open request {request:?} failed: {error}");
            }
            self.handle_output(output);
            self.build_frame_input()
        });
    }

    /// Runs per-frame background ticks and window-close coordination (`embed::logic`).
    /// Call from the embedding host's `eframe::App::logic`.
    pub fn logic(&mut self, ctx: &Context) {
        let now = Instant::now();
        if let Some(due) = self.tick_at(now) {
            request_repaint_after(ctx, due.saturating_duration_since(now).as_secs_f64());
        }
        embed::logic(ctx, || self.close_requested());
    }

    /// Renders the FontCraft interface into `ui`.
    /// Call from the embedding host's `eframe::App::ui` after `craft::ui::shell::embed::before_ui`.
    pub fn ui(&mut self, ui: &mut Ui) {
        self.show_ui(ui);
    }

    /// Flushes settings and library state when the root window is closing.
    pub fn close_requested(&mut self) -> CloseDecision {
        if let Err(e) = self.settings.lock().flush() {
            log::warn!("settings not saved: {e}");
        }
        self.views.library.flush();
        let deactivate = self.settings.lock().get().activation.deactivate_on_quit;
        self.views.library.quit(deactivate);
        CloseDecision::Close
    }

    /// Switches the interface to `lang` at once: the words and command labels the Host gives,
    /// the text direction, the interface fonts for its script and the menus.
    fn switch_language(&mut self, lang: Lang) {
        self.commands.language(&self.language);
        if lang == self.host.lang() {
            return;
        }
        self.host = Arc::new(self.parts.host(lang));
        self.direction = self.parts.direction(lang);
        install_interface_fonts(&self.ctx, self.host.language_code(), CRAFT_FONTS);
        self.menus.relabel(lang);
        self.ctx.request_repaint();
    }

    fn build_frame_input(&mut self) -> FrameInput {
        let root = self.look.root(&self.ctx).clone().direction(self.direction);
        let root = self.views.library.wheel_root(&self.ctx, root);
        FrameInput::new(root).host(Arc::clone(&self.host)).commands(CommandInput::new().states(self.commands.states()))
    }

    fn handle_output(&mut self, output: FrameOutput) {
        for fired in output.fired {
            if let Some(command) = LibraryCommand::from_ref(&fired.command) {
                self.views.library.run(&self.ctx, command, fired.source);
            } else if let Some(lang) = self.language.choose(&fired.command, &self.settings) {
                self.switch_language(lang);
            }
        }
    }

    fn tick_at(&mut self, now: Instant) -> Option<Instant> {
        let tick = self.settings.lock().tick(now);
        if let SaveStatus::Failed(e) = &tick.status {
            log::warn!("settings not saved: {e}");
        }
        let library = self.views.library.tick(now);
        match (tick.next_deadline, library) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn show_ui(&mut self, ui: &mut Ui) {
        let env = Env::of(ui);
        let fonts = env.words::<FontsPanelWords>().panel.clone();
        let words = env.words::<LibraryWords>().clone();
        let cancel = env.words::<CommonWords>().cancel.clone();
        let focused = ui.ctx().input(|input| input.focused);
        self.views.library.sync(focused);
        // The panel reads the index again when sources change; the library follows it.
        self.views.library.set_index(self.views.fonts.index());
        self.menus.frame(ui, &self.language);
        let settings = &self.settings;
        let menus = &self.menus;
        AppShell::new(WindowKey::main())
            .top(Slot::new("menu").size(SlotSize::Content).visible(menus.drawn()), |_| None, |ui, _, _: &mut Views| menus.show(ui))
            .top(Slot::new("top").size(SlotSize::OptionsBar), |_| None, |ui, _, views: &mut Views| library::topbar::show(ui, &mut views.library))
            .body_label(fonts)
            .body(|ui, _, views: &mut Views| {
                library::toolbar::over_bottom_bar(
                    ui,
                    settings,
                    views,
                    |views| &mut views.library,
                    |ui, views| {
                        views.library.release_held_details(ui.ctx());
                        let shown = views.library.fit_panes(ui);
                        library::layout::panes(
                            ui,
                            settings,
                            shown,
                            views,
                            |ui, views| library::sidebar::show(ui, &mut views.library),
                            |ui, views| library::view::show(ui, &mut views.library, &mut views.fonts),
                            |ui, views| library::details::show(ui, &mut views.library),
                        );
                    },
                );
            })
            .show(ui, &mut self.views);
        self.views.library.save_view();
        self.views.library.announce_activation(ui.ctx(), &words, env.format());
        crate::settings::show(ui, &mut self.views.library, &self.settings, &mut self.look, &mut self.views.fonts, &self.language);
        self.commands.update(&self.views.library, &words);
        let library = &mut self.views.library;
        let host = &self.host;
        #[cfg(not(target_env = "ohos"))]
        let panels = &mut self.panels;
        WindowDialogs::of(ui.ctx(), &WindowKey::main()).with(|dialogs| {
            library.act(host, dialogs, &words, &cancel, env.format());
            #[cfg(not(target_env = "ohos"))]
            if let Some(panels) = panels.as_mut() {
                // ShellApp gives no window handle, so the panels show free-standing.
                panels.pump_with(dialogs, None::<&eframe::Frame>);
            }
        });
    }
}

#[cfg(not(target_env = "ohos"))]
impl ShellApp for FontCraft {
    fn frame_input(&mut self) -> FrameInput {
        self.build_frame_input()
    }

    fn output(&mut self, output: FrameOutput) {
        self.handle_output(output);
    }

    fn tick(&mut self, now: Instant) -> Option<Instant> {
        self.tick_at(now)
    }

    fn close_requested(&mut self) -> CloseDecision {
        FontCraft::close_requested(self)
    }

    fn ui(&mut self, ui: &mut Ui) {
        self.show_ui(ui);
    }
}

#[cfg(test)]
mod ohos_port_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn branding_and_services_defaults_preserve_upstream_fallback() {
        let upstream = Branding::upstream();
        assert_eq!(upstream.name, crate::NAME);
        assert!(!upstream.attribution.is_empty());

        let custom = Branding { name: "Glyphune", icon_png: &[], attribution: "Glyphune · 造隅. Based on FontCraft." };
        assert_eq!(custom.name, "Glyphune");
        assert!(decode_png_icon(custom.icon_png).is_none());
    }

    #[test]
    fn ohos_cjk_candidates_prioritize_harmonyos_sans_sc_and_tc() {
        let sc = crate::remote::app::ohos_candidate_paths("Hani", Some(craft::i18n::Han::Simplified));
        assert_eq!(sc.first().map(PathBuf::as_path), Some(Path::new("/system/fonts/HarmonyOS_Sans_SC.ttf")));
        assert!(sc.contains(&PathBuf::from("/system/fonts/HarmonyOS_Sans_TC.ttf")));
        assert!(sc.contains(&PathBuf::from("/system/fonts/HarmonyOS_Sans.ttf")));

        let tc = crate::remote::app::ohos_candidate_paths("Hani", Some(craft::i18n::Han::Traditional));
        assert_eq!(tc.first().map(PathBuf::as_path), Some(Path::new("/system/fonts/HarmonyOS_Sans_TC.ttf")));
        assert!(tc.contains(&PathBuf::from("/system/fonts/HarmonyOS_Sans_SC.ttf")));
    }

    #[test]
    fn ohos_system_font_dirs_includes_system_fonts() {
        let dirs = crate::fonts::ohos_system_font_dirs();
        assert_eq!(dirs, vec![PathBuf::from("/system/fonts")]);
    }

    #[test]
    fn host_data_dir_redirects_prefs_and_library_paths() {
        let dir = Path::new("/data/storage/el2/base/haps/entry/files");
        let place = prefs::data_place_at(Some(dir));
        assert_eq!(place, prefs::DataPlace::At { library: dir.join("library"), cache: Some(dir.join("cache").join("library-index.v1.bin")) });
    }

    #[test]
    fn lockfile_pins_richerfu_ohos_egui_and_winit_forks() {
        let lock = include_str!("../../../Cargo.lock");
        assert!(lock.contains("https://github.com/richerfu/egui.git"), "egui crates must be patched to richerfu/egui");
        assert!(lock.contains("https://github.com/richerfu/winit.git"), "winit must be patched to richerfu/winit");
        assert!(!lock.contains("https://github.com/storytold/egui.git"), "no duplicate storytold/egui in Cargo.lock");
        assert!(!lock.contains("https://github.com/storytold/winit.git"), "no duplicate storytold/winit in Cargo.lock");
    }
}

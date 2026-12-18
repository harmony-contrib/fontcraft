//! The suite's appearance: the theme, mode, contrast and sizes the user chose in any Craft app
//! (`selection.json` of the suite folder), followed while the app runs. The app writes it only
//! through the Appearance page of the settings; fields nobody chose show the app's defaults.

use std::path::Path;
use std::sync::{Arc, LazyLock};

use craft::egui::Context;
use craft::theme::{
    AppDefaults, AppSizes, ColorToken, ComponentSet, Mode, ModeChoice, Rgba, Selection, Size, ThemeDef, ThemeId, ThemePair, builtins,
    resolve_selection,
};
use craft::theme_store::{SelectionChange, StoreOptions, SuiteClient, SuiteDir, SuiteView, SuiteWatch};
use craft::ui::runtime::env::{RootEnv, system_appearance};

/// The theme the window shows while nobody chose one: Graphite, a quiet neutral theme for a
/// designer's tool.
const DEFAULT_THEME: &str = "craft.graphite";

/// Graphite's edge lines in light and dark mode, a step further from its surfaces than its own:
/// the lines between the panes have to part them clearly in both modes.
const GRAPHITE_EDGES: (Rgba, Rgba) = (Rgba::rgb(0xbc, 0xbc, 0xc3), Rgba::rgb(0x5a, 0x5a, 0x63));

/// Graphite with the app's edge lines, built once.
fn graphite() -> Option<&'static Arc<ThemeDef>> {
    static GRAPHITE: LazyLock<Option<Arc<ThemeDef>>> = LazyLock::new(|| {
        let mut def = builtins().iter().find(|def| def.id.as_str() == DEFAULT_THEME)?.clone();
        def.pins.light.colors.insert(ColorToken::LineBorder, GRAPHITE_EDGES.0);
        def.pins.dark.colors.insert(ColorToken::LineBorder, GRAPHITE_EDGES.1);
        Some(Arc::new(def))
    });
    GRAPHITE.as_ref()
}

/// The app's size overrides: buttons with the controls' corners rather than pills, and in the
/// comfortable size set slightly lower controls and list rows and slightly smaller body text.
const SIZES: &[u8] = include_bytes!("sizes.json");

/// The size overrides, parsed once: the root keeps one `Arc`, so the runtime's caches, which key
/// on its identity, resolve once.
fn app_sizes() -> &'static Arc<AppSizes> {
    static SIZES_ONCE: LazyLock<Arc<AppSizes>> = LazyLock::new(|| Arc::new(AppSizes::parse_or_default(SIZES)));
    &SIZES_ONCE
}

/// What the window shows for each suite field nobody chose.
fn defaults() -> AppDefaults {
    AppDefaults {
        theme: ThemePair::same(ThemeId::parse(DEFAULT_THEME).unwrap_or_else(|_| ThemeId::suite_default())),
        mode: ModeChoice::System,
        size: Size::Comfortable,
        sizes: (**app_sizes()).clone(),
        set: ComponentSet::default(),
    }
}

/// The suite's selection as the root values the runtime reads.
pub struct SuiteLook {
    client: SuiteClient,
    defaults: AppDefaults,
    /// What `root` was built for: the selection and the generation of the OS's appearance.
    built_for: Option<(Selection, u64)>,
    root: RootEnv,
}

impl SuiteLook {
    /// Follows `<data_dir>/themes` when `data_dir` is provided by an embedding host, or the shared
    /// desktop suite theme folder when `None`.
    pub fn open_at(ctx: &Context, data_dir: Option<&Path>) -> Self {
        let wake = ctx.clone();
        let options = StoreOptions::new(format!("fontcraft {}", env!("CARGO_PKG_VERSION")));
        let dir = match data_dir {
            Some(base) => SuiteDir::at(base.join("themes")),
            None => SuiteDir::resolve(false),
        };
        let watch = SuiteWatch::open(&dir, options, move || wake.request_repaint());
        SuiteLook { client: SuiteClient::new(watch), defaults: defaults(), built_for: None, root: RootEnv::new() }
    }

    /// A suite kept in memory, for tests.
    #[cfg(test)]
    pub fn memory() -> Self {
        SuiteLook { client: SuiteClient::new(SuiteWatch::memory()), defaults: defaults(), built_for: None, root: RootEnv::new() }
    }

    /// The suite as the Appearance page reads it, with the changes on their way applied. A size
    /// set nobody chose shows as the app's own, which the window uses, rather than the page's
    /// fallback.
    pub fn view(&self) -> SuiteView {
        let mut view = self.client.view();
        view.shown.size = view.shown.size.or(Some(self.defaults.size));
        view
    }

    /// Sends the user's change to the suite; it shows in the window once the suite accepts it.
    pub fn change(&mut self, change: SelectionChange) {
        self.client.change(change);
    }

    /// This frame's root values, built again only when the selection or the OS's appearance moved.
    pub fn root(&mut self, ctx: &Context) -> &RootEnv {
        let changed = self.client.sync();
        let system = system_appearance(ctx);
        let stale = self.built_for.as_ref().is_none_or(|(_, generation)| *generation != system.generation);
        if changed || stale {
            let selection = self.client.shown().with_defaults(&self.defaults);
            if self.built_for.as_ref().is_none_or(|built| built != &(selection.clone(), system.generation)) {
                // The pair's slot for the mode shown; `System` with no answer from the OS is light, as in `RootEnv`.
                let shown = resolve_selection(&selection, system.appearance, Mode::Light, &self.defaults, None, &mut |id| self.client.theme(id));
                let mut root = if shown.theme.as_str() == DEFAULT_THEME
                    && let Some(def) = graphite()
                {
                    RootEnv::new().library_theme(Arc::clone(def))
                } else if shown.theme.is_builtin() {
                    RootEnv::new().theme(shown.theme)
                } else {
                    match self.client.theme(&shown.theme) {
                        Some(def) => RootEnv::new().library_theme(Arc::new(def)),
                        None => RootEnv::new(),
                    }
                };
                root.sizes = Arc::clone(app_sizes());
                root = root.mode(selection.mode).contrast(selection.contrast).density(selection.size).set(selection.set);
                root.text_size = selection.text_size;
                root.motion = selection.motion;
                self.root = root;
                self.built_for = Some((selection, system.generation));
            }
        }
        &self.root
    }
}

#[cfg(test)]
mod tests {
    use craft::theme::AppSizes;

    /// A path the framework doesn't know would be dropped silently at run time.
    #[test]
    fn size_overrides_parse() {
        assert!(AppSizes::parse(super::SIZES).is_ok());
    }
}

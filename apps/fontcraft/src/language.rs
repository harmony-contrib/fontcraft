//! The interface language: Automatic (the system's) or one of the languages the catalogs offer.
//! The Language menu (in the macOS app menu) and Settings › Appearance choose it through one
//! command, [`LANGUAGE_COMMAND`]; the choice is stored in `[interface] language`.

use std::sync::Arc;

use craft::i18n::{I18n, Lang};
use craft::menu::{LANGUAGE_COMMAND, LanguageChoice, LanguageLabels, LanguageMenu, Node, Platforms};
use craft::settings::SharedSettings;
use craft::ui::runtime::commands::{CommandRef, CommandState, CommandStates};

use crate::prefs::Prefs;

/// The stored choice that follows the system's language.
pub const AUTOMATIC: &str = "auto";

/// The user's choice of interface language, among the languages `i18n` offers.
pub struct Language {
    i18n: Arc<I18n>,
    choice: LanguageChoice,
    fallback: Option<Lang>,
}

impl Language {
    /// The choice `stored` names (`[interface] language`); a code the catalogs don't have is
    /// Automatic.
    #[cfg(test)]
    pub fn new(i18n: Arc<I18n>, stored: &str) -> Language {
        Self::new_with_fallback(i18n, stored, None)
    }

    /// Like [`Language::new`], using `fallback` (e.g. a host-reported BCP-47 locale on platforms
    /// without POSIX `LANG`) when `stored` is Automatic.
    pub fn new_with_fallback(i18n: Arc<I18n>, stored: &str, fallback: Option<&str>) -> Language {
        let choice = choice_of(&i18n, stored).unwrap_or(LanguageChoice::Automatic);
        let fallback_lang = fallback.and_then(|tag| resolve_tag(&i18n, tag));
        Language { i18n, choice, fallback: fallback_lang }
    }

    /// The language the choice means: the host fallback or the system's for Automatic.
    pub fn lang(&self) -> Lang {
        if self.choice == LanguageChoice::Automatic
            && let Some(lang) = self.fallback
        {
            return lang;
        }
        LanguageMenu::resolve(&self.choice, &self.i18n)
    }

    /// The choice as it is stored: [`AUTOMATIC`] or the language's code.
    pub fn stored(&self) -> &str {
        match &self.choice {
            LanguageChoice::Code(code) => code,
            _ => AUTOMATIC,
        }
    }

    /// The Language submenu. Only macOS shows it, in the app menu; Windows and Linux choose the
    /// language in Settings.
    pub fn submenu(&self, labels: &LanguageLabels) -> Node {
        LanguageMenu::from_i18n(&self.i18n, self.choice.clone()).submenu(labels).platforms(Platforms::MAC)
    }

    /// The choices Settings lists, as (stored value, label): Automatic, then each language in its
    /// own name, so a user who can't read the current language still finds theirs.
    pub fn options(&self, automatic: &str) -> Vec<(String, String)> {
        let languages = self.i18n.languages().into_iter().map(|lang| (self.i18n.code(lang).to_owned(), self.i18n.name(lang).to_owned()));
        std::iter::once((AUTOMATIC.to_owned(), automatic.to_owned())).chain(languages).collect()
    }

    /// Checks the command of the current choice and unchecks the others, in `states`.
    pub fn states(&self, states: &mut CommandStates) {
        for (code, _) in self.options("") {
            let on = code == self.stored();
            states.set(command(&code), CommandState::new().checked(on));
        }
    }

    /// Carries out a Language command: stores its choice in `settings` and returns the language
    /// it means. `None` when `command` is no Language command, names a language the catalogs
    /// don't have, or makes the choice already made.
    pub fn choose(&mut self, command: &CommandRef, settings: &SharedSettings<Prefs>) -> Option<Lang> {
        let choice = match LanguageChoice::from_command(command)? {
            LanguageChoice::Code(code) => {
                let Some(choice) = choice_of(&self.i18n, &code) else {
                    log::warn!("language: the catalogs have no language `{code}`");
                    return None;
                };
                choice
            }
            choice => choice,
        };
        if choice == self.choice {
            return None;
        }
        self.choice = choice;
        let stored = self.stored().to_owned();
        settings.lock().update(|prefs| prefs.interface.language = stored);
        Some(self.lang())
    }
}

/// The command that chooses `code`: [`AUTOMATIC`] or a language code.
pub fn command(code: &str) -> CommandRef {
    CommandRef::with_params(LANGUAGE_COMMAND, serde_json::json!({ "lang": code }))
}

/// Matches a host BCP-47 locale tag (`zh-CN`, `zh_Hans_CN`, `de-DE`) against `i18n`'s catalogs.
fn resolve_tag(i18n: &I18n, tag: &str) -> Option<Lang> {
    let normalized = tag.trim().replace('_', "-").to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    if let Some(lang) = i18n.from_code(&normalized) {
        return Some(lang);
    }
    let primary = normalized.split('-').next()?;
    if primary == "zh" {
        let traditional = normalized.contains("-hant") || normalized.contains("-tw") || normalized.contains("-hk") || normalized.contains("-mo");
        let preferred = if traditional { ["zh-tw", "zh-hant", "zh-cn", "zh"] } else { ["zh-cn", "zh-hans", "zh", "zh-tw"] };
        for code in preferred {
            if let Some(lang) = i18n.from_code(code) {
                return Some(lang);
            }
        }
    }
    i18n.from_code(primary)
}

/// The choice `stored` names, with the catalogs' spelling of its code; `None` for a code they
/// don't have.
fn choice_of(i18n: &I18n, stored: &str) -> Option<LanguageChoice> {
    if stored.eq_ignore_ascii_case(AUTOMATIC) {
        return Some(LanguageChoice::Automatic);
    }
    i18n.from_code(stored).map(|lang| LanguageChoice::Code(i18n.code(lang).to_owned()))
}

#[cfg(test)]
mod tests {
    use craft::settings::{Location, SettingsStore};

    use super::*;

    /// Catalogs with English and one translation, `de`.
    fn catalogs() -> Arc<I18n> {
        let german = "@id\tlanguage.name\tDeutsch".to_owned();
        let (i18n, problems) = I18n::from_owned([("de".to_owned(), String::new(), german)], &["de"]);
        assert!(problems.is_empty(), "{problems:?}");
        Arc::new(i18n)
    }

    fn checked(language: &Language) -> Vec<String> {
        let mut states = CommandStates::new();
        language.states(&mut states);
        let options = language.options("Automatic");
        options
            .into_iter()
            .filter(|(code, _)| states.get(&command(code)).and_then(CommandState::is_checked) == Some(true))
            .map(|(code, _)| code)
            .collect()
    }

    /// Choosing a language through its command switches to it, checks its row alone, and stores
    /// it, so the next launch opens in it; a code the catalogs lack changes nothing, and a stored
    /// one reads as Automatic.
    #[test]
    fn choosing_a_language_switches_to_it_and_the_next_launch_keeps_it() {
        let i18n = catalogs();
        let settings = SharedSettings::new(SettingsStore::<Prefs>::open(Location::Memory).0);
        let mut language = Language::new(Arc::clone(&i18n), &settings.lock().get().interface.language);
        assert_eq!(checked(&language), [AUTOMATIC], "Automatic is the choice until the user makes another");

        let german = i18n.from_code("de").expect("the catalogs offer German");
        assert_eq!(language.choose(&command("DE"), &settings), Some(german), "the command switches to German");
        assert_eq!(checked(&language), ["de"], "German alone is checked");
        let stored = settings.lock().get().interface.language.clone();
        assert_eq!(Language::new(Arc::clone(&i18n), &stored).lang(), german, "the next launch opens in German");

        assert_eq!(language.choose(&command("xx"), &settings), None, "a language the catalogs lack is refused");
        assert_eq!(settings.lock().get().interface.language, stored, "and leaves the stored choice alone");
        assert_eq!(Language::new(i18n, "xx").stored(), AUTOMATIC, "a stored language the catalogs lack reads as Automatic");
    }
}

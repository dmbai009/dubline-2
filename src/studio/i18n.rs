//! Interface strings shared with the original Dubline locale catalogs.
use super::layout::Locale;
use std::collections::HashMap;
use std::sync::OnceLock;

type Catalog = HashMap<String, String>;

fn catalogs() -> &'static [Catalog; 3] {
    static CATALOGS: OnceLock<[Catalog; 3]> = OnceLock::new();
    CATALOGS.get_or_init(|| {
        let parse = |json: &str| serde_json::from_str::<Catalog>(json).unwrap_or_default();
        [
            parse(include_str!("../../assets/locale/en.json")),
            parse(include_str!("../../assets/locale/ru.json")),
            parse(include_str!("../../assets/locale/uk.json")),
        ]
    })
}

impl Locale {
    fn catalog(self) -> &'static Catalog {
        let [en, ru, uk] = catalogs();
        match self {
            Self::English => en,
            Self::Russian => ru,
            Self::Ukrainian => uk,
        }
    }

    /// Looks up a catalog key, falling back to English and then to the key itself.
    pub(crate) fn tr(self, key: &str) -> &'static str {
        if let Some(text) = self.catalog().get(key) {
            return text;
        }
        if let Some(text) = catalogs()[0].get(key) {
            return text;
        }
        Box::leak(key.to_owned().into_boxed_str())
    }

    /// Looks up a catalog key and substitutes `{name}` parameters.
    pub(crate) fn tf(self, key: &str, params: &[(&str, &dyn std::fmt::Display)]) -> String {
        let mut text = self.tr(key).to_owned();
        for (name, value) in params {
            text = text.replace(&format!("{{{name}}}"), &value.to_string());
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_cover_every_english_key() {
        let [en, ru, uk] = catalogs();
        assert!(en.len() > 1000);
        for key in en.keys() {
            assert!(ru.contains_key(key) && uk.contains_key(key), "{key}");
        }
    }

    #[test]
    fn parameters_are_substituted() {
        assert_eq!(
            Locale::English.tf("preset.bulk.title", &[("n", &2), ("total", &5)]),
            "Preset for 2 of 5 selected lines"
        );
        assert_eq!(Locale::Russian.tr("theme.midnight"), "Полночь");
    }
}

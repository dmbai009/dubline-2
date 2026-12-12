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
        // Unknown keys are shown as is; each is allocated once.
        static MISSING: OnceLock<std::sync::Mutex<HashMap<String, &'static str>>> = OnceLock::new();
        let mut missing = MISSING.get_or_init(Default::default).lock().unwrap_or_else(|error| error.into_inner());
        missing.entry(key.to_owned()).or_insert_with(|| Box::leak(key.to_owned().into_boxed_str()))
    }

    /// The name of an ISO 639 language code in this interface language (`languageName`).
    pub(crate) fn language_name(self, code: &str) -> String {
        const NAMES: &[(&[&str], [&str; 3])] = &[
            (&["en", "eng"], ["English", "Английский", "Англійська"]),
            (&["ru", "rus"], ["Russian", "Русский", "Російська"]),
            (&["uk", "ukr"], ["Ukrainian", "Украинский", "Українська"]),
            (&["ja", "jpn"], ["Japanese", "Японский", "Японська"]),
            (&["ko", "kor"], ["Korean", "Корейский", "Корейська"]),
            (&["zh", "zho", "chi"], ["Chinese", "Китайский", "Китайська"]),
            (&["de", "deu", "ger"], ["German", "Немецкий", "Німецька"]),
            (&["fr", "fra", "fre"], ["French", "Французский", "Французька"]),
            (&["es", "spa"], ["Spanish", "Испанский", "Іспанська"]),
            (&["it", "ita"], ["Italian", "Итальянский", "Італійська"]),
            (&["pt", "por"], ["Portuguese", "Португальский", "Португальська"]),
            (&["pl", "pol"], ["Polish", "Польский", "Польська"]),
            (&["tr", "tur"], ["Turkish", "Турецкий", "Турецька"]),
            (&["ar", "ara"], ["Arabic", "Арабский", "Арабська"]),
            (&["hi", "hin"], ["Hindi", "Хинди", "Гінді"]),
            (&["nl", "nld", "dut"], ["Dutch", "Нидерландский", "Нідерландська"]),
            (&["sv", "swe"], ["Swedish", "Шведский", "Шведська"]),
            (&["no", "nor", "nob"], ["Norwegian", "Норвежский", "Норвезька"]),
            (&["da", "dan"], ["Danish", "Датский", "Данська"]),
            (&["fi", "fin"], ["Finnish", "Финский", "Фінська"]),
            (&["cs", "ces", "cze"], ["Czech", "Чешский", "Чеська"]),
            (&["hu", "hun"], ["Hungarian", "Венгерский", "Угорська"]),
            (&["el", "ell", "gre"], ["Greek", "Греческий", "Грецька"]),
            (&["he", "heb"], ["Hebrew", "Иврит", "Іврит"]),
            (&["th", "tha"], ["Thai", "Тайский", "Тайська"]),
            (&["vi", "vie"], ["Vietnamese", "Вьетнамский", "Вʼєтнамська"]),
            (&["id", "ind"], ["Indonesian", "Индонезийский", "Індонезійська"]),
            (&["kk", "kaz"], ["Kazakh", "Казахский", "Казахська"]),
            (&["be", "bel"], ["Belarusian", "Белорусский", "Білоруська"]),
        ];
        let code = code.trim().to_ascii_lowercase();
        if code.is_empty() || code == "und" {
            return String::new();
        }
        let base = code.split(['-', '_']).next().unwrap_or_default();
        let column = match self {
            Self::English => 0,
            Self::Russian => 1,
            Self::Ukrainian => 2,
        };
        NAMES
            .iter()
            .find(|(codes, _)| codes.contains(&base))
            .map_or_else(|| code.to_uppercase(), |(_, names)| names[column].to_owned())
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

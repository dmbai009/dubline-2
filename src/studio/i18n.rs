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

    /// Looks up a catalog key, falling back to English.
    fn lookup(self, key: &str) -> Option<&'static str> {
        self.catalog().get(key).or_else(|| catalogs()[0].get(key)).map(String::as_str)
    }

    /// Looks up a catalog key, falling back to English and then to the key itself.
    pub(crate) fn tr(self, key: &str) -> &'static str {
        if let Some(text) = self.lookup(key) {
            return text;
        }
        // Unknown keys are shown as is; each is allocated once.
        static MISSING: OnceLock<std::sync::Mutex<HashMap<String, &'static str>>> = OnceLock::new();
        let mut missing = MISSING.get_or_init(Default::default).lock().unwrap_or_else(|error| error.into_inner());
        missing.entry(key.to_owned()).or_insert_with(|| Box::leak(key.to_owned().into_boxed_str()))
    }

    /// Translates `text` when it is a catalog key and keeps it otherwise: for messages that
    /// are either a key or already written out, such as a file path or an error.
    pub(crate) fn tr_or(self, text: &str) -> &str {
        self.lookup(text).unwrap_or(text)
    }

    /// The name of an ISO 639 language code in this interface language (`languageName`).
    pub(crate) fn language_name(self, code: &str) -> String {
        // Codes that share a name; each name is `languageName.<first code>` in the catalogs.
        const CODES: &[&[&str]] = &[
            &["en", "eng"],
            &["ru", "rus"],
            &["uk", "ukr"],
            &["ja", "jpn"],
            &["ko", "kor"],
            &["zh", "zho", "chi"],
            &["de", "deu", "ger"],
            &["fr", "fra", "fre"],
            &["es", "spa"],
            &["it", "ita"],
            &["pt", "por"],
            &["pl", "pol"],
            &["tr", "tur"],
            &["ar", "ara"],
            &["hi", "hin"],
            &["nl", "nld", "dut"],
            &["sv", "swe"],
            &["no", "nor", "nob"],
            &["da", "dan"],
            &["fi", "fin"],
            &["cs", "ces", "cze"],
            &["hu", "hun"],
            &["el", "ell", "gre"],
            &["he", "heb"],
            &["th", "tha"],
            &["vi", "vie"],
            &["id", "ind"],
            &["kk", "kaz"],
            &["be", "bel"],
        ];
        let code = code.trim().to_ascii_lowercase();
        if code.is_empty() || code == "und" {
            return String::new();
        }
        let base = code.split(['-', '_']).next().unwrap_or_default();
        CODES
            .iter()
            .find(|codes| codes.contains(&base))
            .map_or_else(|| code.to_uppercase(), |codes| self.tr(&format!("languageName.{}", codes[0])).to_owned())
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
    use std::collections::BTreeSet;
    use std::path::Path;

    /// Literals that look like keys but are not.
    const NOT_KEYS: &[&str] = &["settings.json", "timeline.tsv", "studio.rs"];

    /// The interface sources: `src/studio.rs` and everything under `src/studio`.
    fn sources() -> Vec<(String, String)> {
        fn walk(path: &Path, found: &mut Vec<(String, String)>) {
            if path.is_dir() {
                for entry in std::fs::read_dir(path).unwrap().flatten() {
                    walk(&entry.path(), found);
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push((path.display().to_string(), std::fs::read_to_string(path).unwrap()));
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        walk(&root.join("studio.rs"), &mut found);
        walk(&root.join("studio"), &mut found);
        assert!(found.len() > 10);
        found
    }

    /// The string literals of a source file.
    fn literals(source: &str) -> Vec<&str> {
        let mut found = Vec::new();
        let bytes = source.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                // A quote character literal: `'"'`.
                b'\'' if bytes.get(index + 1) == Some(&b'"') && bytes.get(index + 2) == Some(&b'\'') => index += 3,
                b'"' => {
                    let start = index + 1;
                    index = start;
                    while index < bytes.len() && bytes[index] != b'"' {
                        index += if bytes[index] == b'\\' { 2 } else { 1 };
                    }
                    found.push(&source[start..index.min(source.len())]);
                    index += 1;
                }
                _ => index += 1,
            }
        }
        found
    }

    fn key_like(text: &str, namespaces: &BTreeSet<&str>) -> bool {
        text.contains('.')
            && text.starts_with(|first: char| first.is_ascii_lowercase())
            && text.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric()))
            && namespaces.contains(text.split('.').next().unwrap_or_default())
            && !NOT_KEYS.contains(&text)
    }

    #[test]
    fn the_catalogs_share_one_key_set() {
        let [en, ru, uk] = catalogs();
        assert!(en.len() > 1000);
        for (name, other) in [("ru", ru), ("uk", uk)] {
            let missing: Vec<_> = en.keys().filter(|key| !other.contains_key(*key)).collect();
            let extra: Vec<_> = other.keys().filter(|key| !en.contains_key(*key)).collect();
            assert!(missing.is_empty() && extra.is_empty(), "{name}: missing {missing:?}, extra {extra:?}");
        }
    }

    #[test]
    fn every_key_in_the_code_is_in_the_catalogs() {
        let [en, ru, uk] = catalogs();
        let namespaces: BTreeSet<&str> = en.keys().filter_map(|key| key.split_once('.')).map(|(namespace, _)| namespace).collect();
        let mut missing = BTreeSet::new();
        for (path, source) in sources() {
            // Literal arguments of the lookups, whatever they look like.
            for call in ["tr(\"", "tf(\"", "status(\"", "begin(\""] {
                for (at, _) in source.match_indices(call) {
                    let rest = &source[at + call.len()..];
                    let key = &rest[..rest.find('"').unwrap_or(rest.len())];
                    missing.insert((path.clone(), key.to_owned()));
                }
            }
            // Keys kept in constants, arrays and match arms.
            for text in literals(&source).into_iter().filter(|text| key_like(text, &namespaces)) {
                missing.insert((path.clone(), text.to_owned()));
            }
        }
        assert!(missing.len() > 500, "The scan finds the keys");
        missing.retain(|(_, key)| ![en, ru, uk].iter().all(|catalog| catalog.contains_key(key)));
        assert!(missing.is_empty(), "Keys missing from the catalogs: {missing:?}");
    }

    #[test]
    fn unknown_keys_and_texts_fall_back() {
        let unknown = ["no", "such", "key"].join(".");
        assert_eq!(Locale::Russian.tr(&unknown), unknown);
        assert_eq!(Locale::Russian.tr_or("C:/Saved/Take.wav"), "C:/Saved/Take.wav");
        assert_eq!(Locale::Ukrainian.tr_or("status.roomOpen"), Locale::Ukrainian.tr("status.roomOpen"));
    }

    #[test]
    fn language_names_come_from_the_catalogs() {
        assert_eq!(Locale::English.language_name("jpn"), "Japanese");
        assert_eq!(Locale::Russian.language_name("de-AT"), "Немецкий");
        assert_eq!(Locale::Ukrainian.language_name("zz"), "ZZ");
        assert_eq!(Locale::English.language_name("und"), "");
        for code in ["en", "ru", "uk", "ja", "ko", "zh", "de", "fr", "es", "it", "pt", "pl", "tr", "ar", "hi", "nl", "sv", "no", "da", "fi", "cs", "hu", "el", "he", "th", "vi", "id", "kk", "be"] {
            for locale in [Locale::English, Locale::Russian, Locale::Ukrainian] {
                assert!(locale.lookup(&format!("languageName.{code}")).is_some(), "{code}");
            }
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

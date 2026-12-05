//! Language identifiers shared by speech adapters and the desktop pickers.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    pub native_name: &'static str,
}

impl Language {
    pub fn from_code_or_name(value: &str) -> Option<Self> {
        let value = value.trim();
        let value = match value {
            "jv" => "jw",
            "iw" => "he",
            "myanmar" => "my",
            "nynorsk" => "nn",
            "haitian" => "ht",
            _ => value,
        };
        ALL.iter().copied().find(|language| {
            value.eq_ignore_ascii_case(language.code) || value.eq_ignore_ascii_case(language.name)
        })
    }

    pub const ENGLISH: Self = entry("en", "English", "English");
    pub const FRENCH: Self = entry("fr", "French", "français");
}

const fn entry(code: &'static str, name: &'static str, native_name: &'static str) -> Language {
    Language {
        code,
        name,
        native_name,
    }
}

/// Codes follow the bundled whisper.cpp language table, including its legacy `jw`.
pub const ALL: &[Language] = &[
    Language::ENGLISH,
    entry("zh", "Chinese", "中文"),
    entry("de", "German", "Deutsch"),
    entry("es", "Spanish", "español"),
    entry("ru", "Russian", "русский"),
    entry("ko", "Korean", "한국어"),
    Language::FRENCH,
    entry("ja", "Japanese", "日本語"),
    entry("pt", "Portuguese", "português"),
    entry("tr", "Turkish", "Türkçe"),
    entry("pl", "Polish", "polski"),
    entry("ca", "Catalan", "català"),
    entry("nl", "Dutch", "Nederlands"),
    entry("ar", "Arabic", "العربية"),
    entry("sv", "Swedish", "svenska"),
    entry("it", "Italian", "italiano"),
    entry("id", "Indonesian", "Indonesia"),
    entry("hi", "Hindi", "हिन्दी"),
    entry("fi", "Finnish", "suomi"),
    entry("vi", "Vietnamese", "Tiếng Việt"),
    entry("he", "Hebrew", "עברית"),
    entry("uk", "Ukrainian", "українська"),
    entry("el", "Greek", "Ελληνικά"),
    entry("ms", "Malay", "Melayu"),
    entry("cs", "Czech", "čeština"),
    entry("ro", "Romanian", "română"),
    entry("da", "Danish", "dansk"),
    entry("hu", "Hungarian", "magyar"),
    entry("ta", "Tamil", "தமிழ்"),
    entry("no", "Norwegian", "norsk bokmål"),
    entry("th", "Thai", "ไทย"),
    entry("ur", "Urdu", "اردو"),
    entry("hr", "Croatian", "hrvatski"),
    entry("bg", "Bulgarian", "български"),
    entry("lt", "Lithuanian", "lietuvių"),
    entry("la", "Latin", "Latina"),
    entry("mi", "Maori", "Māori"),
    entry("ml", "Malayalam", "മലയാളം"),
    entry("cy", "Welsh", "Cymraeg"),
    entry("sk", "Slovak", "slovenčina"),
    entry("te", "Telugu", "తెలుగు"),
    entry("fa", "Persian", "فارسی"),
    entry("lv", "Latvian", "latviešu"),
    entry("bn", "Bengali", "বাংলা"),
    entry("sr", "Serbian", "српски"),
    entry("az", "Azerbaijani", "azərbaycan"),
    entry("sl", "Slovenian", "slovenščina"),
    entry("kn", "Kannada", "ಕನ್ನಡ"),
    entry("et", "Estonian", "eesti"),
    entry("mk", "Macedonian", "македонски"),
    entry("br", "Breton", "brezhoneg"),
    entry("eu", "Basque", "euskara"),
    entry("is", "Icelandic", "íslenska"),
    entry("hy", "Armenian", "հայերեն"),
    entry("ne", "Nepali", "नेपाली"),
    entry("mn", "Mongolian", "монгол"),
    entry("bs", "Bosnian", "bosanski"),
    entry("kk", "Kazakh", "қазақ тілі"),
    entry("sq", "Albanian", "shqip"),
    entry("sw", "Swahili", "Kiswahili"),
    entry("gl", "Galician", "galego"),
    entry("mr", "Marathi", "मराठी"),
    entry("pa", "Punjabi", "ਪੰਜਾਬੀ"),
    entry("si", "Sinhala", "සිංහල"),
    entry("km", "Khmer", "ខ្មែរ"),
    entry("sn", "Shona", "chiShona"),
    entry("yo", "Yoruba", "Èdè Yorùbá"),
    entry("so", "Somali", "Soomaali"),
    entry("af", "Afrikaans", "Afrikaans"),
    entry("oc", "Occitan", "occitan"),
    entry("ka", "Georgian", "ქართული"),
    entry("be", "Belarusian", "беларуская"),
    entry("tg", "Tajik", "тоҷикӣ"),
    entry("sd", "Sindhi", "سنڌي"),
    entry("gu", "Gujarati", "ગુજરાતી"),
    entry("am", "Amharic", "አማርኛ"),
    entry("yi", "Yiddish", "ייִדיש"),
    entry("lo", "Lao", "ລາວ"),
    entry("uz", "Uzbek", "o‘zbek"),
    entry("fo", "Faroese", "føroyskt"),
    entry("ht", "Haitian Creole", "Kreyòl Ayisyen"),
    entry("ps", "Pashto", "پښتو"),
    entry("tk", "Turkmen", "türkmen dili"),
    entry("nn", "Norwegian Nynorsk", "norsk nynorsk"),
    entry("mt", "Maltese", "Malti"),
    entry("sa", "Sanskrit", "संस्कृत भाषा"),
    entry("lb", "Luxembourgish", "Lëtzebuergesch"),
    entry("my", "Burmese", "မြန်မာ"),
    entry("bo", "Tibetan", "བོད་སྐད་"),
    entry("tl", "Tagalog", "Filipino"),
    entry("mg", "Malagasy", "Malagasy"),
    entry("as", "Assamese", "অসমীয়া"),
    entry("tt", "Tatar", "татар"),
    entry("haw", "Hawaiian", "ʻŌlelo Hawaiʻi"),
    entry("ln", "Lingala", "lingála"),
    entry("ha", "Hausa", "Hausa"),
    entry("ba", "Bashkir", "башҡорт"),
    entry("jw", "Javanese", "Jawa"),
    entry("su", "Sundanese", "Basa Sunda"),
    entry("yue", "Cantonese", "粵語"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_codes_and_names_round_trip() {
        let codes: std::collections::BTreeSet<_> =
            ALL.iter().map(|language| language.code).collect();
        assert_eq!(codes.len(), 100);
        for &language in ALL {
            assert_eq!(Language::from_code_or_name(language.code), Some(language));
            assert_eq!(Language::from_code_or_name(language.name), Some(language));
        }
        assert_eq!(
            Language::from_code_or_name("Cantonese").unwrap().code,
            "yue"
        );
        assert_eq!(Language::from_code_or_name("jv").unwrap().code, "jw");
        assert!(Language::from_code_or_name("mixed").is_none());
    }
}

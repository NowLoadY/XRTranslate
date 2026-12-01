use eframe::egui;

/// Returns the representative flag icon for a language tag.
pub fn language_flag_image(code: &str) -> egui::ImageSource<'static> {
    flag_for_language(code).1
}

/// One badge per country, with every represented language available on hover.
pub fn language_flags(ui: &mut egui::Ui, language: crate::i18n::UiLanguage, codes: &[&str]) {
    let mut groups: Vec<(&str, egui::ImageSource<'static>, Vec<&str>)> = Vec::new();
    for code in codes {
        let (country, source) = flag_for_language(code);
        let label_code = if code.eq_ignore_ascii_case("tl") {
            "fil"
        } else {
            code
        };
        let label = crate::language_label(language, label_code);
        if let Some((_, _, labels)) = groups.iter_mut().find(|(key, _, _)| *key == country) {
            if !labels.contains(&label) {
                labels.push(label);
            }
        } else {
            groups.push((country, source, vec![label]));
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        for (_, source, labels) in groups {
            let label = labels.join(" · ");
            ui.add(
                egui::Image::new(source)
                    .fit_to_exact_size(egui::vec2(30.0, 30.0))
                    .alt_text(&label),
            )
            .on_hover_text(label);
        }
    });
}

fn flag_for_language(code: &str) -> (&'static str, egui::ImageSource<'static>) {
    let code = code.replace('_', "-").to_ascii_lowercase();
    let mut parts = code.split('-');
    let base = parts.next().unwrap_or_default();
    // An explicit region wins over the language's usual representative flag.
    for region in parts.filter(|part| part.len() == 2) {
        if let Some(flag) = country_flag(region) {
            return flag;
        }
    }
    let country = match base {
        "af" => "za",
        "am" => "et",
        "ar" => "eg",
        "as" | "gu" | "hi" | "kn" | "ml" | "mr" | "or" | "pa" | "sa" | "ta" | "te" => "in",
        "az" => "az",
        "ba" | "ru" | "tt" => "ru",
        "be" => "by",
        "bg" => "bg",
        "bn" => "bd",
        "bo" | "ug" | "yue" | "zh" => "cn",
        "ca" | "es" | "eu" | "gl" => "es",
        "ceb" | "fil" | "tl" | "war" => "ph",
        "ckb" | "ku" => "iq",
        "cs" => "cz",
        "cy" | "en" | "gd" => "gb",
        "da" => "dk",
        "de" => "de",
        "el" => "gr",
        "eo" => "globe",
        "et" => "ee",
        "fa" => "ir",
        "fi" => "fi",
        "fr" => "fr",
        "ga" => "ie",
        "he" | "yi" => "il",
        "hr" => "hr",
        "ht" => "ht",
        "hu" => "hu",
        "hy" => "am",
        "id" | "jv" | "su" => "id",
        "is" => "is",
        "it" => "it",
        "ja" => "jp",
        "ka" => "ge",
        "kk" => "kz",
        "km" => "kh",
        "ko" => "kr",
        "ky" => "kg",
        "lb" => "lu",
        "lo" => "la",
        "lt" => "lt",
        "lv" => "lv",
        "mg" => "mg",
        "mk" => "mk",
        "mn" => "mn",
        "ms" => "my",
        "mt" => "mt",
        "my" => "mm",
        "nb" | "nn" | "no" => "no",
        "ne" => "np",
        "nl" => "nl",
        "pl" => "pl",
        "ps" => "af",
        "pt" => "pt",
        "ro" => "ro",
        "sd" | "ur" => "pk",
        "si" => "lk",
        "sk" => "sk",
        "sl" => "si",
        "so" => "so",
        "sq" => "al",
        "sr" => "rs",
        "sv" => "se",
        "sw" => "tz",
        "tg" => "tj",
        "th" => "th",
        "tk" => "tm",
        "tr" => "tr",
        "uk" => "ua",
        "uz" => "uz",
        "vi" => "vn",
        _ => "globe",
    };
    country_flag(country).unwrap_or_else(|| {
        (
            "globe",
            egui::include_image!("../../../../../assets/icons/flags/globe.svg"),
        )
    })
}

fn country_flag(country: &str) -> Option<(&'static str, egui::ImageSource<'static>)> {
    macro_rules! flags {
        ($($code:literal),+ $(,)?) => {
            match country {
                $($code => Some(($code, egui::include_image!(concat!(
                    "../../../../../assets/icons/flags/", $code, ".svg"
                )))),)+
                _ => None,
            }
        };
    }
    flags!(
        "af", "al", "am", "az", "bd", "bg", "br", "by", "cn", "cz", "de", "dk", "ee", "eg", "es",
        "et", "fi", "fr", "gb", "ge", "gr", "hk", "hr", "ht", "hu", "id", "ie", "il", "in", "iq",
        "ir", "is", "it", "jp", "kg", "kh", "kr", "kz", "la", "lk", "lt", "lu", "lv", "mg", "mk",
        "mm", "mn", "mt", "my", "nl", "no", "np", "ph", "pk", "pl", "pt", "ro", "rs", "ru", "se",
        "si", "sk", "so", "th", "tj", "tm", "tr", "tw", "tz", "ua", "us", "uz", "vn", "za",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::UiLanguage;
    use xrtranslate_engine::language::LANGUAGES;

    #[test]
    fn every_registered_language_has_flag_and_localized_label() {
        for language in LANGUAGES {
            let (country, _) = flag_for_language(language.code());
            if language.code() == "eo" {
                assert_eq!(country, "globe");
            } else {
                assert_ne!(
                    country,
                    "globe",
                    "missing flag mapping for language {} ({})",
                    language.code(),
                    language.name()
                );
            }
            for ui_lang in UiLanguage::ALL {
                let label = crate::language_label(ui_lang, language.code());
                assert_ne!(
                    label,
                    crate::i18n::tr(ui_lang, "Unknown language"),
                    "missing label for {} in {ui_lang:?}",
                    language.code()
                );
            }
        }
    }
}

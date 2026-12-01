use xrtranslate_prompt::TranslationPromptProfile;

use super::{TranslationProfile, output::clean_openai_compatible};

pub(super) static PROFILE: TranslationProfile = TranslationProfile {
    target: TranslationPromptProfile::ChatMessages.target(),
    graph: super::configured_graph,
    custom_build: None,
    temperature: 0.7,
    apply_sampling: |_, _| {},
    clean_output: clean_openai_compatible,
};

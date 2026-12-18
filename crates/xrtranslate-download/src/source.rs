//! Download-source routing shared by all artifact installers.
//!
//! - `DownloadSource::Official`: strictly uses the original upstream URL.
//! - `DownloadSource::Mirror(MirrorRegion::ChinaMainland)`: prioritizes the
//!   dedicated ModelScope CDN mirror (`modelscope.cn`) for synced artifacts,
//!   then Mainland China public mirrors (`hf-mirror.com`, multi-node GitHub
//!   proxies, CN PyPI mirrors), and finally falls back to the official URL.
//! - `DownloadSource::Mirror(MirrorRegion::Global)`: prioritizes international
//!   edge mirrors (such as `cdn.jsdelivr.net` for raw GitHub assets and global
//!   alternate mirrors) without routing overseas users through China-only nodes,
//!   falling back to the official URL.

use std::borrow::Cow;

pub const DEFAULT_CHINA_MODELSCOPE_REPO: &str = "NowLoadYCN/XRTranslate-Mirror";

const CN_GITHUB_PROXIES: &[&str] = &[
    "https://gh-proxy.com/",
    "https://ghfast.top/",
    "https://mirror.ghproxy.com/",
];

const CN_PYPI_PACKAGE_MIRRORS: &[&str] = &[
    "https://pypi.tuna.tsinghua.edu.cn/packages/",
    "https://mirrors.aliyun.com/pypi/packages/",
];

/// Regional profile selected when mirror routing is enabled.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MirrorRegion {
    #[default]
    Global,
    ChinaMainland,
}

/// User-selected route for an immutable artifact download.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DownloadSource {
    #[default]
    Official,
    Mirror(MirrorRegion),
}

impl DownloadSource {
    #[must_use]
    pub const fn from_mirror_enabled(enabled: bool) -> Self {
        Self::from_mirror_and_region(enabled, MirrorRegion::Global)
    }

    #[must_use]
    pub const fn from_mirror_and_region(enabled: bool, region: MirrorRegion) -> Self {
        if enabled {
            Self::Mirror(region)
        } else {
            Self::Official
        }
    }

    #[must_use]
    pub const fn is_mirror(self) -> bool {
        matches!(self, Self::Mirror(_))
    }

    /// Returns whether mirror routing offers at least one alternate URL for this artifact.
    #[must_use]
    pub fn has_alternate_for(
        region: MirrorRegion,
        official_url: &str,
        mirror_path: Option<&str>,
        china_modelscope_repo: &str,
    ) -> bool {
        let candidates = Self::Mirror(region).resolve_candidates(
            official_url,
            mirror_path,
            china_modelscope_repo,
        );
        candidates.iter().any(|url| url != official_url)
    }

    /// Resolves the primary URL for a single-URL caller.
    pub fn resolve<'a>(self, official_url: &'a str) -> Cow<'a, str> {
        if self == Self::Official {
            return Cow::Borrowed(official_url);
        }
        let candidates =
            self.resolve_candidates(official_url, None, DEFAULT_CHINA_MODELSCOPE_REPO);
        match candidates.into_iter().next() {
            Some(first) if first != official_url => Cow::Owned(first),
            _ => Cow::Borrowed(official_url),
        }
    }

    /// Resolves ordered candidate URLs to try for an immutable artifact download.
    ///
    /// - `Official` strictly returns `[official_url]`.
    /// - `Mirror(region)` returns regional mirror candidates followed by
    ///   `official_url` as the final fallback.
    #[must_use]
    pub fn resolve_candidates(
        self,
        official_url: &str,
        mirror_path: Option<&str>,
        china_modelscope_repo: &str,
    ) -> Vec<String> {
        let Self::Mirror(region) = self else {
            return vec![official_url.to_owned()];
        };

        let mut candidates = Vec::new();
        let mut push_unique = |url: String| {
            if !url.is_empty() && !candidates.iter().any(|existing| existing == &url) {
                candidates.push(url);
            }
        };

        match region {
            MirrorRegion::ChinaMainland => {
                // Priority 1: Dedicated ModelScope (Alibaba Cloud CN CDN) mirror repository.
                let repo = china_modelscope_repo.trim().trim_matches('/');
                if !repo.is_empty()
                    && let Some(path) = mirror_path
                        .map(|value| value.trim().trim_start_matches('/'))
                        .filter(|value| !value.is_empty())
                {
                    push_unique(format!(
                        "https://modelscope.cn/models/{repo}/resolve/master/{path}"
                    ));
                }

                // Priority 2: Mainland China public mirrors.
                if let Some(path) = official_url.strip_prefix("https://huggingface.co/") {
                    push_unique(format!("https://hf-mirror.com/{path}"));
                } else if official_url.starts_with("https://raw.githubusercontent.com/") {
                    for proxy in CN_GITHUB_PROXIES {
                        push_unique(format!("{proxy}{official_url}"));
                    }
                    if let Some(jsdelivr) = raw_github_to_jsdelivr(official_url) {
                        push_unique(jsdelivr);
                    }
                } else if official_url.starts_with("https://github.com/") {
                    for proxy in CN_GITHUB_PROXIES {
                        push_unique(format!("{proxy}{official_url}"));
                    }
                } else if let Some(rest) =
                    official_url.strip_prefix("https://files.pythonhosted.org/packages/")
                {
                    for mirror in CN_PYPI_PACKAGE_MIRRORS {
                        push_unique(format!("{mirror}{rest}"));
                    }
                }

                // Priority 3: Official fallback so a mirror outage never dead-ends downloads.
                push_unique(official_url.to_owned());
            }
            MirrorRegion::Global => {
                // International-friendly alternate mirrors (never routes overseas users to CN-only nodes).
                if let Some(jsdelivr) = raw_github_to_jsdelivr(official_url) {
                    push_unique(jsdelivr);
                } else if let Some(path) = official_url.strip_prefix("https://huggingface.co/") {
                    push_unique(format!("https://hf-mirror.com/{path}"));
                } else if official_url.starts_with("https://github.com/") {
                    push_unique(format!("https://gh-proxy.com/{official_url}"));
                }
                push_unique(official_url.to_owned());
            }
        }

        candidates
    }
}

fn raw_github_to_jsdelivr(official_url: &str) -> Option<String> {
    let rest = official_url.strip_prefix("https://raw.githubusercontent.com/")?;
    let mut parts = rest.splitn(4, '/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    let git_ref = parts.next()?.trim();
    let file_path = parts.next()?.trim_start_matches('/');
    if owner.is_empty() || repo.is_empty() || git_ref.is_empty() || file_path.is_empty() {
        return None;
    }
    Some(format!(
        "https://cdn.jsdelivr.net/gh/{owner}/{repo}@{git_ref}/{file_path}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_source_never_rewrites_urls() {
        let candidates = DownloadSource::Official.resolve_candidates(
            "https://huggingface.co/org/model/resolve/rev/file",
            Some("models/test/file"),
            DEFAULT_CHINA_MODELSCOPE_REPO,
        );
        assert_eq!(
            candidates,
            vec!["https://huggingface.co/org/model/resolve/rev/file"]
        );
    }

    #[test]
    fn china_mirror_prioritizes_modelscope_then_cn_mirrors_then_official() {
        let hf = DownloadSource::Mirror(MirrorRegion::ChinaMainland).resolve_candidates(
            "https://huggingface.co/org/model/resolve/rev/model.gguf",
            Some("models/demo/model.gguf"),
            "NowLoadYCN/XRTranslate-Mirror",
        );
        assert_eq!(
            hf,
            vec![
                "https://modelscope.cn/models/NowLoadYCN/XRTranslate-Mirror/resolve/master/models/demo/model.gguf",
                "https://hf-mirror.com/org/model/resolve/rev/model.gguf",
                "https://huggingface.co/org/model/resolve/rev/model.gguf",
            ]
        );

        let gh = DownloadSource::Mirror(MirrorRegion::ChinaMainland).resolve_candidates(
            "https://github.com/ggml-org/llama.cpp/releases/download/b1/llama.zip",
            Some("runtime/llama.zip"),
            "NowLoadYCN/XRTranslate-Mirror",
        );
        assert_eq!(
            gh[0],
            "https://modelscope.cn/models/NowLoadYCN/XRTranslate-Mirror/resolve/master/runtime/llama.zip"
        );
        assert_eq!(
            gh[1],
            "https://gh-proxy.com/https://github.com/ggml-org/llama.cpp/releases/download/b1/llama.zip"
        );
        assert_eq!(
            gh[2],
            "https://ghfast.top/https://github.com/ggml-org/llama.cpp/releases/download/b1/llama.zip"
        );
        assert_eq!(
            gh.last().unwrap(),
            "https://github.com/ggml-org/llama.cpp/releases/download/b1/llama.zip"
        );

        let pypi = DownloadSource::Mirror(MirrorRegion::ChinaMainland).resolve_candidates(
            "https://files.pythonhosted.org/packages/ab/cd/pkg.whl",
            None,
            "NowLoadY/XRTranslate-Mirror",
        );
        assert_eq!(
            pypi,
            vec![
                "https://pypi.tuna.tsinghua.edu.cn/packages/ab/cd/pkg.whl",
                "https://mirrors.aliyun.com/pypi/packages/ab/cd/pkg.whl",
                "https://files.pythonhosted.org/packages/ab/cd/pkg.whl",
            ]
        );
    }

    #[test]
    fn global_mirror_uses_international_cdn_and_skips_china_only_hosts() {
        let raw = DownloadSource::Mirror(MirrorRegion::Global).resolve_candidates(
            "https://raw.githubusercontent.com/snakers4/silero-vad/v6.2.1/src/silero_vad/data/silero_vad.onnx",
            Some("runtime/silero_vad.onnx"),
            "NowLoadY/XRTranslate-Mirror",
        );
        assert_eq!(
            raw,
            vec![
                "https://cdn.jsdelivr.net/gh/snakers4/silero-vad@v6.2.1/src/silero_vad/data/silero_vad.onnx",
                "https://raw.githubusercontent.com/snakers4/silero-vad/v6.2.1/src/silero_vad/data/silero_vad.onnx",
            ]
        );
        assert!(!raw.iter().any(|url| url.contains("modelscope.cn")));
    }
}

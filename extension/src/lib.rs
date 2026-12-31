use std::fs;

use zed_extension_api::{
    self as zed, Architecture, DownloadedFileType, GithubRelease, GithubReleaseOptions,
    LanguageServerInstallationStatus, Os, Result,
};

const REPO: &str = "joshuaerney/css-lens";

/// Each installed version lives in its own `css-lens-{version}` directory in
/// the extension's working directory.
const DIR_PREFIX: &str = "css-lens-";

struct CssLens {
    cached_binary_path: Option<String>,
}

fn binary_name(platform: Os) -> &'static str {
    if platform == Os::Windows {
        "css-lens.exe"
    } else {
        "css-lens"
    }
}

fn target_triple(platform: Os, arch: Architecture) -> Result<&'static str> {
    Ok(match (platform, arch) {
        (Os::Mac, Architecture::Aarch64) => "aarch64-apple-darwin",
        (Os::Mac, Architecture::X8664) => "x86_64-apple-darwin",
        (Os::Linux, Architecture::Aarch64) => "aarch64-unknown-linux-gnu",
        (Os::Linux, Architecture::X8664) => "x86_64-unknown-linux-gnu",
        (Os::Windows, Architecture::Aarch64) => "aarch64-pc-windows-msvc",
        (Os::Windows, Architecture::X8664) => "x86_64-pc-windows-msvc",
        _ => {
            return Err(format!(
                "Unsupported platform/architecture combination: {platform:?}/{arch:?}"
            ));
        }
    })
}

/// Parses `"0.11.0"` (or `"v0.11.0"`) into comparable numbers; `None` if any
/// part is not a number.
fn parse_version(version: &str) -> Option<Vec<u64>> {
    version
        .trim_start_matches('v')
        .split('.')
        .map(|part| part.parse().ok())
        .collect()
}

/// Directory names of the installed versions, newest first.
fn installed_version_dirs() -> Vec<String> {
    let Ok(entries) = fs::read_dir(".") else {
        return Vec::new();
    };
    let mut dirs: Vec<(Vec<u64>, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = parse_version(name.strip_prefix(DIR_PREFIX)?)?;
            Some((version, name))
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    dirs.into_iter().map(|(_, name)| name).collect()
}

/// The newest installed binary, if any: used when GitHub can't be reached.
fn newest_installed_binary(platform: Os) -> Option<String> {
    installed_version_dirs()
        .into_iter()
        .map(|dir| format!("{dir}/{}", binary_name(platform)))
        .find(|path| fs::metadata(path).is_ok_and(|m| m.is_file()))
}

fn fetch_release() -> Result<GithubRelease> {
    // Try the latest release first; fall back to this extension's own version
    // if the GitHub API returns 401 (a known Zed API bug for unauthenticated
    // calls). github_release_by_tag_name does not accept GithubReleaseOptions.
    let own_tag = concat!("v", env!("CARGO_PKG_VERSION"));
    zed::latest_github_release(
        REPO,
        GithubReleaseOptions {
            require_assets: true,
            pre_release: false,
        },
    )
    .or_else(|_| zed::github_release_by_tag_name(REPO, own_tag))
    .map_err(|e| format!("Failed to fetch a css-lens release (tried latest and {own_tag}): {e}"))
}

impl CssLens {
    /// Returns the path of a binary for the latest release, downloading it if
    /// it isn't installed yet.
    fn install_latest(
        &self,
        language_server_id: &zed::LanguageServerId,
        platform: Os,
        arch: Architecture,
    ) -> Result<String> {
        let release = fetch_release()?;
        let target = target_triple(platform, arch)?;
        let version = &release.version;
        let asset_name = format!("css-lens-{version}-{target}.tar.gz");
        let asset = release.assets.iter().find(|a| a.name == asset_name).ok_or_else(|| {
            let available: Vec<&String> = release.assets.iter().map(|a| &a.name).collect();
            format!("Asset '{asset_name}' not found in release {version}. Available assets: {available:?}")
        })?;

        let binary_dir = format!("{DIR_PREFIX}{version}");
        let binary_path = format!("{binary_dir}/{}", binary_name(platform));

        // Already installed (e.g. from an earlier Zed session): no download.
        if fs::metadata(&binary_path).is_ok_and(|m| m.is_file()) {
            return Ok(binary_path);
        }

        zed::set_language_server_installation_status(
            language_server_id,
            &LanguageServerInstallationStatus::Downloading,
        );
        zed::download_file(
            &asset.download_url,
            &binary_dir,
            DownloadedFileType::GzipTar,
        )
        .map_err(|e| format!("Failed to download '{asset_name}': {e}"))?;

        // Windows has no executable bit; the .exe extension is what makes it runnable.
        if platform != Os::Windows {
            zed::make_file_executable(&binary_path)
                .map_err(|e| format!("Failed to make '{binary_path}' executable: {e}"))?;
        }

        // The new version is in place, so older ones are no longer needed.
        for dir in installed_version_dirs() {
            if dir != binary_dir {
                fs::remove_dir_all(&dir).ok();
            }
        }

        Ok(binary_path)
    }
}

impl zed::Extension for CssLens {
    fn new() -> Self {
        CssLens {
            cached_binary_path: None,
        }
    }

    fn language_server_command(
        &mut self,
        language_server_id: &zed::LanguageServerId,
        _worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let command = |path: String| zed::Command {
            command: path,
            args: vec![],
            env: vec![],
        };

        // Within one Zed session, reuse the binary already resolved rather than
        // asking GitHub again each time the server starts (e.g. per worktree).
        if let Some(path) = &self.cached_binary_path
            && fs::metadata(path).is_ok_and(|m| m.is_file())
        {
            return Ok(command(path.clone()));
        }

        zed::set_language_server_installation_status(
            language_server_id,
            &LanguageServerInstallationStatus::CheckingForUpdate,
        );
        let (platform, arch) = zed::current_platform();
        let result = self
            .install_latest(language_server_id, platform, arch)
            // Offline, rate-limited, or a failed download: run whatever version
            // is already installed rather than failing to start.
            .or_else(|err| newest_installed_binary(platform).ok_or(err));

        match result {
            Ok(path) => {
                zed::set_language_server_installation_status(
                    language_server_id,
                    &LanguageServerInstallationStatus::None,
                );
                self.cached_binary_path = Some(path.clone());
                Ok(command(path))
            }
            Err(err) => {
                zed::set_language_server_installation_status(
                    language_server_id,
                    &LanguageServerInstallationStatus::Failed(err.clone()),
                );
                Err(err)
            }
        }
    }

    // Annotates each completion with its source CSS filename: `btn — styles.css`
    fn label_for_completion(
        &self,
        _language_server_id: &zed::LanguageServerId,
        completion: zed::lsp::Completion,
    ) -> Option<zed::CodeLabel> {
        let detail = completion.detail.as_deref().unwrap_or("");
        let display = if detail.is_empty() {
            completion.label.clone()
        } else {
            format!("{} \u{2014} {}", completion.label, detail)
        };
        let filter_end = completion.label.len() as u32;
        Some(zed::CodeLabel {
            code: display.clone(),
            spans: vec![zed::CodeLabelSpan::literal(display, None)],
            filter_range: (0..filter_end).into(),
        })
    }
}

zed::register_extension!(CssLens);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(parse_version("0.11.0") > parse_version("0.9.3"));
        assert_eq!(parse_version("v1.2.3"), Some(vec![1, 2, 3]));
        assert_eq!(parse_version("1.2.x"), None);
    }
}

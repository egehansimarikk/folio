use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_API_URL: &str =
    "https://api.github.com/repos/egehansimarikk/folio/releases/latest";
pub const RELEASES_PAGE_URL: &str = "https://github.com/egehansimarikk/folio/releases/latest";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMethod {
    Deb,
    Rpm,
    Arch,
    Tarball,
    Source,
}

impl InstallMethod {
    pub fn should_auto_check(self) -> bool {
        !matches!(self, Self::Source)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);

        let without_build = stripped.split('+').next()?;
        let (core, prerelease) = match without_build.split_once('-') {
            Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_string())),
            Some((_, _)) => return None,
            None => (without_build, None),
        };

        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }

    pub fn is_newer_than(&self, other: &Self) -> bool {
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => match (&self.prerelease, &other.prerelease) {
                (None, Some(_)) => true,
                (_, None) => false,
                (Some(a), Some(b)) => a > b,
            },
        }
    }
}

pub fn is_newer_version(latest_tag: &str, current_version: &str) -> bool {
    let (Some(latest), Some(current)) = (SemVer::parse(latest_tag), SemVer::parse(current_version))
    else {
        return false;
    };
    latest.is_newer_than(&current)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub tag_name: String,
    pub release_url: String,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
    pub install_method: InstallMethod,
    pub suggested_command: Option<String>,
}

pub fn classify_install_method(
    exe_path: &Path,
    owner_probe: impl FnOnce(&Path) -> Option<InstallMethod>,
) -> InstallMethod {
    if is_source_build_path(exe_path) {
        return InstallMethod::Source;
    }

    if exe_path == Path::new("/usr/bin/folio") {
        return owner_probe(exe_path).unwrap_or(InstallMethod::Tarball);
    }

    InstallMethod::Tarball
}

fn is_source_build_path(path: &Path) -> bool {
    let mut saw_target = false;
    for comp in path.components() {
        let name = comp.as_os_str().to_string_lossy();
        if saw_target && (name == "debug" || name == "release") {
            return true;
        }
        saw_target = name == "target";
    }
    false
}

fn probe_system_package_owner(path: &Path) -> Option<InstallMethod> {
    let checks: [(&str, &[&str], InstallMethod); 3] = [
        ("dpkg", &["-S"], InstallMethod::Deb),
        ("rpm", &["-qf"], InstallMethod::Rpm),
        ("pacman", &["-Qo"], InstallMethod::Arch),
    ];

    for (bin, args, method) in checks {
        let ok = Command::new(bin)
            .args(args)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return Some(method);
        }
    }

    None
}

pub fn detect_install_method() -> InstallMethod {
    match std::env::current_exe() {
        Ok(exe_path) => classify_install_method(&exe_path, probe_system_package_owner),
        Err(_) => InstallMethod::Tarball,
    }
}

fn arch_tokens(arch: &str) -> &'static [&'static str] {
    match arch {
        "x86_64" => &["amd64", "x86_64", "x64"],
        "aarch64" => &["arm64", "aarch64"],
        _ => &[],
    }
}

pub fn select_asset_for_method<'a>(
    assets: &'a [GitHubAsset],
    method: InstallMethod,
    arch: &str,
) -> Option<&'a GitHubAsset> {
    let ext = match method {
        InstallMethod::Deb => ".deb",
        InstallMethod::Rpm => ".rpm",
        InstallMethod::Arch => ".pkg.tar.zst",
        InstallMethod::Tarball => ".tar.gz",
        InstallMethod::Source => return None,
    };

    let matching: Vec<&GitHubAsset> = assets
        .iter()
        .filter(|a| a.name.to_ascii_lowercase().ends_with(ext))
        .collect();

    if matching.is_empty() {
        return None;
    }

    let tokens = arch_tokens(arch);
    matching
        .iter()
        .copied()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            tokens.iter().any(|tok| lower.contains(tok))
        })
        .or_else(|| matching.first().copied())
}

pub fn suggested_upgrade_command(method: InstallMethod, asset_name: Option<&str>) -> Option<String> {
    let name = asset_name?;
    match method {
        InstallMethod::Deb => Some(format!("sudo apt install ./{name}")),
        InstallMethod::Rpm => Some(format!("sudo dnf install ./{name}")),
        InstallMethod::Arch => Some(format!("sudo pacman -U ./{name}")),
        InstallMethod::Tarball | InstallMethod::Source => None,
    }
}

pub fn evaluate_release_json(
    body: &str,
    current_version: &str,
    method: InstallMethod,
    arch: &str,
) -> Option<UpdateInfo> {
    let release: GitHubRelease = serde_json::from_str(body).ok()?;
    if release.draft || release.prerelease {
        return None;
    }
    if !is_newer_version(&release.tag_name, current_version) {
        return None;
    }

    let version = release
        .tag_name
        .trim()
        .strip_prefix('v')
        .or_else(|| release.tag_name.trim().strip_prefix('V'))
        .unwrap_or(release.tag_name.trim())
        .to_string();

    let asset = select_asset_for_method(&release.assets, method, arch);
    let asset_url = asset.map(|a| a.browser_download_url.clone());
    let asset_name = asset.map(|a| a.name.clone());
    let suggested_command = suggested_upgrade_command(method, asset_name.as_deref());
    let release_url = release
        .html_url
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| RELEASES_PAGE_URL.to_string());

    Some(UpdateInfo {
        version,
        tag_name: release.tag_name,
        release_url,
        asset_url,
        asset_name,
        install_method: method,
        suggested_command,
    })
}

fn fetch_latest_release_json() -> Option<String> {
    let user_agent = format!("folio/{CURRENT_VERSION} (https://github.com/egehansimarikk/folio)");
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "4",
            "--max-time",
            "8",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
        ])
        .arg(format!("User-Agent: {user_agent}"))
        .arg(RELEASES_API_URL)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    String::from_utf8(output.stdout).ok()
}

pub fn check_for_updates(force: bool) -> Option<UpdateInfo> {
    let method = detect_install_method();
    if !force && !method.should_auto_check() {
        return None;
    }

    let body = fetch_latest_release_json()?;
    evaluate_release_json(&body, CURRENT_VERSION, method, std::env::consts::ARCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_prefixes_and_prereleases() {
        assert!(is_newer_version("v0.2.0", "0.1.0"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(is_newer_version("v0.1.1", "0.1.0"));
        assert!(is_newer_version("v0.1.0", "0.1.0-beta.1"));

        assert!(!is_newer_version("v0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.0.9", "0.1.0"));
        assert!(!is_newer_version("v0.1.0-rc.1", "0.1.0"));
        assert!(!is_newer_version("invalid", "0.1.0"));
    }

    #[test]
    fn classify_install_method_detects_all_variants() {
        assert_eq!(
            classify_install_method(Path::new("/home/user/folio/target/debug/folio"), |_| {
                Some(InstallMethod::Deb)
            }),
            InstallMethod::Source
        );
        assert_eq!(
            classify_install_method(Path::new("/home/user/folio/target/release/folio"), |_| None),
            InstallMethod::Source
        );
        assert_eq!(
            classify_install_method(Path::new("/usr/bin/folio"), |_| Some(InstallMethod::Deb)),
            InstallMethod::Deb
        );
        assert_eq!(
            classify_install_method(Path::new("/usr/bin/folio"), |_| Some(InstallMethod::Rpm)),
            InstallMethod::Rpm
        );
        assert_eq!(
            classify_install_method(Path::new("/usr/bin/folio"), |_| Some(InstallMethod::Arch)),
            InstallMethod::Arch
        );
        assert_eq!(
            classify_install_method(Path::new("/home/user/.local/bin/folio"), |_| {
                Some(InstallMethod::Deb)
            }),
            InstallMethod::Tarball
        );
    }

    #[test]
    fn asset_selection_and_commands_match_package_type() {
        let assets = vec![
            GitHubAsset {
                name: "folio_0.2.0_amd64.deb".into(),
                browser_download_url: "https://example.com/folio.deb".into(),
            },
            GitHubAsset {
                name: "folio-0.2.0-1.x86_64.rpm".into(),
                browser_download_url: "https://example.com/folio.rpm".into(),
            },
            GitHubAsset {
                name: "folio-0.2.0-1-x86_64.pkg.tar.zst".into(),
                browser_download_url: "https://example.com/folio.pkg.tar.zst".into(),
            },
            GitHubAsset {
                name: "folio-0.2.0-x86_64-linux.tar.gz".into(),
                browser_download_url: "https://example.com/folio.tar.gz".into(),
            },
        ];

        let deb = select_asset_for_method(&assets, InstallMethod::Deb, "x86_64").unwrap();
        assert_eq!(deb.name, "folio_0.2.0_amd64.deb");
        assert_eq!(
            suggested_upgrade_command(InstallMethod::Deb, Some(&deb.name)).as_deref(),
            Some("sudo apt install ./folio_0.2.0_amd64.deb")
        );

        let rpm = select_asset_for_method(&assets, InstallMethod::Rpm, "x86_64").unwrap();
        assert_eq!(rpm.name, "folio-0.2.0-1.x86_64.rpm");
        assert_eq!(
            suggested_upgrade_command(InstallMethod::Rpm, Some(&rpm.name)).as_deref(),
            Some("sudo dnf install ./folio-0.2.0-1.x86_64.rpm")
        );

        let arch = select_asset_for_method(&assets, InstallMethod::Arch, "x86_64").unwrap();
        assert_eq!(arch.name, "folio-0.2.0-1-x86_64.pkg.tar.zst");
        assert_eq!(
            suggested_upgrade_command(InstallMethod::Arch, Some(&arch.name)).as_deref(),
            Some("sudo pacman -U ./folio-0.2.0-1-x86_64.pkg.tar.zst")
        );

        let tarball = select_asset_for_method(&assets, InstallMethod::Tarball, "x86_64").unwrap();
        assert_eq!(tarball.name, "folio-0.2.0-x86_64-linux.tar.gz");
        assert_eq!(
            suggested_upgrade_command(InstallMethod::Tarball, Some(&tarball.name)),
            None
        );

        assert!(select_asset_for_method(&assets, InstallMethod::Source, "x86_64").is_none());
    }

    #[test]
    fn evaluate_release_json_filters_older_and_draft_releases() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/egehansimarikk/folio/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "folio_0.2.0_amd64.deb",
                    "browser_download_url": "https://github.com/egehansimarikk/folio/releases/download/v0.2.0/folio_0.2.0_amd64.deb"
                }
            ]
        }"#;

        let info = evaluate_release_json(json, "0.1.0", InstallMethod::Deb, "x86_64").unwrap();
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.tag_name, "v0.2.0");
        assert_eq!(
            info.suggested_command.as_deref(),
            Some("sudo apt install ./folio_0.2.0_amd64.deb")
        );
        assert!(evaluate_release_json(json, "0.2.0", InstallMethod::Deb, "x86_64").is_none());
    }
}

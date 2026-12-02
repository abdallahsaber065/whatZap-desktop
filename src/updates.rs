//! Self-update from GitHub releases, through fastframe-update, plus OS and
//! Linux distro fallback installers so every installation type can update with
//! one click while keeping the user's login, chats, stickers, and settings.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
pub use fastframe_update::{
    CHECK_INTERVAL, DownloadState, Installation, Kind, Prepared, Release, Source, Unsupported,
    Updater,
};
use fastframe_update::{MacConfig, ReqwestTransport, UpdateConfig};
use sha2::{Digest, Sha256};

/// ZapFast Plus fork releases; pointed at the personal fork so official
/// upstream releases never overwrite fork builds.
pub const CONFIG: UpdateConfig = UpdateConfig {
    legacy_names: &[],
    macos: MacConfig {
        bundle_ids: &["me.paolino.fastsapp"],
        executable_names: &["zapfast"],
        legacy_bundle_names: &["ZapFast.app", "FastsApp.app"],
    },
    publisher_key: None,
    additional_publisher_keys: &[],
    ..UpdateConfig::new(
        "lucasapolinarioo/zapfast-plus",
        "ZapFast Plus",
        "zapfast",
        env!("CARGO_PKG_VERSION"),
    )
};

/// How a non-fastframe-managed copy (such as a user-installed Linux binary,
/// `.deb`, `.rpm`, Flatpak, or non-writable Linux install) downloads and applies
/// a release automatically without touching user data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DistroStrategy {
    /// Writable Linux binary outside system directories (e.g. `~/.local/bin/zapfast`).
    LinuxUserBinary {
        executable: PathBuf,
        arch: &'static str,
    },
    /// Debian/Ubuntu `.deb` package installed via `pkexec apt-get install` / `dpkg`.
    LinuxDeb { arch: &'static str },
    /// Fedora/openSUSE `.rpm` package installed via `pkexec dnf` / `zypper` / `rpm`.
    LinuxRpm { arch: &'static str },
    /// Flatpak bundle updated via `flatpak install --user`.
    LinuxFlatpak,
    /// Fallback for immutable/Arch/read-only Linux installs: downloads the latest
    /// AppImage into `~/Applications` and launches it, keeping the same profile.
    LinuxAppImageFallback { dest_dir: PathBuf, arch: &'static str },
}

/// A detected OS/distro update plan when `fastframe_update` cannot self-replace directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistroPlan {
    pub label: String,
    pub strategy: DistroStrategy,
}

/// A verified, staged distro update ready to install and relaunch.
#[derive(Clone, Debug)]
pub struct DistroPrepared {
    pub version: String,
    pub strategy: DistroStrategy,
    pub staged_file: PathBuf,
    pub staging_dir: PathBuf,
}

/// Builds a proxy-aware blocking HTTP client for GitHub release API and asset downloads.
fn http_client() -> Result<reqwest::blocking::Client> {
    let mut builder = reqwest::blocking::Client::builder()
        .user_agent(format!("ZapFastPlus/{}", env!("CARGO_PKG_VERSION")));
    if let Some(proxy) = crate::proxy::reqwest_proxy() {
        builder = builder.proxy(proxy);
    }
    Ok(builder.build()?)
}

/// An updater on the proxy-aware reqwest client.
pub fn updater() -> Result<Updater> {
    crate::proxy::https_ready();
    let mut builder = reqwest::blocking::Client::builder();
    if let Some(proxy) = crate::proxy::reqwest_proxy() {
        builder = builder.proxy(proxy);
    }
    Ok(Updater::new(CONFIG, ReqwestTransport::new(builder)?))
}

#[derive(serde::Deserialize)]
struct GithubLatestRelease {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
}

fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches('v');
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns true when `candidate` is strictly newer than `current` (e.g. `0.23.2` > `0.23.0`).
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let Some(cur) = parse_semver_tuple(current) else {
        return false;
    };
    let Some(cand) = parse_semver_tuple(candidate) else {
        return false;
    };
    // Ignore pre-release tags when running a stable build unless numeric core is newer.
    if candidate.trim_start_matches('v').contains('-') && cand == cur {
        return false;
    }
    cand > cur
}

/// Checks GitHub releases for a version newer than `CONFIG.current_version`.
///
/// Falls back to querying the GitHub Releases API directly when `CONFIG.publisher_key`
/// is `None` (since `fastframe_update::Updater::check` rejects unsigned feeds).
pub fn check_for_update() -> Result<Option<Release>> {
    if CONFIG.publisher_key.is_some() {
        return updater()?.check();
    }
    let client = http_client()?;
    let url = format!(
        "https://api.github.com/repos/{}/releases/latest",
        CONFIG.repository
    );
    let body = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .context("Não foi possível consultar a última release no GitHub")?
        .error_for_status()
        .context("Falha HTTP ao consultar releases/latest no GitHub")?
        .text()
        .context("Falha ao ler resposta de releases/latest do GitHub")?;
    let latest: GithubLatestRelease =
        serde_json::from_str(&body).context("JSON inválido em releases/latest")?;
    if latest.draft || latest.prerelease {
        return Ok(None);
    }
    let clean_version = latest.tag_name.trim().trim_start_matches('v').to_owned();
    if !is_newer_version(CONFIG.current_version, &clean_version) {
        return Ok(None);
    }
    Ok(Some(Release {
        version: clean_version,
        url: latest.html_url,
        published_at: latest.published_at,
    }))
}

/// Reads the Linux distribution name from `/etc/os-release`, if available.
#[cfg(target_os = "linux")]
fn linux_distro_name() -> Option<String> {
    let text = fs::read_to_string("/etc/os-release").ok()?;
    let mut pretty = None;
    let mut name = None;
    for line in text.lines() {
        if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
            pretty = Some(val.trim().trim_matches('"').to_owned());
        } else if let Some(val) = line.strip_prefix("NAME=") {
            name = Some(val.trim().trim_matches('"').to_owned());
        }
    }
    pretty.or(name).filter(|s| !s.is_empty())
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn linux_distro_name() -> Option<String> {
    None
}

/// Human-readable OS/distro and installation format label for the update modal.
pub fn platform_label(
    installation: Option<&Installation>,
    distro: Option<&DistroPlan>,
) -> String {
    if let Some(plan) = distro {
        return plan.label.clone();
    }
    let arch = std::env::consts::ARCH;
    match installation.map(|i| i.kind) {
        Some(Kind::AppImage) => {
            if let Some(name) = linux_distro_name() {
                format!("Linux · {name} · AppImage ({arch})")
            } else {
                format!("Linux · AppImage ({arch})")
            }
        }
        Some(Kind::WindowsInstaller) => format!("Windows · Instalador MSI ({arch})"),
        Some(Kind::MacBundle) => "macOS · Universal (.dmg)".to_owned(),
        Some(Kind::Portable) => {
            if cfg!(windows) {
                format!("Windows · Portátil (.zip, {arch})")
            } else if let Some(name) = linux_distro_name() {
                format!("Linux · {name} · Portátil (.tar.gz, {arch})")
            } else {
                format!("Linux · Portátil (.tar.gz, {arch})")
            }
        }
        None => {
            if cfg!(windows) {
                format!("Windows ({arch})")
            } else if cfg!(target_os = "macos") {
                format!("macOS ({arch})")
            } else if let Some(name) = linux_distro_name() {
                format!("Linux · {name} ({arch})")
            } else {
                format!("Linux ({arch})")
            }
        }
    }
}

/// Detects an automatic Linux OS/distro update plan when `fastframe_update`
/// reports the installation as not directly self-managed.
#[cfg(target_os = "linux")]
pub fn detect_distro_plan() -> Option<DistroPlan> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        _ => return None,
    };
    let deb_arch = if arch == "aarch64" { "arm64" } else { "amd64" };
    let distro_tag = linux_distro_name()
        .map(|d| format!("Linux · {d}"))
        .unwrap_or_else(|| "Linux".to_owned());

    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok().or(Some(p)))?;
    let exe_str = exe.to_string_lossy();

    if std::env::var_os("FLATPAK_ID").is_some() || exe_str.starts_with("/app/") {
        if arch == "x86_64" {
            return Some(DistroPlan {
                label: format!("{distro_tag} · Flatpak (x86_64)"),
                strategy: DistroStrategy::LinuxFlatpak,
            });
        }
        return None;
    }

    if command_owns_file("dpkg-query", &["-S"], &exe) {
        return Some(DistroPlan {
            label: format!("{distro_tag} · Pacote .deb ({deb_arch})"),
            strategy: DistroStrategy::LinuxDeb { arch: deb_arch },
        });
    }
    if command_owns_file("rpm", &["-qf"], &exe) {
        return Some(DistroPlan {
            label: format!("{distro_tag} · Pacote .rpm ({arch})"),
            strategy: DistroStrategy::LinuxRpm { arch },
        });
    }

    // User-owned local binary (e.g. ~/.local/bin/zapfast installed via install-user.sh).
    let in_system_dir = ["/usr/", "/bin/", "/sbin/", "/opt/", "/nix/"]
        .iter()
        .any(|prefix| exe_str.starts_with(prefix));
    if !in_system_dir && is_parent_writable(&exe) {
        return Some(DistroPlan {
            label: format!("{distro_tag} · Binário local ({arch})"),
            strategy: DistroStrategy::LinuxUserBinary {
                executable: exe,
                arch,
            },
        });
    }

    // Fallback on Arch/CachyOS/system installs: download the AppImage into ~/Applications.
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    Some(DistroPlan {
        label: format!("{distro_tag} · AppImage ({arch})"),
        strategy: DistroStrategy::LinuxAppImageFallback {
            dest_dir: home.join("Applications"),
            arch,
        },
    })
}

#[cfg(not(target_os = "linux"))]
pub fn detect_distro_plan() -> Option<DistroPlan> {
    None
}

#[cfg(target_os = "linux")]
fn command_owns_file(program: &str, args: &[&str], path: &Path) -> bool {
    std::process::Command::new(program)
        .args(args)
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(target_os = "linux")]
fn is_parent_writable(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let probe = parent.join(format!(".zapfast-write-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Asset filename candidates (in preference order) for a distro update strategy.
pub fn distro_asset_candidates(version: &str, strategy: &DistroStrategy) -> Vec<String> {
    let clean = version.trim_start_matches('v');
    match strategy {
        DistroStrategy::LinuxUserBinary { arch, .. } => vec![
            format!("zapfast-v{clean}-{arch}-unknown-linux-gnu.tar.gz"),
            format!("zapfast-{clean}-{arch}.AppImage"),
        ],
        DistroStrategy::LinuxDeb { arch } => vec![
            format!("zapfast_{clean}_{arch}.deb"),
            format!(
                "zapfast-{clean}-{}.AppImage",
                if *arch == "arm64" { "aarch64" } else { "x86_64" }
            ),
        ],
        DistroStrategy::LinuxRpm { arch } => vec![
            format!("zapfast-{clean}-1.{arch}.rpm"),
            format!("zapfast-{clean}-{arch}.AppImage"),
        ],
        DistroStrategy::LinuxFlatpak => vec![
            format!("zapfast-v{clean}-x86_64.flatpak"),
            format!("zapfast-{clean}-x86_64.AppImage"),
        ],
        DistroStrategy::LinuxAppImageFallback { arch, .. } => vec![
            format!("zapfast-{clean}-{arch}.AppImage"),
            format!("zapfast-v{clean}-{arch}-unknown-linux-gnu.tar.gz"),
        ],
    }
}

#[derive(serde::Deserialize)]
struct GithubRelease {
    assets: Vec<GithubAsset>,
}

#[derive(serde::Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

/// Parses a GNU `sha256sum` file into a map of `filename -> lowercase hex sha256`.
pub fn parse_checksums(text: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            let name = name.trim_start_matches('*').trim_start_matches("./");
            map.insert(name.to_owned(), hash.to_ascii_lowercase());
        }
    }
    map
}

/// Downloads and verifies a distro-specific package from the GitHub release.
pub fn download_distro_update(
    release: &Release,
    plan: &DistroPlan,
    mut progress: impl FnMut(u64, u64),
) -> Result<DistroPrepared> {
    let client = http_client()?;
    let version = release.version.trim_start_matches('v').to_owned();
    let api_url = format!(
        "https://api.github.com/repos/{}/releases/tags/v{version}",
        CONFIG.repository
    );
    let body = client
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .context("Não foi possível consultar a release no GitHub")?
        .error_for_status()
        .context("Release não encontrada no GitHub")?
        .text()
        .context("Falha ao ler resposta da API de releases do GitHub")?;
    let gh_release: GithubRelease =
        serde_json::from_str(&body).context("Resposta inválida da API de releases do GitHub")?;

    let candidates = distro_asset_candidates(&version, &plan.strategy);
    let asset = candidates
        .iter()
        .find_map(|wanted| gh_release.assets.iter().find(|a| a.name == *wanted))
        .ok_or_else(|| {
            anyhow!(
                "Nenhum pacote compatível ({}) encontrado na release v{version}.",
                candidates.join(", ")
            )
        })?;

    // Fetch checksums.txt if present so we verify integrity strictly.
    let expected_sha = if let Some(sums_asset) =
        gh_release.assets.iter().find(|a| a.name == "checksums.txt")
    {
        let text = client
            .get(&sums_asset.browser_download_url)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.text())
            .ok();
        text.and_then(|t| parse_checksums(&t).remove(&asset.name))
    } else {
        None
    };

    let staging_dir = std::env::temp_dir().join(format!(
        "zapfast-plus-update-{version}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&staging_dir);
    fs::create_dir_all(&staging_dir).context("Não foi possível criar pasta temporária")?;
    let staged_file = staging_dir.join(&asset.name);

    let mut resp = client
        .get(&asset.browser_download_url)
        .send()
        .context("Falha ao baixar o pacote de atualização")?
        .error_for_status()
        .context("Erro HTTP ao baixar atualização")?;
    let total = resp.content_length().unwrap_or(asset.size);
    let mut out = File::create(&staged_file).context("Não foi possível gravar o download")?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut received = 0u64;
    progress(0, total);
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        received += n as u64;
        progress(received, total);
    }
    out.flush()?;
    drop(out);

    if let Some(expected) = expected_sha {
        let actual: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        ensure!(
            actual == expected,
            "Falha na verificação SHA-256 do arquivo baixado ({}).",
            asset.name
        );
    }

    // If the release lacked a .deb/.rpm and we fell back to an AppImage, adjust strategy.
    let strategy = if asset.name.ends_with(".AppImage") {
        match &plan.strategy {
            DistroStrategy::LinuxAppImageFallback { dest_dir, arch } => {
                DistroStrategy::LinuxAppImageFallback {
                    dest_dir: dest_dir.clone(),
                    arch,
                }
            }
            _ => {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir);
                let arch = if asset.name.contains("aarch64") {
                    "aarch64"
                } else {
                    "x86_64"
                };
                DistroStrategy::LinuxAppImageFallback {
                    dest_dir: home.join("Applications"),
                    arch,
                }
            }
        }
    } else {
        plan.strategy.clone()
    };

    Ok(DistroPrepared {
        version,
        strategy,
        staged_file,
        staging_dir,
    })
}

/// Launches a detached helper that waits for this process to quit, installs the
/// verified update without touching user data/login, and restarts ZapFast Plus.
#[cfg(target_os = "linux")]
pub fn apply_distro_update(prepared: DistroPrepared, arguments: Vec<String>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let pid = std::process::id();
    let staged = prepared.staged_file.clone();
    let staging = prepared.staging_dir.clone();

    let script_path = staging.join("apply-update.sh");
    let mut script = String::from("#!/bin/sh\nset -eu\n");
    script.push_str(&format!(
        "PID={pid}\n\
         i=0\n\
         while kill -0 \"$PID\" 2>/dev/null && [ \"$i\" -lt 150 ]; do\n\
           sleep 0.2\n\
           i=$((i + 1))\n\
         done\n"
    ));

    let extra_args = arguments
        .iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ");

    match prepared.strategy {
        DistroStrategy::LinuxUserBinary { executable, .. } => {
            let unpacked = staging.join("unpacked");
            fs::create_dir_all(&unpacked)?;
            let status = std::process::Command::new("tar")
                .args(["-xzf"])
                .arg(&staged)
                .arg("-C")
                .arg(&unpacked)
                .status()
                .context("Falha ao extrair arquivo .tar.gz")?;
            ensure!(status.success(), "Erro ao extrair o pacote .tar.gz");
            let new_bin = find_binary_named(&unpacked, "zapfast")
                .ok_or_else(|| anyhow!("Binário zapfast não encontrado no pacote baixado"))?;
            fs::set_permissions(&new_bin, fs::Permissions::from_mode(0o755))?;
            let probe = std::process::Command::new(&new_bin)
                .arg("--version")
                .output()
                .context("Falha ao verificar a versão do novo binário")?;
            ensure!(
                probe.status.success(),
                "O novo binário falhou no teste --version"
            );
            let backup = executable.with_extension("prev");
            script.push_str(&format!(
                "cp -f {} {}\n\
                 install -m 755 {} {}\n\
                 rm -rf {}\n\
                 nohup {} {} >/dev/null 2>&1 &\n",
                shell_quote(&executable.to_string_lossy()),
                shell_quote(&backup.to_string_lossy()),
                shell_quote(&new_bin.to_string_lossy()),
                shell_quote(&executable.to_string_lossy()),
                shell_quote(&staging.to_string_lossy()),
                shell_quote(&executable.to_string_lossy()),
                extra_args,
            ));
        }
        DistroStrategy::LinuxDeb { .. } => {
            let deb = shell_quote(&staged.to_string_lossy());
            script.push_str(&format!(
                "if command -v pkexec >/dev/null 2>&1; then\n\
                   pkexec apt-get install -y {deb} || pkexec dpkg -i {deb}\n\
                 else\n\
                   dpkg -i {deb}\n\
                 fi\n\
                 rm -rf {}\n\
                 nohup zapfast {extra_args} >/dev/null 2>&1 &\n",
                shell_quote(&staging.to_string_lossy()),
            ));
        }
        DistroStrategy::LinuxRpm { .. } => {
            let rpm = shell_quote(&staged.to_string_lossy());
            script.push_str(&format!(
                "if command -v dnf >/dev/null 2>&1; then\n\
                   pkexec dnf install -y {rpm}\n\
                 elif command -v zypper >/dev/null 2>&1; then\n\
                   pkexec zypper --non-interactive install --allow-unsigned-rpm {rpm}\n\
                 else\n\
                   pkexec rpm -Uvh {rpm}\n\
                 fi\n\
                 rm -rf {}\n\
                 nohup zapfast {extra_args} >/dev/null 2>&1 &\n",
                shell_quote(&staging.to_string_lossy()),
            ));
        }
        DistroStrategy::LinuxFlatpak => {
            let bundle = shell_quote(&staged.to_string_lossy());
            script.push_str(&format!(
                "if command -v flatpak-spawn >/dev/null 2>&1; then\n\
                   flatpak-spawn --host flatpak install --user -y {bundle}\n\
                   flatpak-spawn --host nohup flatpak run rocks.zapfast.ZapFast {extra_args} >/dev/null 2>&1 &\n\
                 else\n\
                   flatpak install --user -y {bundle}\n\
                   nohup flatpak run rocks.zapfast.ZapFast {extra_args} >/dev/null 2>&1 &\n\
                 fi\n\
                 rm -rf {}\n",
                shell_quote(&staging.to_string_lossy()),
            ));
        }
        DistroStrategy::LinuxAppImageFallback { dest_dir, .. } => {
            fs::create_dir_all(&dest_dir)?;
            let name = staged
                .file_name()
                .ok_or_else(|| anyhow!("Nome de AppImage inválido"))?;
            let target = dest_dir.join(name);
            fs::copy(&staged, &target).context("Falha ao copiar AppImage para ~/Applications")?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
            script.push_str(&format!(
                "rm -rf {}\n\
                 nohup {} {extra_args} >/dev/null 2>&1 &\n",
                shell_quote(&staging.to_string_lossy()),
                shell_quote(&target.to_string_lossy()),
            ));
        }
    }

    fs::write(&script_path, script)?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;
    std::process::Command::new("sh")
        .arg(&script_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Não foi possível iniciar o instalador da atualização")?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn apply_distro_update(_prepared: DistroPrepared, _arguments: Vec<String>) -> Result<()> {
    Err(anyhow!(
        "A instalação automática usa o atualizador nativo nesta plataforma."
    ))
}

#[cfg(target_os = "linux")]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(target_os = "linux")]
fn find_binary_named(root: &Path, name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = find_binary_named(&path, name)
        {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_config_is_valid() {
        CONFIG.validate().unwrap();
        assert_eq!(CONFIG.current_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(CONFIG.slug, "zapfast");
        assert!(CONFIG.macos.bundle_ids.contains(&"me.paolino.fastsapp"));
    }

    #[test]
    fn the_updater_starts_on_github() {
        assert!(updater().unwrap().source().is_github());
    }

    #[test]
    fn parses_gnu_checksums_and_picks_distro_assets() {
        let hash = "0123456789abcdef".repeat(4);
        let text = format!("{hash}  zapfast-0.23.0-x86_64.AppImage\n{hash} *./zapfast_0.23.0_amd64.deb\n");
        let parsed = parse_checksums(&text);
        assert_eq!(parsed.get("zapfast-0.23.0-x86_64.AppImage"), Some(&hash));
        assert_eq!(parsed.get("zapfast_0.23.0_amd64.deb"), Some(&hash));

        let deb = distro_asset_candidates("v0.23.0", &DistroStrategy::LinuxDeb { arch: "amd64" });
        assert_eq!(deb[0], "zapfast_0.23.0_amd64.deb");
        let rpm = distro_asset_candidates("0.23.0", &DistroStrategy::LinuxRpm { arch: "x86_64" });
        assert_eq!(rpm[0], "zapfast-0.23.0-1.x86_64.rpm");
        let bin = distro_asset_candidates(
            "0.23.0",
            &DistroStrategy::LinuxUserBinary {
                executable: PathBuf::from("/home/u/.local/bin/zapfast"),
                arch: "x86_64",
            },
        );
        assert_eq!(bin[0], "zapfast-v0.23.0-x86_64-unknown-linux-gnu.tar.gz");
    }

    #[test]
    fn compares_release_versions_cleanly() {
        assert!(is_newer_version("0.23.0", "v0.23.1"));
        assert!(is_newer_version("0.23.1", "0.24.0"));
        assert!(is_newer_version("0.23.1", "1.0.0"));
        assert!(!is_newer_version("0.23.1", "v0.23.1"));
        assert!(!is_newer_version("0.23.2", "v0.23.1"));
        assert!(!is_newer_version("0.23.1", "v0.23.1-rc1"));
    }
}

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

/// WhatZap Desktop releases; signed with the repository's Ed25519 key.
pub const CONFIG: UpdateConfig = UpdateConfig {
    legacy_names: &[],
    macos: MacConfig {
        bundle_ids: &["me.paolino.fastsapp"],
        executable_names: &["zapfast"],
        legacy_bundle_names: &["ZapFast.app", "FastsApp.app"],
    },
    publisher_key: Some(include_str!("../assets/update-public-key.hex")),
    additional_publisher_keys: &[],
    ..UpdateConfig::new(
        "abdallahsaber065/zapfast-plus",
        "WhatZap Desktop",
        "zapfast",
        env!("CARGO_PKG_VERSION"),
    )
};

/// How a non-fastframe-managed copy (such as a user-installed Linux binary,
/// `.deb`, `.rpm`, or Flatpak) downloads and applies a verified release
/// without bypassing the system package manager.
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

/// Live status of manual / automatic update checks for Settings & Rail UI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateCheckState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Failed(String),
}

/// Builds a proxy-aware blocking HTTP client for GitHub release API and asset downloads.
fn http_client() -> Result<reqwest::blocking::Client> {
    let mut builder = reqwest::blocking::Client::builder()
        .user_agent(format!("WhatZapDesktop/{}", env!("CARGO_PKG_VERSION")));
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

/// Checks GitHub releases for a version newer than `CONFIG.current_version`,
/// requiring a valid Ed25519-signed manifest from [`CONFIG.publisher_key`].
pub fn check_for_update() -> Result<Option<Release>> {
    ensure!(
        CONFIG.publisher_key.is_some(),
        "Update signing public key is not configured."
    );
    updater()?.check()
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
        Some(Kind::WindowsInstaller) => format!("Windows · MSI Installer ({arch})"),
        Some(Kind::MacBundle) => "macOS · Universal (.dmg)".to_owned(),
        Some(Kind::Portable) => {
            if cfg!(windows) {
                format!("Windows · Portable (.zip, {arch})")
            } else if let Some(name) = linux_distro_name() {
                format!("Linux · {name} · Portable (.tar.gz, {arch})")
            } else {
                format!("Linux · Portable (.tar.gz, {arch})")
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

    // Package-manager / read-only system installs must be updated through the system package manager.
    None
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
        DistroStrategy::LinuxUserBinary { arch, .. } => {
            vec![format!("zapfast-v{clean}-{arch}-unknown-linux-gnu.tar.gz")]
        }
        DistroStrategy::LinuxDeb { arch } => vec![format!("zapfast_{clean}_{arch}.deb")],
        DistroStrategy::LinuxRpm { arch } => vec![format!("zapfast-{clean}-1.{arch}.rpm")],
        DistroStrategy::LinuxFlatpak => vec![format!("zapfast-v{clean}-x86_64.flatpak")],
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

fn decode_ed25519_hex(hex: &str) -> Result<[u8; 32]> {
    let hex = hex.trim();
    ensure!(
        hex.len() == 64 && hex.is_ascii(),
        "Invalid embedded Ed25519 public key"
    );
    let mut key = [0u8; 32];
    for (idx, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[idx * 2..idx * 2 + 2], 16)
            .context("Invalid embedded Ed25519 public key")?;
    }
    Ok(key)
}

/// Verifies the raw 64-byte Ed25519 signature over `checksums.txt` bytes.
pub fn verify_manifest_signature(
    manifest_bytes: &[u8],
    signature_bytes: &[u8],
    primary_key_hex: &str,
    additional_keys_hex: &[&str],
) -> Result<()> {
    ensure!(
        signature_bytes.len() == 64,
        "Invalid checksums.txt.sig length (expected 64 bytes)"
    );
    let mut keys = Vec::with_capacity(1 + additional_keys_hex.len());
    keys.push(decode_ed25519_hex(primary_key_hex)?);
    for extra in additional_keys_hex {
        keys.push(decode_ed25519_hex(extra)?);
    }
    for key in keys {
        if ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key)
            .verify(manifest_bytes, signature_bytes)
            .is_ok()
        {
            return Ok(());
        }
    }
    Err(anyhow!(
        "The release checksums.txt.sig signature could not be verified."
    ))
}

/// Downloads and verifies a distro-specific package from the GitHub release.
pub fn download_distro_update(
    release: &Release,
    plan: &DistroPlan,
    mut progress: impl FnMut(u64, u64),
) -> Result<DistroPrepared> {
    let primary_key = CONFIG
        .publisher_key
        .ok_or_else(|| anyhow!("Update signing public key is not configured."))?;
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

    // Require both checksums.txt and checksums.txt.sig, failing closed if either
    // is absent, unreadable, unsigned, or missing this asset's SHA-256 entry.
    let sums_asset = gh_release
        .assets
        .iter()
        .find(|a| a.name == "checksums.txt")
        .ok_or_else(|| anyhow!("A release v{version} não contém checksums.txt."))?;
    let sig_asset = gh_release
        .assets
        .iter()
        .find(|a| a.name == "checksums.txt.sig")
        .ok_or_else(|| anyhow!("A release v{version} não contém checksums.txt.sig."))?;

    let checksums_bytes = client
        .get(&sums_asset.browser_download_url)
        .send()
        .context("Falha ao baixar checksums.txt")?
        .error_for_status()
        .context("Erro HTTP ao baixar checksums.txt")?
        .bytes()
        .context("Falha ao ler checksums.txt")?;
    let sig_bytes = client
        .get(&sig_asset.browser_download_url)
        .send()
        .context("Falha ao baixar checksums.txt.sig")?
        .error_for_status()
        .context("Erro HTTP ao baixar checksums.txt.sig")?
        .bytes()
        .context("Falha ao ler checksums.txt.sig")?;

    verify_manifest_signature(
        &checksums_bytes,
        &sig_bytes,
        primary_key,
        CONFIG.additional_publisher_keys,
    )?;

    let checksums_text = std::str::from_utf8(&checksums_bytes)
        .context("checksums.txt não está em UTF-8 válido")?;
    let expected_sha = parse_checksums(checksums_text)
        .remove(&asset.name)
        .ok_or_else(|| {
            anyhow!(
                "checksums.txt não possui entrada SHA-256 para {}.",
                asset.name
            )
        })?;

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

    let actual: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual != expected_sha {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(anyhow!(
            "Falha na verificação SHA-256 do arquivo baixado ({}).",
            asset.name
        ));
    }

    Ok(DistroPrepared {
        version,
        strategy: plan.strategy.clone(),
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
                   pkexec zypper --non-interactive install {rpm}\n\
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
        "Automatic installation uses the native updater on this platform."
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
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn update_config_is_valid() {
        CONFIG.validate().unwrap();
        assert_eq!(CONFIG.current_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(CONFIG.slug, "zapfast");
        assert_eq!(CONFIG.repository, "abdallahsaber065/zapfast-plus");
        assert!(CONFIG.publisher_key.is_some());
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
        assert_eq!(deb, vec!["zapfast_0.23.0_amd64.deb"]);
        let rpm = distro_asset_candidates("0.23.0", &DistroStrategy::LinuxRpm { arch: "x86_64" });
        assert_eq!(rpm, vec!["zapfast-0.23.0-1.x86_64.rpm"]);
        let bin = distro_asset_candidates(
            "0.23.0",
            &DistroStrategy::LinuxUserBinary {
                executable: PathBuf::from("/home/u/.local/bin/zapfast"),
                arch: "x86_64",
            },
        );
        assert_eq!(bin, vec!["zapfast-v0.23.0-x86_64-unknown-linux-gnu.tar.gz"]);
    }

    #[test]
    fn verifies_ed25519_manifest_signature_and_rejects_tampering() {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).unwrap();
        let pub_hex: String = pair
            .public_key()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let manifest = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  zapfast.deb\n";
        let sig = pair.sign(manifest);

        assert!(verify_manifest_signature(manifest, sig.as_ref(), &pub_hex, &[]).is_ok());

        let mut tampered = manifest.to_vec();
        tampered[0] ^= 1;
        assert!(verify_manifest_signature(&tampered, sig.as_ref(), &pub_hex, &[]).is_err());
        assert!(verify_manifest_signature(manifest, &[], &pub_hex, &[]).is_err());
        assert!(verify_manifest_signature(manifest, sig.as_ref(), &"00".repeat(32), &[]).is_err());
    }
}

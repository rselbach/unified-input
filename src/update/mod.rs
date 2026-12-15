#![forbid(unsafe_code)]

pub mod feed;
pub mod install;
mod prefs;
pub mod protocol;
pub mod status;
pub mod tool;
pub mod transport;
pub mod updater;

use std::path::Path;

pub const FEED_URL: &str = "https://rselbach.github.io/unified-input/update.json";

/// Release signing Ed25519 public key (base64).
pub const PUBLIC_KEY: &str = "2obyIySbPw8xSuXQwzSw2sCbOixUww08jk95se82unc=";

pub const BUNDLE_ID: &str = "com.rselbach.UnifiedInput";

/// Application bundle directory name inside release ZIPs and `/Applications`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const APP_NAME: &str = "Unified Input.app";

/// Code signature requirement every staged macOS update bundle must satisfy.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const CODE_REQUIREMENT: &str = include_str!("../../update-requirement.txt");

#[cfg(target_os = "macos")]
pub const OS: &str = "macos";
#[cfg(target_os = "linux")]
pub const OS: &str = "linux";
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const OS: &str = std::env::consts::OS;

/// Current architecture in update feed terms.
pub const ARCH: &str = match std::env::consts::ARCH.as_bytes() {
    b"aarch64" => "arm64",
    _ => std::env::consts::ARCH,
};

/// Reads `<prefix>/lib/unified-input/package-kind` relative to `executable`, defaulting to `"tar.gz"`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn detect_package_kind(executable: &Path) -> &'static str {
    let kind = executable
        .parent()
        .and_then(Path::parent)
        .and_then(|prefix| {
            std::fs::read_to_string(prefix.join("lib/unified-input/package-kind")).ok()
        });
    match kind.as_deref().map(str::trim) {
        Some("deb") => "deb",
        Some("rpm") => "rpm",
        Some("pkg.tar.zst") => "pkg.tar.zst",
        _ => "tar.gz",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_kind_follows_prefix_and_defaults_to_tar_gz() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("bin/unified-input");
        assert_eq!(detect_package_kind(&exe), "tar.gz");

        let lib = root.path().join("lib/unified-input");
        std::fs::create_dir_all(&lib).unwrap();
        for kind in ["deb", "rpm", "pkg.tar.zst", "tar.gz"] {
            std::fs::write(lib.join("package-kind"), format!("{kind}\n")).unwrap();
            assert_eq!(detect_package_kind(&exe), kind);
        }
        std::fs::write(lib.join("package-kind"), "greendale-pkg\n").unwrap();
        assert_eq!(detect_package_kind(&exe), "tar.gz");
    }
}

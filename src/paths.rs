use anyhow::{Context, Result};
use std::{env, ffi::OsString, path::PathBuf};

#[cfg(target_os = "macos")]
const FALLBACK: (&str, &str) = ("Library/Application Support", "Library/Caches");
#[cfg(target_os = "linux")]
const FALLBACK: (&str, &str) = (".config", ".local/state");

fn directory(xdg: Option<OsString>, home: Option<OsString>, fallback: &str) -> Result<PathBuf> {
    let base = match xdg.filter(|s| !s.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            PathBuf::from(home.filter(|s| !s.is_empty()).context("HOME is unset")?).join(fallback)
        }
    };
    Ok(base.join("unified-input"))
}

pub fn identity() -> Result<PathBuf> {
    Ok(directory(
        env::var_os("XDG_CONFIG_HOME"),
        env::var_os("HOME"),
        FALLBACK.0,
    )?
    .join("identity"))
}

pub fn state() -> Result<PathBuf> {
    directory(
        env::var_os("XDG_STATE_HOME"),
        env::var_os("HOME"),
        FALLBACK.1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_takes_precedence_and_empty_values_fall_back() {
        assert_eq!(
            directory(Some("/greendale".into()), None, FALLBACK.0).unwrap(),
            PathBuf::from("/greendale/unified-input")
        );
        for fallback in [FALLBACK.0, FALLBACK.1] {
            for value in [None, Some("".into())] {
                assert_eq!(
                    directory(value, Some("/troy".into()), fallback).unwrap(),
                    PathBuf::from("/troy").join(fallback).join("unified-input")
                );
            }
        }
        assert!(directory(None, None, FALLBACK.1).is_err());
    }
}

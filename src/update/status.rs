use std::time::SystemTime;

use serde::{Deserialize, Serialize};

/// Why an update attempt stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdateFailure {
    /// The feed could not be fetched.
    Check,
    /// The feed failed signature, identity, or anti-replay checks.
    Untrusted,
    /// The update archive could not be downloaded.
    Download,
    /// The archive or unpacked bundle failed verification.
    Verify,
    /// Swapping the staged app into place failed; nothing changed on disk.
    Install,
    /// The new bundle is already in place, but relaunch scheduling failed.
    Relaunch { version: String },
    /// The latest release requires a newer OS version.
    RequiresNewerOs { version: String, minimum_os: String },
}

/// The updater's observable state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateStatus {
    /// Updates are off (e.g., development binary outside a signed `.app` bundle).
    #[default]
    Disabled,
    /// No check has completed since launch.
    Idle,
    /// Fetching and verifying the signed release feed.
    Checking,
    /// Running build is already current.
    UpToDate,
    /// Downloading and verifying the release archive.
    Downloading { version: String, percent: u8 },
    /// A verified update is staged next to `Unified Input.app`, waiting for restart.
    Ready { version: String },
    /// Swapping the staged bundle in and quitting to relaunch.
    Installing { version: String },
    /// A newer release exists, but this copy cannot replace itself in place.
    Available { version: String },
    /// The latest update attempt failed.
    Failed { failure: UpdateFailure },
}

/// Action triggered by the primary update control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateAction {
    Check,
    Restart,
    Download,
}

/// Primary update control state derived from [`UpdateStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateControl {
    pub title: String,
    pub enabled: bool,
    pub action: UpdateAction,
}

/// Visual tone for an update status caption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptionTone {
    Secondary,
    Warning,
}

/// User-facing status caption derived from [`UpdateStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCaption {
    pub text: String,
    pub tone: CaptionTone,
}

/// Snapshot of the updater's current state and persisted preferences.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateSnapshot {
    pub status: UpdateStatus,
    pub automatic: bool,
    pub last_check: Option<SystemTime>,
    pub notes_url: Option<String>,
}

/// Derives the primary update control for `status`.
pub fn update_control(status: &UpdateStatus) -> UpdateControl {
    let control = |title: String, enabled, action| UpdateControl {
        title,
        enabled,
        action,
    };
    let check = |enabled| {
        control(
            "Check for Updates…".to_owned(),
            enabled,
            UpdateAction::Check,
        )
    };
    match status {
        UpdateStatus::Disabled
        | UpdateStatus::Failed {
            failure: UpdateFailure::Relaunch { .. },
        } => check(false),
        UpdateStatus::Idle | UpdateStatus::UpToDate | UpdateStatus::Failed { .. } => check(true),
        UpdateStatus::Checking => control(
            "Checking for Updates…".to_owned(),
            false,
            UpdateAction::Check,
        ),
        UpdateStatus::Downloading { .. } => {
            control("Downloading Update…".to_owned(), false, UpdateAction::Check)
        }
        UpdateStatus::Ready { .. } => {
            control("Restart to Update".to_owned(), true, UpdateAction::Restart)
        }
        UpdateStatus::Installing { .. } => {
            control("Restarting…".to_owned(), false, UpdateAction::Restart)
        }
        UpdateStatus::Available { version } => control(
            format!("Download Unified Input {version}…"),
            true,
            UpdateAction::Download,
        ),
    }
}

/// Derives a concise single-sentence caption for `status`, or `None` when idle.
pub fn update_caption(status: &UpdateStatus, os_name: &str) -> Option<UpdateCaption> {
    let text = match status {
        UpdateStatus::Disabled => "Updates are off in development builds.".to_owned(),
        UpdateStatus::Idle => return None,
        UpdateStatus::Checking => "Checking for updates…".to_owned(),
        UpdateStatus::UpToDate => "Unified Input is up to date.".to_owned(),
        UpdateStatus::Downloading { version, percent } => {
            format!("Downloading Unified Input {version}… {percent}%")
        }
        UpdateStatus::Ready { version } => {
            format!("Unified Input {version} is ready. Restart to finish updating.")
        }
        UpdateStatus::Installing { version } => format!("Installing Unified Input {version}…"),
        UpdateStatus::Available { version } => {
            format!("Unified Input {version} is available. Download the new version to update.")
        }
        UpdateStatus::Failed { failure } => failure_text(failure, os_name),
    };
    let tone = match status {
        UpdateStatus::Failed { .. } => CaptionTone::Warning,
        _ => CaptionTone::Secondary,
    };
    Some(UpdateCaption { text, tone })
}

fn failure_text(failure: &UpdateFailure, os_name: &str) -> String {
    match failure {
        UpdateFailure::Check => {
            "Couldn't check for updates. Check your internet connection and try again.".to_owned()
        }
        UpdateFailure::Untrusted => {
            "Couldn't verify the update information, so Unified Input ignored it.".to_owned()
        }
        UpdateFailure::Download => "Couldn't download the update. Try again later.".to_owned(),
        UpdateFailure::Verify => {
            "The downloaded update failed verification, so Unified Input didn't install it."
                .to_owned()
        }
        UpdateFailure::Install => {
            "Couldn't install the update. Try again, or download Unified Input from GitHub Releases."
                .to_owned()
        }
        UpdateFailure::Relaunch { version } => format!(
            "Unified Input {version} is installed, but couldn't restart itself. Quit and reopen it to finish."
        ),
        UpdateFailure::RequiresNewerOs {
            version,
            minimum_os,
        } => format!("Unified Input {version} requires {os_name} {minimum_os} or later."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_and_failure_json_match_wire_contract() {
        let cases = [
            (UpdateStatus::Disabled, r#"{"state":"disabled"}"#),
            (UpdateStatus::Idle, r#"{"state":"idle"}"#),
            (UpdateStatus::Checking, r#"{"state":"checking"}"#),
            (UpdateStatus::UpToDate, r#"{"state":"up_to_date"}"#),
            (
                UpdateStatus::Downloading {
                    version: "0.2.0".into(),
                    percent: 42,
                },
                r#"{"state":"downloading","version":"0.2.0","percent":42}"#,
            ),
            (
                UpdateStatus::Ready {
                    version: "0.2.0".into(),
                },
                r#"{"state":"ready","version":"0.2.0"}"#,
            ),
            (
                UpdateStatus::Installing {
                    version: "0.2.0".into(),
                },
                r#"{"state":"installing","version":"0.2.0"}"#,
            ),
            (
                UpdateStatus::Available {
                    version: "0.2.0".into(),
                },
                r#"{"state":"available","version":"0.2.0"}"#,
            ),
            (
                UpdateStatus::Failed {
                    failure: UpdateFailure::Check,
                },
                r#"{"state":"failed","failure":{"kind":"check"}}"#,
            ),
            (
                UpdateStatus::Failed {
                    failure: UpdateFailure::Untrusted,
                },
                r#"{"state":"failed","failure":{"kind":"untrusted"}}"#,
            ),
            (
                UpdateStatus::Failed {
                    failure: UpdateFailure::Relaunch {
                        version: "0.2.0".into(),
                    },
                },
                r#"{"state":"failed","failure":{"kind":"relaunch","version":"0.2.0"}}"#,
            ),
            (
                UpdateStatus::Failed {
                    failure: UpdateFailure::RequiresNewerOs {
                        version: "0.2.0".into(),
                        minimum_os: "15.0".into(),
                    },
                },
                r#"{"state":"failed","failure":{"kind":"requires_newer_os","version":"0.2.0","minimum_os":"15.0"}}"#,
            ),
        ];
        for (status, want_json) in cases {
            let encoded = serde_json::to_string(&status).unwrap();
            assert_eq!(encoded, want_json);
            let decoded: UpdateStatus = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, status);
        }
    }

    #[test]
    fn controls_and_captions_follow_status() {
        assert!(!update_control(&UpdateStatus::Disabled).enabled);
        assert!(update_control(&UpdateStatus::Idle).enabled);
        assert_eq!(update_caption(&UpdateStatus::Idle, "macOS"), None);
        assert_eq!(
            update_control(&UpdateStatus::Ready {
                version: "0.2.0".into()
            }),
            UpdateControl {
                title: "Restart to Update".into(),
                enabled: true,
                action: UpdateAction::Restart,
            }
        );
        assert_eq!(
            update_control(&UpdateStatus::Available {
                version: "0.2.0".into()
            }),
            UpdateControl {
                title: "Download Unified Input 0.2.0…".into(),
                enabled: true,
                action: UpdateAction::Download,
            }
        );
        let cap = update_caption(
            &UpdateStatus::Failed {
                failure: UpdateFailure::RequiresNewerOs {
                    version: "0.2.0".into(),
                    minimum_os: "15.0".into(),
                },
            },
            "macOS",
        )
        .unwrap();
        assert_eq!(cap.tone, CaptionTone::Warning);
        assert_eq!(cap.text, "Unified Input 0.2.0 requires macOS 15.0 or later.");
    }
}

//! Shared data models and actions for DiskBackup UI (desktop and Rex hosts).

use olo_protocol::diskbackup::{Keep, Priority, Settings};
use serde::{Deserialize, Serialize};

pub use olo_diskbackup::host::{RestoreEntry, RestoreProgress, Where};

/// Whether the DiskBackup UI is managing this computer's local backup service
/// or a remote Rex host's direct-to-cloud backup service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupMode {
    Desktop { home: String },
    Host { name: String, home: String, installed: bool, service_running: bool, update_available: bool, carries_build: bool },
}

impl BackupMode {
    pub fn home(&self) -> &str {
        match self {
            BackupMode::Desktop { home } | BackupMode::Host { home, .. } => home,
        }
    }

    pub fn host_name(&self) -> Option<&str> {
        match self {
            BackupMode::Desktop { .. } => None,
            BackupMode::Host { name, .. } => Some(name.as_str()),
        }
    }

    pub fn is_host(&self) -> bool {
        matches!(self, BackupMode::Host { .. })
    }
}

/// Google accounts connected to Olo that can be chosen as a cloud backup target.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveChoices {
    /// Connected accounts whose OAuth sign-in allows Google Drive (`drive.file`).
    pub accounts: Vec<String>,
    /// Connected accounts that were not granted Google Drive permission.
    pub others: usize,
}

/// Every user action emitted by the shared DiskBackup UI.
///
/// Serializable so Preferences can forward host backup actions across
/// `olo-rex-manage` straight to Olo Rex Client, while `apps/diskbackup` handles
/// them locally with Undo support.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "act", rename_all = "snake_case")]
pub enum BackupAct {
    BackUpNow,
    Stop,
    Pause,
    Resume,
    SetAutomatic {
        on: bool,
    },
    SetEvery {
        minutes: u32,
    },
    SetOnBattery {
        on: bool,
    },
    SetWiredOnly {
        on: bool,
    },
    SetKeep {
        keep: Keep,
    },
    /// Desktop only: open the local folder picker to add a folder.
    AddFolderDialog,
    /// Host (or manual entry): add a folder path (`~/projects`, `/etc`).
    AddPath {
        path: String,
    },
    RemovePath {
        index: usize,
    },
    ToggleExcludeGroup {
        id: String,
        on: bool,
    },
    SetExcludes {
        patterns: Vec<String>,
    },
    SetUploadKbs {
        kbs: u64,
    },
    SetDownloadKbs {
        kbs: u64,
    },
    SetPriority {
        priority: Priority,
    },
    SetInDeskbar {
        on: bool,
    },
    /// Desktop only: pick a local disk or folder destination.
    ChooseFolder,
    /// Desktop: open the Google Drive setup window.
    OpenDriveSetup,
    /// Host: install service if needed and connect the chosen Google Drive account.
    ConnectGoogleDrive {
        account: String,
    },
    /// Open Preferences ▸ Integrations ▸ Google to connect a Google account.
    OpenIntegrations,
    /// Disconnect Google Drive (after user confirmation).
    DisconnectDrive,
    /// Ask to confirm disconnecting Google Drive.
    AskDisconnectDrive,
    /// Open destination folder in Google Drive or Tracker.
    ShowTarget,
    /// Store the encryption key in Olo Passwords.
    KeepKeyInPasswords,
    /// Open Restore window (local or remote host).
    OpenRestore,
    Validate {
        snapshots: Vec<String>,
        full: bool,
    },
    AskValidateFull {
        snapshots: Vec<String>,
    },
    Delete {
        snapshots: Vec<String>,
        unfinished: bool,
    },
    AskDelete {
        snapshots: Vec<String>,
        unfinished: bool,
    },
    EraseAll,
    AskEraseAll,
    /// Host only: start a stopped `olo-backup.service`.
    StartService,
    /// Host only: upgrade `olo-diskbackup-host` on the host.
    UpdateService,
    /// Host only: uninstall `olo-diskbackup-host` from the host (confirmed).
    RemoveService,
    /// Host only: ask to confirm removing `olo-diskbackup-host` from the host.
    AskRemoveService,
    /// Refresh destination connection & quota.
    RefreshTarget,
}

/// Apply a settings-mutating [`BackupAct`] to `s`. Returns `true` if the action
/// was a settings mutation (whether or not the value changed).
pub fn apply_settings_act(s: &mut Settings, act: &BackupAct) -> bool {
    match act {
        BackupAct::Pause => s.enabled = false,
        BackupAct::Resume => s.enabled = true,
        BackupAct::SetAutomatic { on } => s.automatic = *on,
        BackupAct::SetEvery { minutes } => s.every_minutes = *minutes,
        BackupAct::SetOnBattery { on } => s.on_battery = *on,
        BackupAct::SetWiredOnly { on } => s.wired_only = *on,
        BackupAct::SetKeep { keep } => s.keep = *keep,
        BackupAct::AddPath { path } => {
            let trimmed = path.trim();
            if !trimmed.is_empty() && !s.paths.iter().any(|p| p == trimmed) {
                s.paths.push(trimmed.to_owned());
            }
        }
        BackupAct::RemovePath { index } => {
            if s.paths.len() > 1 && *index < s.paths.len() {
                s.paths.remove(*index);
            }
        }
        BackupAct::ToggleExcludeGroup { id, on } => {
            let mut now = s.exclude_groups.clone().unwrap_or_else(olo_diskbackup::exclude::default_groups);
            now.retain(|g| g != id);
            if *on {
                now.push(id.clone());
            }
            s.exclude_groups = Some(now);
        }
        BackupAct::SetExcludes { patterns } => s.excludes = patterns.clone(),
        BackupAct::SetUploadKbs { kbs } => s.upload_kbs = *kbs,
        BackupAct::SetDownloadKbs { kbs } => s.download_kbs = *kbs,
        BackupAct::SetPriority { priority } => s.priority = *priority,
        BackupAct::SetInDeskbar { on } => s.in_deskbar = *on,
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_settings_act_updates_paths_without_dropping_last() {
        let mut s = Settings::default();
        assert_eq!(s.paths, vec!["~"]);
        assert!(apply_settings_act(&mut s, &BackupAct::RemovePath { index: 0 }));
        assert_eq!(s.paths, vec!["~"], "cannot remove the last backed-up folder");
        assert!(apply_settings_act(&mut s, &BackupAct::AddPath { path: " ~/src ".into() }));
        assert_eq!(s.paths, vec!["~", "~/src"]);
        assert!(apply_settings_act(&mut s, &BackupAct::AddPath { path: "~/src".into() }));
        assert_eq!(s.paths, vec!["~", "~/src"], "duplicate path ignored");
        assert!(apply_settings_act(&mut s, &BackupAct::RemovePath { index: 1 }));
        assert_eq!(s.paths, vec!["~"]);
    }
}

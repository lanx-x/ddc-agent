use crate::error::{DdcAgentError, Result};
use crate::input::InputSource;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StateOrigin {
    /// Observed directly from monitor via DDC read.
    Ddc,
    /// Recorded when ddc-agent successfully sent a DDC Set Input command.
    SetCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayState {
    pub display_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    pub input_code: u16,
    pub input_name: String,
    pub origin: StateOrigin,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cycle_inputs: Vec<u16>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedState {
    pub version: u32,
    pub displays: BTreeMap<String, DisplayState>,
}

impl PersistedState {
    pub fn new() -> Self {
        Self {
            version: 1,
            displays: BTreeMap::new(),
        }
    }
}

/// Thread-safe, disk-backed state store for caching last known display input sources.
pub struct StateStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl StateStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    /// Default macOS Application Support state file path:
    /// `~/Library/Application Support/ddc-agent/state.json`
    pub fn default_path() -> PathBuf {
        if let Ok(home) = std::env::var("HOME") {
            let mut p = PathBuf::from(home);
            #[cfg(target_os = "macos")]
            {
                p.push("Library");
                p.push("Application Support");
                p.push("ddc-agent");
            }
            #[cfg(not(target_os = "macos"))]
            {
                p.push(".config");
                p.push("ddc-agent");
            }
            p.push("state.json");
            return p;
        }
        PathBuf::from("ddc-agent-state.json")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_unlocked(&self) -> Result<PersistedState> {
        if !self.path.exists() {
            return Ok(PersistedState::new());
        }
        let content = fs::read_to_string(&self.path).map_err(|e| {
            DdcAgentError::StateError(format!(
                "Failed to read state file '{}': {}",
                self.path.display(),
                e
            ))
        })?;
        if content.trim().is_empty() {
            return Ok(PersistedState::new());
        }
        serde_json::from_str(&content).map_err(|e| {
            DdcAgentError::StateError(format!(
                "Failed to parse state file '{}': {}",
                self.path.display(),
                e
            ))
        })
    }

    fn save_unlocked(&self, state: &PersistedState) -> Result<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| {
                DdcAgentError::StateError(format!(
                    "Failed to create state directory '{}': {}",
                    parent.display(),
                    e
                ))
            })?;
        }

        let json = serde_json::to_string_pretty(state)
            .map_err(|e| DdcAgentError::StateError(format!("Failed to serialize state: {}", e)))?;

        let tmp_path = self.path.with_extension("json.tmp");
        fs::write(&tmp_path, json).map_err(|e| {
            DdcAgentError::StateError(format!(
                "Failed to write temporary state file '{}': {}",
                tmp_path.display(),
                e
            ))
        })?;
        fs::rename(&tmp_path, &self.path).map_err(|e| {
            DdcAgentError::StateError(format!(
                "Failed to atomically replace state file '{}': {}",
                self.path.display(),
                e
            ))
        })?;
        Ok(())
    }

    pub fn snapshot(&self) -> Result<PersistedState> {
        let _guard = self.lock.lock().unwrap();
        self.load_unlocked()
    }

    pub fn get_display(&self, display_id: &str) -> Result<Option<DisplayState>> {
        let _guard = self.lock.lock().unwrap();
        let state = self.load_unlocked()?;
        Ok(state.displays.get(display_id).cloned())
    }

    pub fn record_input(
        &self,
        display_id: &str,
        display_name: Option<String>,
        serial: Option<String>,
        input: InputSource,
        origin: StateOrigin,
    ) -> Result<DisplayState> {
        let _guard = self.lock.lock().unwrap();
        let mut state = self.load_unlocked()?;

        let existing_cycle = state
            .displays
            .get(display_id)
            .map(|d| d.cycle_inputs.clone())
            .unwrap_or_default();

        let entry = DisplayState {
            display_id: display_id.to_string(),
            display_name,
            serial,
            input_code: input.code,
            input_name: input.name(),
            origin,
            updated_at: Utc::now(),
            cycle_inputs: existing_cycle,
        };

        state.displays.insert(display_id.to_string(), entry.clone());
        self.save_unlocked(&state)?;
        Ok(entry)
    }

    pub fn set_cycle_inputs(&self, display_id: &str, inputs: Vec<InputSource>) -> Result<()> {
        let _guard = self.lock.lock().unwrap();
        let mut state = self.load_unlocked()?;
        let codes: Vec<u16> = inputs.into_iter().map(|i| i.code).collect();

        if let Some(entry) = state.displays.get_mut(display_id) {
            entry.cycle_inputs = codes;
        } else {
            state.displays.insert(
                display_id.to_string(),
                DisplayState {
                    display_id: display_id.to_string(),
                    display_name: None,
                    serial: None,
                    input_code: 0,
                    input_name: "unknown".into(),
                    origin: StateOrigin::SetCommand,
                    updated_at: Utc::now(),
                    cycle_inputs: codes,
                },
            );
        }
        self.save_unlocked(&state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_state_store_roundtrip() {
        let dir = tempdir().unwrap();
        let store = StateStore::new(dir.path().join("state.json"));

        assert!(store.get_display("disp-1").unwrap().is_none());

        let saved = store
            .record_input(
                "disp-1",
                Some("LG 4K".into()),
                Some("SN123".into()),
                InputSource::HDMI1,
                StateOrigin::SetCommand,
            )
            .unwrap();
        assert_eq!(saved.input_code, 0x11);
        assert_eq!(saved.input_name, "hdmi1");

        let loaded = store.get_display("disp-1").unwrap().unwrap();
        assert_eq!(loaded.input_code, 0x11);
        assert_eq!(loaded.display_name.as_deref(), Some("LG 4K"));
    }
}

use crate::ddc::{DdcBackend, DisplayInfo, VCP_INPUT_SOURCE, VcpValue};
use crate::error::{DdcAgentError, Result};
use crate::input::InputSource;
use crate::state::{DisplayState, PersistedState, StateOrigin, StateStore};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputReadSource {
    /// Read directly from monitor via DDC/CI.
    Ddc,
    /// Returned from internal persisted state because DDC read failed or returned 0.
    Cached,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplaySummary {
    #[serde(flatten)]
    pub display: DisplayInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_state: Option<DisplayState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputStatus {
    pub display: DisplayInfo,
    pub input_code: u16,
    pub input_hex: String,
    pub input_name: String,
    pub source: InputReadSource,
    pub updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ddc_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CycleResult {
    #[serde(flatten)]
    pub status: InputStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_input_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_input_code: Option<u16>,
    pub cycle_inputs: Vec<String>,
}

/// Core application service coordinating embedded DDC/CI operations and internal state fallback.
pub struct DdcService {
    backend: Arc<dyn DdcBackend>,
    state: Arc<StateStore>,
}

impl DdcService {
    pub fn new(backend: Arc<dyn DdcBackend>, state: Arc<StateStore>) -> Self {
        Self { backend, state }
    }

    pub fn state_store(&self) -> &StateStore {
        &self.state
    }

    pub fn list_displays(&self) -> Result<Vec<DisplaySummary>> {
        let displays = self.backend.list_displays()?;
        let snapshot = self.state.snapshot().unwrap_or_default();

        Ok(displays
            .into_iter()
            .map(|display| {
                let cached_state = snapshot.displays.get(&display.id).cloned();
                DisplaySummary {
                    display,
                    cached_state,
                }
            })
            .collect())
    }

    pub fn resolve_display(&self, selector: Option<&str>) -> Result<DisplayInfo> {
        let displays = self.backend.list_displays()?;
        if displays.is_empty() {
            return Err(DdcAgentError::NoDisplaysFound);
        }

        let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(displays.into_iter().next().unwrap());
        };

        // 1. Exact ID match
        if let Some(d) = displays.iter().find(|d| d.id.eq_ignore_ascii_case(raw)) {
            return Ok(d.clone());
        }

        // 2. 1-based index match
        if let Ok(idx) = raw.parse::<usize>()
            && let Some(d) = displays.iter().find(|d| d.index == idx)
        {
            return Ok(d.clone());
        }

        // 3. Name or serial substring match
        let lower = raw.to_lowercase();
        if let Some(d) = displays.iter().find(|d| {
            d.name.to_lowercase().contains(&lower)
                || d.serial
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(&lower))
        }) {
            return Ok(d.clone());
        }

        Err(DdcAgentError::DisplayNotFound(raw.to_string()))
    }

    /// Get the current input source for a display.
    /// Attempts a live DDC read first; if unavailable or invalid, falls back to internal state.
    pub fn get_input(&self, selector: Option<&str>) -> Result<InputStatus> {
        let disp = self.resolve_display(selector)?;

        match self.backend.get_vcp(&disp.id, VCP_INPUT_SOURCE) {
            Ok(vcp) if vcp.current != 0 => {
                let input = InputSource::from_ddc_reading(vcp.current);
                let now = Utc::now();
                if let Err(e) = self.state.record_input(
                    &disp.id,
                    Some(disp.name.clone()),
                    disp.serial.clone(),
                    input,
                    StateOrigin::Ddc,
                ) {
                    warn!("Failed to persist DDC input state: {}", e);
                }
                Ok(InputStatus {
                    display: disp,
                    input_code: input.code,
                    input_hex: input.hex(),
                    input_name: input.name(),
                    source: InputReadSource::Ddc,
                    updated_at: now,
                    ddc_error: None,
                })
            }
            other => {
                let reason = match other {
                    Ok(_) => "Monitor returned input code 0x00 (unreported)".to_string(),
                    Err(e) => e.to_string(),
                };
                warn!(
                    display_id = %disp.id,
                    reason = %reason,
                    "DDC input read unavailable; falling back to internal state"
                );

                if let Some(cached) = self.state.get_display(&disp.id)?
                    && cached.input_code != 0
                {
                    let input = InputSource::from_code(cached.input_code);
                    return Ok(InputStatus {
                        display: disp,
                        input_code: input.code,
                        input_hex: input.hex(),
                        input_name: input.name(),
                        source: InputReadSource::Cached,
                        updated_at: cached.updated_at,
                        ddc_error: Some(reason),
                    });
                }

                Err(DdcAgentError::InputUnavailable {
                    display_id: disp.id,
                    reason,
                })
            }
        }
    }

    /// Switch the display input source via DDC/CI and record it in internal state.
    pub fn set_input(&self, selector: Option<&str>, input: InputSource) -> Result<InputStatus> {
        let disp = self.resolve_display(selector)?;
        info!(
            display_id = %disp.id,
            display_name = %disp.name,
            input = %input,
            "Switching display input source"
        );

        self.backend
            .set_vcp(&disp.id, VCP_INPUT_SOURCE, input.code)?;

        let saved = self.state.record_input(
            &disp.id,
            Some(disp.name.clone()),
            disp.serial.clone(),
            input,
            StateOrigin::SetCommand,
        )?;

        Ok(InputStatus {
            display: disp,
            input_code: input.code,
            input_hex: input.hex(),
            input_name: input.name(),
            source: InputReadSource::Ddc,
            updated_at: saved.updated_at,
            ddc_error: None,
        })
    }

    /// Cycle to the next input source in the provided (or previously saved) list.
    /// Uses live DDC read if available, otherwise falls back to internal saved state.
    pub fn cycle_input(
        &self,
        selector: Option<&str>,
        inputs: Option<Vec<InputSource>>,
    ) -> Result<CycleResult> {
        let display = self.resolve_display(selector)?;

        let cycle_list: Vec<InputSource> = match inputs {
            Some(list) if !list.is_empty() => {
                // Remember this cycle list for convenience on subsequent calls.
                let _ = self.state.set_cycle_inputs(&display.id, list.clone());
                list
            }
            _ => {
                let cached = self.state.get_display(&display.id)?;
                let saved_codes = cached.map(|c| c.cycle_inputs).unwrap_or_default();
                if saved_codes.is_empty() {
                    return Err(DdcAgentError::EmptyCycleList);
                }
                saved_codes
                    .into_iter()
                    .map(InputSource::from_code)
                    .collect()
            }
        };

        let current_opt = self.get_input(Some(&display.id)).ok();
        let next_input = match &current_opt {
            Some(cur) => {
                if let Some(pos) = cycle_list.iter().position(|i| i.code == cur.input_code) {
                    cycle_list[(pos + 1) % cycle_list.len()]
                } else {
                    cycle_list[0]
                }
            }
            None => cycle_list[0],
        };

        let status = self.set_input(Some(&display.id), next_input)?;

        Ok(CycleResult {
            status,
            previous_input_name: current_opt.as_ref().map(|c| c.input_name.clone()),
            previous_input_code: current_opt.as_ref().map(|c| c.input_code),
            cycle_inputs: cycle_list.iter().map(|i| i.name()).collect(),
        })
    }

    pub fn get_vcp(&self, selector: Option<&str>, vcp_code: u8) -> Result<(DisplayInfo, VcpValue)> {
        let display = self.resolve_display(selector)?;
        let val = self.backend.get_vcp(&display.id, vcp_code)?;
        Ok((display, val))
    }

    pub fn set_vcp(&self, selector: Option<&str>, vcp_code: u8, value: u16) -> Result<DisplayInfo> {
        let display = self.resolve_display(selector)?;
        self.backend.set_vcp(&display.id, vcp_code, value)?;
        if vcp_code == VCP_INPUT_SOURCE {
            let input = InputSource::from_code(value);
            let _ = self.state.record_input(
                &display.id,
                Some(display.name.clone()),
                display.serial.clone(),
                input,
                StateOrigin::SetCommand,
            );
        }
        Ok(display)
    }

    pub fn state_snapshot(&self) -> Result<PersistedState> {
        self.state.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddc::mock::MockDdcBackend;
    use tempfile::tempdir;

    #[test]
    fn test_ddc_read_and_fallback_to_internal_state() {
        let dir = tempdir().unwrap();
        let store = Arc::new(StateStore::new(dir.path().join("state.json")));
        let mock = Arc::new(MockDdcBackend::new_with_fallback_display());
        let svc = DdcService::new(mock.clone(), store);

        // Display 1 supports DDC read
        let status = svc.get_input(Some("mock-1")).unwrap();
        assert_eq!(status.source, InputReadSource::Ddc);
        assert_eq!(status.input_code, InputSource::DP1.code);

        // Display 2 does NOT support DDC read, and has no cache yet -> InputUnavailable
        assert!(matches!(
            svc.get_input(Some("mock-2")),
            Err(DdcAgentError::InputUnavailable { .. })
        ));

        // After setting input on Display 2, internal state is saved
        let set_res = svc.set_input(Some("mock-2"), InputSource::HDMI1).unwrap();
        assert_eq!(set_res.input_code, InputSource::HDMI1.code);

        // Now get_input on Display 2 falls back to cached state!
        let cached_res = svc.get_input(Some("mock-2")).unwrap();
        assert_eq!(cached_res.source, InputReadSource::Cached);
        assert_eq!(cached_res.input_code, InputSource::HDMI1.code);
        assert!(cached_res.ddc_error.is_some());

        // Cycling on Display 2 works seamlessly using the cached state!
        let cycle1 = svc
            .cycle_input(
                Some("mock-2"),
                Some(vec![InputSource::HDMI1, InputSource::DP1, InputSource::USBC1]),
            )
            .unwrap();
        assert_eq!(cycle1.previous_input_code, Some(InputSource::HDMI1.code));
        assert_eq!(cycle1.status.input_code, InputSource::DP1.code);

        // Cycling again without specifying inputs reuses the saved cycle list!
        let cycle2 = svc.cycle_input(Some("mock-2"), None).unwrap();
        assert_eq!(cycle2.previous_input_code, Some(InputSource::DP1.code));
        assert_eq!(cycle2.status.input_code, InputSource::USBC1.code);
    }
}

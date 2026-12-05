use crate::ddc::{DdcBackend, DisplayInfo, VCP_INPUT_SOURCE, VcpValue};
use crate::error::{DdcAgentError, Result};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Clone)]
struct MockDisplay {
    info: DisplayInfo,
    vcp_values: HashMap<u8, VcpValue>,
    fail_input_read: bool,
}

/// In-memory mock DDC backend for testing CLI, HTTP API, and state fallback without hardware.
pub struct MockDdcBackend {
    displays: Mutex<Vec<MockDisplay>>,
}

impl MockDdcBackend {
    pub fn new_with_fallback_display() -> Self {
        let mut vcp1 = HashMap::new();
        vcp1.insert(
            VCP_INPUT_SOURCE,
            VcpValue {
                code: VCP_INPUT_SOURCE,
                current: 0x0F, // DisplayPort 1
                max: 0x1B,
            },
        );
        vcp1.insert(
            0x10,
            VcpValue {
                code: 0x10,
                current: 75,
                max: 100,
            },
        );

        let vcp2 = HashMap::new();

        Self {
            displays: Mutex::new(vec![
                MockDisplay {
                    info: DisplayInfo {
                        id: "mock-1".into(),
                        index: 1,
                        name: "Mock LG UltraFine 4K".into(),
                        manufacturer: Some("GSM".into()),
                        serial: Some("MOCK-SN-001".into()),
                        product_id: Some(0x5B11),
                        backend: "mock".into(),
                    },
                    vcp_values: vcp1,
                    fail_input_read: false,
                },
                MockDisplay {
                    info: DisplayInfo {
                        id: "mock-2".into(),
                        index: 2,
                        name: "Mock Dell U2723QE (No Input Read)".into(),
                        manufacturer: Some("DEL".into()),
                        serial: Some("MOCK-SN-002".into()),
                        product_id: Some(0x4234),
                        backend: "mock".into(),
                    },
                    vcp_values: vcp2,
                    fail_input_read: true,
                },
            ]),
        }
    }

    pub fn set_fail_input_read(&self, display_id: &str, fail: bool) {
        let mut displays = self.displays.lock().unwrap();
        if let Some(d) = displays.iter_mut().find(|d| d.info.id == display_id) {
            d.fail_input_read = fail;
        }
    }

    fn resolve_index(displays: &[MockDisplay], display_id: &str) -> Result<usize> {
        if displays.is_empty() {
            return Err(DdcAgentError::NoDisplaysFound);
        }
        let needle = display_id.trim();
        if let Some(pos) = displays
            .iter()
            .position(|d| d.info.id.eq_ignore_ascii_case(needle))
        {
            return Ok(pos);
        }
        if let Ok(idx) = needle.parse::<usize>()
            && let Some(pos) = displays.iter().position(|d| d.info.index == idx)
        {
            return Ok(pos);
        }
        let lower = needle.to_lowercase();
        if let Some(pos) = displays.iter().position(|d| {
            d.info.name.to_lowercase().contains(&lower)
                || d.info
                    .serial
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(&lower))
        }) {
            return Ok(pos);
        }
        Err(DdcAgentError::DisplayNotFound(display_id.to_string()))
    }
}

impl Default for MockDdcBackend {
    fn default() -> Self {
        Self::new_with_fallback_display()
    }
}

impl DdcBackend for MockDdcBackend {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>> {
        let displays = self.displays.lock().unwrap();
        Ok(displays.iter().map(|d| d.info.clone()).collect())
    }

    fn get_vcp(&self, display_id: &str, vcp_code: u8) -> Result<VcpValue> {
        let displays = self.displays.lock().unwrap();
        let pos = Self::resolve_index(&displays, display_id)?;
        let disp = &displays[pos];
        if vcp_code == VCP_INPUT_SOURCE && disp.fail_input_read {
            return Err(DdcAgentError::DdcError(
                "Simulated monitor does not support reading VCP 0x60".into(),
            ));
        }
        disp.vcp_values.get(&vcp_code).copied().ok_or_else(|| {
            DdcAgentError::DdcError(format!("VCP 0x{:02X} not readable on mock display", vcp_code))
        })
    }

    fn set_vcp(&self, display_id: &str, vcp_code: u8, value: u16) -> Result<()> {
        let mut displays = self.displays.lock().unwrap();
        let pos = Self::resolve_index(&displays, display_id)?;
        let disp = &mut displays[pos];
        let entry = disp.vcp_values.entry(vcp_code).or_insert(VcpValue {
            code: vcp_code,
            current: value,
            max: 0xFF,
        });
        entry.current = value;
        Ok(())
    }
}

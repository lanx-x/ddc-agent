#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod macos_arm64;

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
pub mod macos_x86_64;

pub mod mock;

use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// VESA MCCS VCP code for Input Source Select.
pub const VCP_INPUT_SOURCE: u8 = 0x60;

/// DDC/CI 7-bit I2C slave address (0x6E >> 1).
pub const DDC_I2C_CHIP_ADDR: u32 = 0x37;

/// DDC/CI host source / data address.
pub const DDC_DATA_ADDR: u32 = 0x51;

/// Information about a detected external DDC-capable display.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayInfo {
    /// Stable identifier used to address this display (e.g. registry ID, serial, or index).
    pub id: String,
    /// 1-based display index in enumeration order.
    pub index: usize,
    /// Human-readable display name (from EDID / IORegistry if available).
    pub name: String,
    /// Optional manufacturer ID or name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    /// Optional serial number string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Optional product ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_id: Option<u32>,
    /// Backend transport description (e.g. "IOAVService", "IOI2CInterface", "mock").
    pub backend: String,
}

/// Raw VCP feature reading returned by a monitor.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct VcpValue {
    pub code: u8,
    pub current: u16,
    pub max: u16,
}

/// Trait abstracting low-level DDC/CI communication with displays.
pub trait DdcBackend: Send + Sync {
    /// Enumerate all external DDC-capable displays.
    fn list_displays(&self) -> Result<Vec<DisplayInfo>>;

    /// Read a VCP feature value from the display identified by `display_id`.
    fn get_vcp(&self, display_id: &str, vcp_code: u8) -> Result<VcpValue>;

    /// Write a VCP feature value to the display identified by `display_id`.
    fn set_vcp(&self, display_id: &str, vcp_code: u8, value: u16) -> Result<()>;
}

/// Build a DDC/CI "Get VCP Feature" (0x01) payload for I2C write to data address 0x51.
pub fn build_get_vcp_packet(vcp_code: u8) -> [u8; 4] {
    let mut pkt = [0x82, 0x01, vcp_code, 0x00];
    pkt[3] = ddc_write_checksum(&pkt[..3]);
    pkt
}

/// Build a DDC/CI "Set VCP Feature" (0x03) payload for I2C write to data address 0x51.
pub fn build_set_vcp_packet(vcp_code: u8, value: u16) -> [u8; 6] {
    let hi = ((value >> 8) & 0xFF) as u8;
    let lo = (value & 0xFF) as u8;
    let mut pkt = [0x84, 0x03, vcp_code, hi, lo, 0x00];
    pkt[5] = ddc_write_checksum(&pkt[..5]);
    pkt
}

/// Compute DDC/CI XOR checksum for a host-to-display packet (implicitly prefixed by 0x6E, 0x51).
pub fn ddc_write_checksum(payload: &[u8]) -> u8 {
    let mut chk: u8 = 0x6E ^ 0x51;
    for &b in payload {
        chk ^= b;
    }
    chk
}

/// Parse and validate a 11-or-12-byte DDC/CI "VCP Feature Reply" (0x02) buffer.
pub fn parse_vcp_reply(reply: &[u8], expected_vcp: u8) -> std::result::Result<VcpValue, String> {
    if reply.len() < 11 {
        return Err(format!("DDC reply too short: {} bytes", reply.len()));
    }
    if reply[0] != 0x6E {
        return Err(format!(
            "Unexpected DDC reply source address: 0x{:02X} (expected 0x6E)",
            reply[0]
        ));
    }
    if reply[2] != 0x02 {
        return Err(format!(
            "Unexpected DDC reply opcode: 0x{:02X} (expected 0x02)",
            reply[2]
        ));
    }
    if reply[3] != 0x00 {
        return Err(format!(
            "Monitor reported VCP error code 0x{:02X} for VCP 0x{:02X}",
            reply[3], expected_vcp
        ));
    }
    if reply[4] != expected_vcp {
        return Err(format!(
            "VCP code mismatch in reply: got 0x{:02X}, expected 0x{:02X}",
            reply[4], expected_vcp
        ));
    }

    let mut chk: u8 = 0x50;
    for &b in &reply[..10] {
        chk ^= b;
    }
    if chk != reply[10] {
        return Err(format!(
            "DDC reply checksum mismatch: computed 0x{:02X}, got 0x{:02X}",
            chk, reply[10]
        ));
    }

    let max = ((reply[6] as u16) << 8) | (reply[7] as u16);
    let current = ((reply[8] as u16) << 8) | (reply[9] as u16);

    Ok(VcpValue {
        code: expected_vcp,
        current,
        max,
    })
}

/// Create the default DDC backend for the current platform, or a mock backend if requested.
pub fn create_backend(use_mock: bool) -> Result<Arc<dyn DdcBackend>> {
    if use_mock {
        return Ok(Arc::new(mock::MockDdcBackend::default()));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok(Arc::new(macos_arm64::MacOsArm64Backend::new()))
    }

    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Ok(Arc::new(macos_x86_64::MacOsX86Backend::new()))
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err(crate::error::DdcAgentError::UnsupportedPlatform(
            "Native DDC backend currently supports macOS (Apple Silicon & Intel). Use --mock for testing.".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_get_vcp_packet() {
        let pkt = build_get_vcp_packet(0x60);
        // 0x6E ^ 0x51 = 0x3F; 0x3F ^ 0x82 = 0xBD; 0xBD ^ 0x01 = 0xBC; 0xBC ^ 0x60 = 0xDC
        assert_eq!(pkt, [0x82, 0x01, 0x60, 0xDC]);
    }

    #[test]
    fn test_build_set_vcp_packet() {
        let pkt = build_set_vcp_packet(0x60, 0x0011);
        // 0x6E ^ 0x51 ^ 0x84 ^ 0x03 ^ 0x60 ^ 0x00 ^ 0x11
        let expected_chk = 0x6E ^ 0x51 ^ 0x84 ^ 0x03 ^ 0x60 ^ 0x00 ^ 0x11;
        assert_eq!(pkt, [0x84, 0x03, 0x60, 0x00, 0x11, expected_chk]);
    }

    #[test]
    fn test_parse_vcp_reply_valid() {
        let mut reply = [0x6E, 0x88, 0x02, 0x00, 0x60, 0x00, 0x00, 0x1B, 0x00, 0x11, 0x00, 0x00];
        let mut chk = 0x50u8;
        for &b in &reply[..10] {
            chk ^= b;
        }
        reply[10] = chk;

        let val = parse_vcp_reply(&reply, 0x60).expect("valid reply");
        assert_eq!(val.code, 0x60);
        assert_eq!(val.current, 0x0011);
        assert_eq!(val.max, 0x001B);
    }

    #[test]
    fn test_parse_vcp_reply_bad_checksum() {
        let reply = [0x6E, 0x88, 0x02, 0x00, 0x60, 0x00, 0x00, 0x1B, 0x00, 0x11, 0xFF, 0x00];
        assert!(parse_vcp_reply(&reply, 0x60).is_err());
    }
}

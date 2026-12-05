use crate::error::{DdcAgentError, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Standard VESA MCCS VCP 0x60 Input Source codes, plus vendor-specific/custom raw codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InputSource {
    /// Raw VCP 0x60 value (e.g. 0x11 for HDMI 1, 0x0F for DisplayPort 1, 0x1B for USB-C).
    pub code: u16,
}

impl InputSource {
    pub const VGA1: Self = Self { code: 0x01 };
    pub const VGA2: Self = Self { code: 0x02 };
    pub const DVI1: Self = Self { code: 0x03 };
    pub const DVI2: Self = Self { code: 0x04 };
    pub const COMPOSITE1: Self = Self { code: 0x05 };
    pub const COMPOSITE2: Self = Self { code: 0x06 };
    pub const SVIDEO1: Self = Self { code: 0x07 };
    pub const SVIDEO2: Self = Self { code: 0x08 };
    pub const TUNER1: Self = Self { code: 0x09 };
    pub const TUNER2: Self = Self { code: 0x0A };
    pub const TUNER3: Self = Self { code: 0x0B };
    pub const COMPONENT1: Self = Self { code: 0x0C };
    pub const COMPONENT2: Self = Self { code: 0x0D };
    pub const COMPONENT3: Self = Self { code: 0x0E };
    pub const DP1: Self = Self { code: 0x0F };
    pub const DP2: Self = Self { code: 0x10 };
    pub const HDMI1: Self = Self { code: 0x11 };
    pub const HDMI2: Self = Self { code: 0x12 };
    pub const HDMI3: Self = Self { code: 0x13 };
    pub const HDMI4: Self = Self { code: 0x14 };
    /// Commonly used by LG, Dell, BenQ, and others for USB-C / Thunderbolt input.
    pub const USBC1: Self = Self { code: 0x1B };
    pub const USBC2: Self = Self { code: 0x1C };

    pub fn from_code(code: u16) -> Self {
        Self { code }
    }

    /// Some monitors put vendor flags in the upper byte of VCP 0x60 responses (e.g. 0x0F11 for HDMI1).
    /// When the full value is unrecognized, check if the lower byte matches a known standard code.
    pub fn from_ddc_reading(raw: u16) -> Self {
        if Self::name_for_exact_code(raw).is_some() {
            Self { code: raw }
        } else {
            let low = raw & 0x00FF;
            if low != 0 && Self::name_for_exact_code(low).is_some() {
                Self { code: low }
            } else {
                Self { code: raw }
            }
        }
    }

    fn name_for_exact_code(code: u16) -> Option<&'static str> {
        match code {
            0x01 => Some("vga1"),
            0x02 => Some("vga2"),
            0x03 => Some("dvi1"),
            0x04 => Some("dvi2"),
            0x05 => Some("composite1"),
            0x06 => Some("composite2"),
            0x07 => Some("svideo1"),
            0x08 => Some("svideo2"),
            0x09 => Some("tuner1"),
            0x0A => Some("tuner2"),
            0x0B => Some("tuner3"),
            0x0C => Some("component1"),
            0x0D => Some("component2"),
            0x0E => Some("component3"),
            0x0F => Some("dp1"),
            0x10 => Some("dp2"),
            0x11 => Some("hdmi1"),
            0x12 => Some("hdmi2"),
            0x13 => Some("hdmi3"),
            0x14 => Some("hdmi4"),
            0x1B => Some("usbc1"),
            0x1C => Some("usbc2"),
            _ => None,
        }
    }

    pub fn name(&self) -> String {
        if let Some(n) = Self::name_for_exact_code(self.code) {
            n.to_string()
        } else {
            format!("0x{:02X}", self.code)
        }
    }

    pub fn hex(&self) -> String {
        format!("0x{:02X}", self.code)
    }

    /// List of common named inputs for documentation / CLI help.
    pub fn known_inputs() -> &'static [(&'static str, u16)] {
        &[
            ("vga1", 0x01),
            ("vga2", 0x02),
            ("dvi1", 0x03),
            ("dvi2", 0x04),
            ("dp1", 0x0F),
            ("dp2", 0x10),
            ("hdmi1", 0x11),
            ("hdmi2", 0x12),
            ("hdmi3", 0x13),
            ("hdmi4", 0x14),
            ("usbc1", 0x1B),
            ("usbc2", 0x1C),
        ]
    }
}

impl fmt::Display for InputSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (0x{:02X})", self.name(), self.code)
    }
}

impl FromStr for InputSource {
    type Err = DdcAgentError;

    fn from_str(s: &str) -> Result<Self> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(DdcAgentError::InvalidInputSource(
                "Input source cannot be empty".into(),
            ));
        }

        // Hex notation: 0x11 or 0X1B
        if let Some(hex) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            let code = u16::from_str_radix(hex, 16)
                .map_err(|_| DdcAgentError::InvalidInputSource(trimmed.to_string()))?;
            return Ok(Self { code });
        }

        // Decimal notation: 17, 15, 27
        if let Ok(code) = trimmed.parse::<u16>() {
            return Ok(Self { code });
        }

        // Normalize friendly names: lowercase and strip '-', '_', ' '
        let norm: String = trimmed
            .chars()
            .filter(|c| !matches!(c, '-' | '_' | ' '))
            .map(|c| c.to_ascii_lowercase())
            .collect();

        let code = match norm.as_str() {
            "vga" | "vga1" | "analog1" => 0x01,
            "vga2" | "analog2" => 0x02,
            "dvi" | "dvi1" => 0x03,
            "dvi2" => 0x04,
            "composite" | "composite1" => 0x05,
            "composite2" => 0x06,
            "svideo" | "svideo1" => 0x07,
            "svideo2" => 0x08,
            "tuner" | "tuner1" => 0x09,
            "tuner2" => 0x0A,
            "tuner3" => 0x0B,
            "component" | "component1" => 0x0C,
            "component2" => 0x0D,
            "component3" => 0x0E,
            "dp" | "dp1" | "displayport" | "displayport1" => 0x0F,
            "dp2" | "displayport2" => 0x10,
            "hdmi" | "hdmi1" => 0x11,
            "hdmi2" => 0x12,
            "hdmi3" => 0x13,
            "hdmi4" => 0x14,
            "usbc" | "usbc1" | "typec" | "typec1" | "thunderbolt" | "tb" | "tb1" => 0x1B,
            "usbc2" | "typec2" | "tb2" => 0x1C,
            _ => {
                return Err(DdcAgentError::InvalidInputSource(format!(
                    "'{}' (use e.g. hdmi1, hdmi2, dp1, dp2, usbc1, dvi1, vga1, or hex like 0x11)",
                    trimmed
                )));
            }
        };

        Ok(Self { code })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_input_names_and_numbers() {
        assert_eq!("hdmi1".parse::<InputSource>().unwrap(), InputSource::HDMI1);
        assert_eq!("HDMI-2".parse::<InputSource>().unwrap(), InputSource::HDMI2);
        assert_eq!(
            "DisplayPort 1".parse::<InputSource>().unwrap(),
            InputSource::DP1
        );
        assert_eq!("usb-c".parse::<InputSource>().unwrap(), InputSource::USBC1);
        assert_eq!("0x11".parse::<InputSource>().unwrap(), InputSource::HDMI1);
        assert_eq!("15".parse::<InputSource>().unwrap(), InputSource::DP1);
        assert_eq!("0xD0".parse::<InputSource>().unwrap().code, 0xD0);
        assert!("invalid-port".parse::<InputSource>().is_err());
    }

    #[test]
    fn test_from_ddc_reading_masks_vendor_high_byte() {
        assert_eq!(InputSource::from_ddc_reading(0x0F11), InputSource::HDMI1);
        assert_eq!(InputSource::from_ddc_reading(0x000F), InputSource::DP1);
        assert_eq!(InputSource::from_ddc_reading(0x00D0).code, 0x00D0);
    }
}

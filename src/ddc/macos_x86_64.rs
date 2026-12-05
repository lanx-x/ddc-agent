use crate::ddc::{
    DdcBackend, DisplayInfo, VcpValue, build_get_vcp_packet, build_set_vcp_packet, parse_vcp_reply,
};
use crate::error::{DdcAgentError, Result};
use std::ffi::{CString, c_char, c_void};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

type MachPort = u32;
type KernReturn = i32;
type IoReturn = i32;
type IoObject = u32;
type IoIterator = IoObject;
type IoService = IoObject;
type IoConnect = IoObject;
type CfDictionaryRef = *const c_void;
type CfMutableDictionaryRef = *mut c_void;

const K_IO_MAIN_PORT_DEFAULT: MachPort = 0;
const KERN_SUCCESS: KernReturn = 0;
const K_IO_RETURN_SUCCESS: IoReturn = 0;
const K_IO_I2C_SIMPLE_TRANSACTION_TYPE: u32 = 1;
const K_IO_I2C_DDC_CI_REPLY_TRANSACTION_TYPE: u32 = 2;
const K_IO_I2C_NO_TRANSACTION_TYPE: u32 = 0;

#[repr(C)]
struct IoI2cRequest {
    send_transaction_type: u32,
    reply_transaction_type: u32,
    send_address: u32,
    reply_address: u32,
    send_sub_address: u8,
    reply_sub_address: u8,
    _pad0: [u8; 2],
    min_reply_delay: u64,
    result: IoReturn,
    comm_flags: u32,
    send_bytes: u32,
    reply_bytes: u32,
    send_buffer: u64,
    reply_buffer: u64,
    completion: u64,
    _reserved: [u32; 5],
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CfMutableDictionaryRef;
    fn IOServiceGetMatchingServices(
        main_port: MachPort,
        matching: CfDictionaryRef,
        existing: *mut IoIterator,
    ) -> KernReturn;
    fn IOIteratorNext(iterator: IoIterator) -> IoObject;
    fn IOObjectRelease(object: IoObject) -> KernReturn;
    fn IORegistryEntryGetRegistryEntryID(entry: IoObject, entry_id: *mut u64) -> KernReturn;
    fn IOFBGetI2CInterfaceCount(framebuffer: IoService, count: *mut u32) -> IoReturn;
    fn IOFBCopyI2CInterfaceForBus(
        framebuffer: IoService,
        bus: u32,
        interface: *mut IoService,
    ) -> IoReturn;
    fn IOI2CInterfaceOpen(
        interface: IoService,
        options: u32,
        connect: *mut IoConnect,
    ) -> IoReturn;
    fn IOI2CInterfaceClose(connect: IoConnect, options: u32) -> IoReturn;
    fn IOI2CSendRequest(connect: IoConnect, options: u32, request: *mut IoI2cRequest) -> IoReturn;
}

struct DiscoveredIntelDisplay {
    info: DisplayInfo,
    interface: IoService,
}

impl Drop for DiscoveredIntelDisplay {
    fn drop(&mut self) {
        if self.interface != 0 {
            unsafe {
                IOObjectRelease(self.interface);
            }
        }
    }
}

/// Native Intel macOS DDC/CI backend using IOKit's `IOFramebuffer` and `IOI2CInterface`.
pub struct MacOsX86Backend {
    bus_lock: Mutex<()>,
}

impl MacOsX86Backend {
    pub fn new() -> Self {
        Self {
            bus_lock: Mutex::new(()),
        }
    }

    fn discover_displays(&self) -> Result<Vec<DiscoveredIntelDisplay>> {
        let class_name = CString::new("IOFramebuffer")
            .map_err(|e| DdcAgentError::DdcError(e.to_string()))?;
        let matching = unsafe { IOServiceMatching(class_name.as_ptr()) };
        if matching.is_null() {
            return Err(DdcAgentError::DdcError(
                "IOServiceMatching(\"IOFramebuffer\") returned null".into(),
            ));
        }

        let mut iterator: IoIterator = 0;
        let kr = unsafe {
            IOServiceGetMatchingServices(
                K_IO_MAIN_PORT_DEFAULT,
                matching as CfDictionaryRef,
                &mut iterator,
            )
        };
        if kr != KERN_SUCCESS {
            return Err(DdcAgentError::DdcError(format!(
                "IOServiceGetMatchingServices failed: 0x{:08X}",
                kr
            )));
        }

        let mut displays = Vec::new();
        let mut idx = 0usize;

        loop {
            let fb = unsafe { IOIteratorNext(iterator) };
            if fb == 0 {
                break;
            }

            let mut bus_count: u32 = 0;
            let ret = unsafe { IOFBGetI2CInterfaceCount(fb, &mut bus_count) };
            if ret == K_IO_RETURN_SUCCESS && bus_count > 0 {
                for bus in 0..bus_count {
                    let mut iface: IoService = 0;
                    if unsafe { IOFBCopyI2CInterfaceForBus(fb, bus, &mut iface) }
                        == K_IO_RETURN_SUCCESS
                        && iface != 0
                    {
                        let mut reg_id: u64 = 0;
                        let _ = unsafe { IORegistryEntryGetRegistryEntryID(fb, &mut reg_id) };
                        idx += 1;
                        let id = if reg_id != 0 {
                            format!("0x{:x}-bus{}", reg_id, bus)
                        } else {
                            idx.to_string()
                        };
                        displays.push(DiscoveredIntelDisplay {
                            info: DisplayInfo {
                                id,
                                index: idx,
                                name: format!("External Display {}", idx),
                                manufacturer: None,
                                serial: None,
                                product_id: None,
                                backend: "IOI2CInterface (Intel macOS)".into(),
                            },
                            interface: iface,
                        });
                    }
                }
            }

            unsafe {
                IOObjectRelease(fb);
            }
        }

        unsafe {
            IOObjectRelease(iterator);
        }

        Ok(displays)
    }

    fn find_display(&self, display_id: &str) -> Result<DiscoveredIntelDisplay> {
        let displays = self.discover_displays()?;
        if displays.is_empty() {
            return Err(DdcAgentError::NoDisplaysFound);
        }
        let needle = display_id.trim();
        if let Some(pos) = displays
            .iter()
            .position(|d| d.info.id.eq_ignore_ascii_case(needle))
        {
            return Ok(displays.into_iter().nth(pos).unwrap());
        }
        if let Ok(idx) = needle.parse::<usize>()
            && let Some(pos) = displays.iter().position(|d| d.info.index == idx)
        {
            return Ok(displays.into_iter().nth(pos).unwrap());
        }
        Err(DdcAgentError::DisplayNotFound(display_id.to_string()))
    }
}

impl Default for MacOsX86Backend {
    fn default() -> Self {
        Self::new()
    }
}

impl DdcBackend for MacOsX86Backend {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>> {
        let _guard = self.bus_lock.lock().unwrap();
        Ok(self
            .discover_displays()?
            .into_iter()
            .map(|d| d.info)
            .collect())
    }

    fn get_vcp(&self, display_id: &str, vcp_code: u8) -> Result<VcpValue> {
        let _guard = self.bus_lock.lock().unwrap();
        let disp = self.find_display(display_id)?;

        let mut connect: IoConnect = 0;
        let ret = unsafe { IOI2CInterfaceOpen(disp.interface, 0, &mut connect) };
        if ret != K_IO_RETURN_SUCCESS {
            return Err(DdcAgentError::DdcError(format!(
                "IOI2CInterfaceOpen failed: 0x{:08X}",
                ret
            )));
        }

        let mut pkt = [0u8; 5];
        pkt[0] = 0x51;
        pkt[1..5].copy_from_slice(&build_get_vcp_packet(vcp_code));

        let mut reply = [0u8; 12];
        let mut req = IoI2cRequest {
            send_transaction_type: K_IO_I2C_SIMPLE_TRANSACTION_TYPE,
            reply_transaction_type: K_IO_I2C_DDC_CI_REPLY_TRANSACTION_TYPE,
            send_address: 0x6E,
            reply_address: 0x6F,
            send_sub_address: 0,
            reply_sub_address: 0,
            _pad0: [0; 2],
            min_reply_delay: 45_000_000, // 45ms in ns
            result: 0,
            comm_flags: 0,
            send_bytes: pkt.len() as u32,
            reply_bytes: reply.len() as u32,
            send_buffer: pkt.as_ptr() as u64,
            reply_buffer: reply.as_mut_ptr() as u64,
            completion: 0,
            _reserved: [0; 5],
        };

        let send_ret = unsafe { IOI2CSendRequest(connect, 0, &mut req) };
        unsafe {
            IOI2CInterfaceClose(connect, 0);
        }

        if send_ret != K_IO_RETURN_SUCCESS || req.result != K_IO_RETURN_SUCCESS {
            return Err(DdcAgentError::DdcError(format!(
                "IOI2CSendRequest failed (ret=0x{:08X}, result=0x{:08X})",
                send_ret, req.result
            )));
        }

        parse_vcp_reply(&reply, vcp_code).map_err(DdcAgentError::DdcError)
    }

    fn set_vcp(&self, display_id: &str, vcp_code: u8, value: u16) -> Result<()> {
        let _guard = self.bus_lock.lock().unwrap();
        let disp = self.find_display(display_id)?;

        let mut connect: IoConnect = 0;
        let ret = unsafe { IOI2CInterfaceOpen(disp.interface, 0, &mut connect) };
        if ret != K_IO_RETURN_SUCCESS {
            return Err(DdcAgentError::DdcError(format!(
                "IOI2CInterfaceOpen failed: 0x{:08X}",
                ret
            )));
        }

        let mut pkt = [0u8; 7];
        pkt[0] = 0x51;
        pkt[1..7].copy_from_slice(&build_set_vcp_packet(vcp_code, value));

        let mut req = IoI2cRequest {
            send_transaction_type: K_IO_I2C_SIMPLE_TRANSACTION_TYPE,
            reply_transaction_type: K_IO_I2C_NO_TRANSACTION_TYPE,
            send_address: 0x6E,
            reply_address: 0,
            send_sub_address: 0,
            reply_sub_address: 0,
            _pad0: [0; 2],
            min_reply_delay: 0,
            result: 0,
            comm_flags: 0,
            send_bytes: pkt.len() as u32,
            reply_bytes: 0,
            send_buffer: pkt.as_ptr() as u64,
            reply_buffer: 0,
            completion: 0,
            _reserved: [0; 5],
        };

        let send_ret = unsafe { IOI2CSendRequest(connect, 0, &mut req) };
        thread::sleep(Duration::from_millis(20));
        unsafe {
            IOI2CInterfaceClose(connect, 0);
        }

        if send_ret != K_IO_RETURN_SUCCESS || req.result != K_IO_RETURN_SUCCESS {
            return Err(DdcAgentError::DdcError(format!(
                "IOI2CSendRequest write failed (ret=0x{:08X}, result=0x{:08X})",
                send_ret, req.result
            )));
        }

        Ok(())
    }
}

use crate::ddc::{
    DDC_DATA_ADDR, DDC_I2C_CHIP_ADDR, DdcBackend, DisplayInfo, VcpValue, build_get_vcp_packet,
    build_set_vcp_packet, parse_vcp_reply,
};
use crate::error::{DdcAgentError, Result};
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use tracing::{debug, trace, warn};

type MachPort = u32;
type KernReturn = i32;
type IoReturn = i32;
type IoObject = u32;
type IoIterator = IoObject;
type IoService = IoObject;
type IoRegistryEntry = IoObject;

type CfTypeRef = *const c_void;
type CfAllocatorRef = *const c_void;
type CfStringRef = *const c_void;
type CfDictionaryRef = *const c_void;
type CfMutableDictionaryRef = *mut c_void;
type CfNumberRef = *const c_void;
type CfTypeId = usize;
type IoAvServiceRef = *mut c_void;

const K_IO_MAIN_PORT_DEFAULT: MachPort = 0;
const KERN_SUCCESS: KernReturn = 0;
const K_IO_RETURN_SUCCESS: IoReturn = 0;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT64_TYPE: i32 = 4;
const K_IO_REGISTRY_ITERATE_RECURSIVELY: u32 = 0x0000_0001;
const K_IO_REGISTRY_ITERATE_PARENTS: u32 = 0x0000_0002;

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
    fn IORegistryEntryGetRegistryEntryID(
        entry: IoRegistryEntry,
        entry_id: *mut u64,
    ) -> KernReturn;
    fn IORegistryEntryCreateCFProperty(
        entry: IoRegistryEntry,
        key: CfStringRef,
        allocator: CfAllocatorRef,
        options: u32,
    ) -> CfTypeRef;
    fn IORegistryEntrySearchCFProperty(
        entry: IoRegistryEntry,
        plane: *const c_char,
        key: CfStringRef,
        allocator: CfAllocatorRef,
        options: u32,
    ) -> CfTypeRef;
    fn IORegistryEntryGetName(entry: IoRegistryEntry, name: *mut c_char) -> KernReturn;

    fn IOAVServiceCreateWithService(
        allocator: CfAllocatorRef,
        service: IoService,
    ) -> IoAvServiceRef;
    fn IOAVServiceReadI2C(
        service: IoAvServiceRef,
        chip_address: u32,
        data_address: u32,
        output_buffer: *mut u8,
        output_buffer_size: u32,
    ) -> IoReturn;
    fn IOAVServiceWriteI2C(
        service: IoAvServiceRef,
        chip_address: u32,
        data_address: u32,
        input_buffer: *const u8,
        input_buffer_size: u32,
    ) -> IoReturn;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorDefault: CfAllocatorRef;
    fn CFRelease(cf: CfTypeRef);
    fn CFGetTypeID(cf: CfTypeRef) -> CfTypeId;
    fn CFStringGetTypeID() -> CfTypeId;
    fn CFDictionaryGetTypeID() -> CfTypeId;
    fn CFNumberGetTypeID() -> CfTypeId;
    fn CFStringCreateWithCString(
        alloc: CfAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CfStringRef;
    fn CFStringGetCString(
        the_string: CfStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> bool;
    fn CFDictionaryGetValue(the_dict: CfDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(
        number: CfNumberRef,
        the_type: i32,
        value_ptr: *mut c_void,
    ) -> bool;
}

/// RAII wrapper for a retained CoreFoundation object.
struct CfGuard(CfTypeRef);

impl CfGuard {
    fn new(ptr: CfTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    fn as_ptr(&self) -> CfTypeRef {
        self.0
    }
}

impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CFRelease(self.0);
            }
        }
    }
}

/// RAII wrapper for an `IOAVServiceRef`.
struct AvServiceGuard(IoAvServiceRef);

impl Drop for AvServiceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CFRelease(self.0 as CfTypeRef);
            }
        }
    }
}

/// RAII wrapper for an `io_object_t`.
struct IoObjectGuard(IoObject);

impl Drop for IoObjectGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                IOObjectRelease(self.0);
            }
        }
    }
}

fn cf_string(s: &str) -> Option<CfGuard> {
    let cstr = CString::new(s).ok()?;
    let ptr = unsafe {
        CFStringCreateWithCString(kCFAllocatorDefault, cstr.as_ptr(), K_CF_STRING_ENCODING_UTF8)
    };
    CfGuard::new(ptr)
}

fn cf_string_to_rust(ptr: CfTypeRef) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != CFStringGetTypeID() {
            return None;
        }
        let mut buf = [0i8; 512];
        if CFStringGetCString(
            ptr as CfStringRef,
            buf.as_mut_ptr(),
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        ) {
            let s = CStr::from_ptr(buf.as_ptr())
                .to_string_lossy()
                .trim()
                .to_string();
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        }
    }
}

fn cf_number_to_u32(ptr: CfTypeRef) -> Option<u32> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != CFNumberGetTypeID() {
            return None;
        }
        let mut val: i64 = 0;
        if CFNumberGetValue(
            ptr as CfNumberRef,
            K_CF_NUMBER_SINT64_TYPE,
            (&mut val as *mut i64) as *mut c_void,
        ) {
            u32::try_from(val).ok()
        } else {
            None
        }
    }
}

fn dict_get_string(dict: CfDictionaryRef, key: &str) -> Option<String> {
    let cf_key = cf_string(key)?;
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_ptr()) };
    cf_string_to_rust(val)
}

fn dict_get_u32(dict: CfDictionaryRef, key: &str) -> Option<u32> {
    let cf_key = cf_string(key)?;
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_ptr()) };
    cf_number_to_u32(val)
}

fn get_entry_property_string(entry: IoRegistryEntry, key: &str) -> Option<String> {
    let cf_key = cf_string(key)?;
    let prop = unsafe {
        IORegistryEntryCreateCFProperty(entry, cf_key.as_ptr(), kCFAllocatorDefault, 0)
    };
    let guard = CfGuard::new(prop)?;
    cf_string_to_rust(guard.as_ptr())
}

fn search_parent_property(entry: IoRegistryEntry, key: &str) -> Option<CfGuard> {
    let plane = CString::new("IOService").ok()?;
    let cf_key = cf_string(key)?;
    let prop = unsafe {
        IORegistryEntrySearchCFProperty(
            entry,
            plane.as_ptr(),
            cf_key.as_ptr(),
            kCFAllocatorDefault,
            K_IO_REGISTRY_ITERATE_RECURSIVELY | K_IO_REGISTRY_ITERATE_PARENTS,
        )
    };
    CfGuard::new(prop)
}

fn get_entry_name(entry: IoRegistryEntry) -> Option<String> {
    let mut name_buf = [0i8; 128];
    let kr = unsafe { IORegistryEntryGetName(entry, name_buf.as_mut_ptr()) };
    if kr == KERN_SUCCESS {
        let s = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

struct DiscoveredDisplay {
    info: DisplayInfo,
    av_service: AvServiceGuard,
}

/// Native Apple Silicon DDC/CI backend using IOKit's `DCPAVServiceProxy` and `IOAVService`.
pub struct MacOsArm64Backend {
    /// Serializes I2C transactions to prevent interleaved packets across concurrent requests.
    bus_lock: Mutex<()>,
}

impl MacOsArm64Backend {
    pub fn new() -> Self {
        Self {
            bus_lock: Mutex::new(()),
        }
    }

    fn discover_displays(&self) -> Result<Vec<DiscoveredDisplay>> {
        let class_name = CString::new("DCPAVServiceProxy")
            .map_err(|e| DdcAgentError::DdcError(e.to_string()))?;

        let matching = unsafe { IOServiceMatching(class_name.as_ptr()) };
        if matching.is_null() {
            return Err(DdcAgentError::DdcError(
                "IOServiceMatching(\"DCPAVServiceProxy\") returned null".into(),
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
                "IOServiceGetMatchingServices failed with kern_return 0x{:08X}",
                kr
            )));
        }
        let _iter_guard = IoObjectGuard(iterator);

        let mut displays = Vec::new();
        let mut idx = 0usize;

        loop {
            let service = unsafe { IOIteratorNext(iterator) };
            if service == 0 {
                break;
            }
            let _svc_guard = IoObjectGuard(service);

            // Check Location property: skip built-in ("Embedded") displays.
            let location = get_entry_property_string(service, "Location").or_else(|| {
                search_parent_property(service, "Location")
                    .and_then(|g| cf_string_to_rust(g.as_ptr()))
            });

            if let Some(ref loc) = location
                && loc.eq_ignore_ascii_case("Embedded")
            {
                debug!("Skipping embedded display service");
                continue;
            }

            let av_ptr = unsafe { IOAVServiceCreateWithService(kCFAllocatorDefault, service) };
            if av_ptr.is_null() {
                debug!("IOAVServiceCreateWithService returned null for DCPAVServiceProxy; skipping");
                continue;
            }
            let av_service = AvServiceGuard(av_ptr);

            let mut reg_id: u64 = 0;
            let _ = unsafe { IORegistryEntryGetRegistryEntryID(service, &mut reg_id) };

            // Try to extract DisplayAttributes -> ProductAttributes from service or parents.
            let mut name: Option<String> = None;
            let mut manufacturer: Option<String> = None;
            let mut serial: Option<String> = None;
            let mut product_id: Option<u32> = None;

            if let Some(attrs_guard) = search_parent_property(service, "DisplayAttributes") {
                unsafe {
                    if CFGetTypeID(attrs_guard.as_ptr()) == CFDictionaryGetTypeID() {
                        if let Some(pa_key) = cf_string("ProductAttributes") {
                            let pa = CFDictionaryGetValue(
                                attrs_guard.as_ptr() as CfDictionaryRef,
                                pa_key.as_ptr(),
                            );
                            if !pa.is_null() && CFGetTypeID(pa) == CFDictionaryGetTypeID() {
                                let pa_dict = pa as CfDictionaryRef;
                                name = dict_get_string(pa_dict, "ProductName");
                                manufacturer = dict_get_string(pa_dict, "ManufacturerID");
                                serial = dict_get_string(pa_dict, "AlphanumericSerialNumber");
                                product_id = dict_get_u32(pa_dict, "ProductID");
                            }
                        }
                    }
                }
            }

            idx += 1;
            let id = if reg_id != 0 {
                format!("0x{:x}", reg_id)
            } else {
                idx.to_string()
            };
            let display_name = name
                .or_else(|| get_entry_name(service))
                .unwrap_or_else(|| format!("External Display {}", idx));

            displays.push(DiscoveredDisplay {
                info: DisplayInfo {
                    id,
                    index: idx,
                    name: display_name,
                    manufacturer,
                    serial,
                    product_id,
                    backend: "IOAVService (Apple Silicon)".into(),
                },
                av_service,
            });
        }

        Ok(displays)
    }

    fn find_display(&self, display_id: &str) -> Result<DiscoveredDisplay> {
        let displays = self.discover_displays()?;
        if displays.is_empty() {
            return Err(DdcAgentError::NoDisplaysFound);
        }

        let needle = display_id.trim();

        // 1. Exact ID match (case-insensitive)
        if let Some(pos) = displays
            .iter()
            .position(|d| d.info.id.eq_ignore_ascii_case(needle))
        {
            return Ok(displays.into_iter().nth(pos).unwrap());
        }

        // 2. 1-based index match
        if let Ok(idx) = needle.parse::<usize>()
            && let Some(pos) = displays.iter().position(|d| d.info.index == idx)
        {
            return Ok(displays.into_iter().nth(pos).unwrap());
        }

        // 3. Serial number or name substring match
        let needle_lower = needle.to_lowercase();
        if let Some(pos) = displays.iter().position(|d| {
            d.info.name.to_lowercase().contains(&needle_lower)
                || d.info
                    .serial
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(&needle_lower))
        }) {
            return Ok(displays.into_iter().nth(pos).unwrap());
        }

        Err(DdcAgentError::DisplayNotFound(display_id.to_string()))
    }
}

impl Default for MacOsArm64Backend {
    fn default() -> Self {
        Self::new()
    }
}

impl DdcBackend for MacOsArm64Backend {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>> {
        let _guard = self.bus_lock.lock().unwrap();
        let displays = self.discover_displays()?;
        Ok(displays.into_iter().map(|d| d.info).collect())
    }

    fn get_vcp(&self, display_id: &str, vcp_code: u8) -> Result<VcpValue> {
        let _guard = self.bus_lock.lock().unwrap();
        let disp = self.find_display(display_id)?;
        let packet = build_get_vcp_packet(vcp_code);

        let mut last_err = String::from("Unknown DDC read failure");
        const MAX_ATTEMPTS: usize = 4;

        for attempt in 1..=MAX_ATTEMPTS {
            trace!(
                display = %disp.info.id,
                vcp = format_args!("0x{:02X}", vcp_code),
                attempt,
                "Sending DDC Get VCP request"
            );

            // Apple Silicon DCP I2C write
            let write_ret = unsafe {
                IOAVServiceWriteI2C(
                    disp.av_service.0,
                    DDC_I2C_CHIP_ADDR,
                    DDC_DATA_ADDR,
                    packet.as_ptr(),
                    packet.len() as u32,
                )
            };

            if write_ret != K_IO_RETURN_SUCCESS {
                last_err = format!(
                    "IOAVServiceWriteI2C failed (IOReturn 0x{:08X}) on attempt {}",
                    write_ret, attempt
                );
                warn!("{}", last_err);
                thread::sleep(Duration::from_millis(20));
                continue;
            }

            // Per DDC/CI spec, monitor requires >= 40ms to prepare the VCP reply.
            thread::sleep(Duration::from_millis(45));

            let mut reply = [0u8; 12];
            let read_ret = unsafe {
                IOAVServiceReadI2C(
                    disp.av_service.0,
                    DDC_I2C_CHIP_ADDR,
                    DDC_DATA_ADDR,
                    reply.as_mut_ptr(),
                    reply.len() as u32,
                )
            };

            if read_ret != K_IO_RETURN_SUCCESS {
                last_err = format!(
                    "IOAVServiceReadI2C failed (IOReturn 0x{:08X}) on attempt {}",
                    read_ret, attempt
                );
                warn!("{}", last_err);
                thread::sleep(Duration::from_millis(20));
                continue;
            }

            trace!(reply = ?reply, "Received raw DDC reply");

            match parse_vcp_reply(&reply, vcp_code) {
                Ok(val) => return Ok(val),
                Err(e) => {
                    last_err = format!("{} (attempt {})", e, attempt);
                    debug!("{}", last_err);
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }

        Err(DdcAgentError::DdcError(last_err))
    }

    fn set_vcp(&self, display_id: &str, vcp_code: u8, value: u16) -> Result<()> {
        let _guard = self.bus_lock.lock().unwrap();
        let disp = self.find_display(display_id)?;
        let packet = build_set_vcp_packet(vcp_code, value);

        // On Apple Silicon, sending the write packet twice with a short pause
        // reliably wakes the monitor's DDC controller and avoids dropped writes.
        let mut succeeded = false;
        let mut last_ret: IoReturn = K_IO_RETURN_SUCCESS;

        for attempt in 1..=2 {
            trace!(
                display = %disp.info.id,
                vcp = format_args!("0x{:02X}", vcp_code),
                value = format_args!("0x{:04X}", value),
                attempt,
                "Sending DDC Set VCP request"
            );

            let ret = unsafe {
                IOAVServiceWriteI2C(
                    disp.av_service.0,
                    DDC_I2C_CHIP_ADDR,
                    DDC_DATA_ADDR,
                    packet.as_ptr(),
                    packet.len() as u32,
                )
            };

            if ret == K_IO_RETURN_SUCCESS {
                succeeded = true;
            } else {
                last_ret = ret;
                warn!(
                    "IOAVServiceWriteI2C returned 0x{:08X} on attempt {}",
                    ret, attempt
                );
            }

            thread::sleep(Duration::from_millis(15));
        }

        if succeeded {
            Ok(())
        } else {
            Err(DdcAgentError::DdcError(format!(
                "IOAVServiceWriteI2C failed with IOReturn 0x{:08X}",
                last_ret
            )))
        }
    }
}

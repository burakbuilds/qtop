use super::{kern_return_t, mach_port_t};
use crate::model::{BatteryMetrics, GpuMetrics};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{null, null_mut};

mod ioreport;
pub(super) use ioreport::IoReportSampler;

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFArrayRef = *const c_void;
type CFNumberRef = *const c_void;
type CFBooleanRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFIndex = isize;
type IOReturn = c_int;
type io_object_t = u32;
type io_iterator_t = io_object_t;
type io_registry_entry_t = io_object_t;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT64_TYPE: c_int = 4;

unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(b: CFBooleanRef) -> u8;
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
    fn CFDictionaryGetCount(the_dict: CFDictionaryRef) -> CFIndex;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFDictionaryCreateMutableCopy(
        allocator: CFAllocatorRef,
        capacity: CFIndex,
        the_dict: CFDictionaryRef,
    ) -> CFMutableDictionaryRef;
    fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> *const c_void;
    fn CFNumberGetValue(number: CFNumberRef, the_type: c_int, value_ptr: *mut c_void) -> u8;

    fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingServices(
        main_port: mach_port_t,
        matching: CFDictionaryRef,
        existing: *mut io_iterator_t,
    ) -> kern_return_t;
    fn IOIteratorNext(iterator: io_iterator_t) -> io_object_t;
    fn IOObjectRelease(object: io_object_t) -> kern_return_t;
    fn IORegistryEntryCreateCFProperties(
        entry: io_registry_entry_t,
        properties: *mut CFMutableDictionaryRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> IOReturn;
    fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFArrayRef;
    fn IOPSGetPowerSourceDescription(blob: CFTypeRef, ps: CFTypeRef) -> CFDictionaryRef;
}

struct CfOwned(CFTypeRef);

impl CfOwned {
    fn from_raw(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }
    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_str(s: &str) -> Option<CfOwned> {
    let c = CString::new(s).ok()?;
    let ptr = unsafe { CFStringCreateWithCString(null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
    CfOwned::from_raw(ptr)
}

unsafe fn cf_to_string(ptr: CFTypeRef) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(ptr) != CFStringGetTypeID() } {
        return None;
    }
    let mut buf = [0i8; 256];
    let ok = unsafe {
        CFStringGetCString(
            ptr,
            buf.as_mut_ptr(),
            buf.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if ok != 0 {
        let s = unsafe { CStr::from_ptr(buf.as_ptr()) };
        Some(s.to_string_lossy().into_owned())
    } else {
        None
    }
}

unsafe fn cf_to_i64(ptr: CFTypeRef) -> Option<i64> {
    if ptr.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(ptr) != CFNumberGetTypeID() } {
        return None;
    }
    let mut val: i64 = 0;
    let ok =
        unsafe { CFNumberGetValue(ptr, K_CF_NUMBER_SINT64_TYPE, (&mut val as *mut i64).cast()) };
    if ok != 0 { Some(val) } else { None }
}

unsafe fn cf_to_bool(ptr: CFTypeRef) -> Option<bool> {
    if ptr.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(ptr) != CFBooleanGetTypeID() } {
        return None;
    }
    Some(unsafe { CFBooleanGetValue(ptr) != 0 })
}

unsafe fn cf_dict_get(dict: CFDictionaryRef, key: &str) -> Option<CFTypeRef> {
    if dict.is_null() {
        return None;
    }
    let k = cf_str(key)?;
    let v = unsafe { CFDictionaryGetValue(dict, k.as_ptr()) };
    if v.is_null() { None } else { Some(v) }
}

pub(super) fn read_iokit_disk_totals() -> (u64, u64) {
    let mut total_read = 0u64;
    let mut total_write = 0u64;
    unsafe {
        let cname = CString::new("IOBlockStorageDriver").unwrap();
        let matching = IOServiceMatching(cname.as_ptr());
        if matching.is_null() {
            return (0, 0);
        }
        let mut iter: io_iterator_t = 0;
        if IOServiceGetMatchingServices(0, matching as CFDictionaryRef, &mut iter) != 0 {
            return (0, 0);
        }
        loop {
            let service = IOIteratorNext(iter);
            if service == 0 {
                break;
            }
            let mut props: CFMutableDictionaryRef = null_mut();
            if IORegistryEntryCreateCFProperties(service, &mut props, null(), 0) == 0
                && !props.is_null()
            {
                if let Some(stats) = cf_dict_get(props as CFDictionaryRef, "Statistics")
                    && CFGetTypeID(stats) == CFDictionaryGetTypeID()
                {
                    if let Some(r) = cf_dict_get(stats, "Bytes (Read)").and_then(|v| cf_to_i64(v)) {
                        total_read = total_read.saturating_add(r.max(0) as u64);
                    }
                    if let Some(w) = cf_dict_get(stats, "Bytes (Write)").and_then(|v| cf_to_i64(v))
                    {
                        total_write = total_write.saturating_add(w.max(0) as u64);
                    }
                }
                CFRelease(props as CFTypeRef);
            }
            IOObjectRelease(service);
        }
        IOObjectRelease(iter);
    }
    (total_read, total_write)
}

pub(super) fn detect_gpu_name() -> Option<String> {
    unsafe {
        let cname = CString::new("IOAccelerator").ok()?;
        let matching = IOServiceMatching(cname.as_ptr());
        if matching.is_null() {
            return None;
        }
        let mut iter: io_iterator_t = 0;
        if IOServiceGetMatchingServices(0, matching as CFDictionaryRef, &mut iter) != 0 {
            return None;
        }
        let mut found = None;
        loop {
            let service = IOIteratorNext(iter);
            if service == 0 {
                break;
            }
            let mut props: CFMutableDictionaryRef = null_mut();
            if IORegistryEntryCreateCFProperties(service, &mut props, null(), 0) == 0
                && !props.is_null()
            {
                if let Some(model) =
                    cf_dict_get(props as CFDictionaryRef, "model").and_then(|v| cf_to_string(v))
                {
                    found = Some(model);
                } else if let Some(cls) =
                    cf_dict_get(props as CFDictionaryRef, "IOClass").and_then(|v| cf_to_string(v))
                {
                    found = Some(cls);
                }
                CFRelease(props as CFTypeRef);
            }
            IOObjectRelease(service);
            if found.is_some() {
                break;
            }
        }
        IOObjectRelease(iter);
        found
    }
}

pub(super) fn read_iokit_gpu_util(gpu_name: &str) -> Option<GpuMetrics> {
    unsafe {
        let cname = CString::new("IOAccelerator").ok()?;
        let matching = IOServiceMatching(cname.as_ptr());
        if matching.is_null() {
            return None;
        }
        let mut iter: io_iterator_t = 0;
        if IOServiceGetMatchingServices(0, matching as CFDictionaryRef, &mut iter) != 0 {
            return None;
        }
        let mut result = None;
        loop {
            let service = IOIteratorNext(iter);
            if service == 0 {
                break;
            }
            let mut props: CFMutableDictionaryRef = null_mut();
            if IORegistryEntryCreateCFProperties(service, &mut props, null(), 0) == 0
                && !props.is_null()
            {
                if let Some(perf) = cf_dict_get(props as CFDictionaryRef, "PerformanceStatistics")
                    && CFGetTypeID(perf) == CFDictionaryGetTypeID()
                {
                    let util = cf_dict_get(perf, "Device Utilization %")
                        .or_else(|| cf_dict_get(perf, "GPU Activity(%)"))
                        .and_then(|v| cf_to_i64(v));
                    if let Some(u) = util {
                        result = Some(GpuMetrics {
                            name: gpu_name.to_string(),
                            util_pct: (u.clamp(0, 100)) as f32,
                            freq_mhz: None,
                            mem_used_bytes: cf_dict_get(perf, "In use system memory")
                                .and_then(|v| cf_to_i64(v))
                                .map(|v| v.max(0) as u64),
                            mem_total_bytes: None,
                            temp_c: None,
                            source: "IOKit",
                        });
                    }
                }
                CFRelease(props as CFTypeRef);
            }
            IOObjectRelease(service);
            if result.is_some() {
                break;
            }
        }
        IOObjectRelease(iter);
        result
    }
}

pub(super) fn read_smart_battery_system_watts() -> Option<f32> {
    unsafe {
        let cname = CString::new("AppleSmartBattery").ok()?;
        let matching = IOServiceMatching(cname.as_ptr());
        if matching.is_null() {
            return None;
        }
        let mut iter: io_iterator_t = 0;
        if IOServiceGetMatchingServices(0, matching as CFDictionaryRef, &mut iter) != 0 {
            return None;
        }
        let mut watts = None;
        loop {
            let service = IOIteratorNext(iter);
            if service == 0 {
                break;
            }
            let mut props: CFMutableDictionaryRef = null_mut();
            if IORegistryEntryCreateCFProperties(service, &mut props, null(), 0) == 0
                && !props.is_null()
            {
                if let Some(telem) = cf_dict_get(props as CFDictionaryRef, "PowerTelemetryData")
                    && CFGetTypeID(telem) == CFDictionaryGetTypeID()
                    && let Some(load_mw) =
                        cf_dict_get(telem, "SystemLoad").and_then(|v| cf_to_i64(v))
                    && load_mw > 0
                    && load_mw < 500_000
                {
                    watts = Some((load_mw as f64 / 1000.0) as f32);
                }
                if watts.is_none() {
                    let mv =
                        cf_dict_get(props as CFDictionaryRef, "Voltage").and_then(|v| cf_to_i64(v));
                    let ma = cf_dict_get(props as CFDictionaryRef, "InstantAmperage")
                        .and_then(|v| cf_to_i64(v));
                    if let (Some(v), Some(a)) = (mv, ma) {
                        let w = (v as f64 * (a as f64).abs()) / 1_000_000.0;
                        if w > 0.1 && w < 300.0 {
                            watts = Some(w as f32);
                        }
                    }
                }
                CFRelease(props as CFTypeRef);
            }
            IOObjectRelease(service);
            if watts.is_some() {
                break;
            }
        }
        IOObjectRelease(iter);
        watts
    }
}

pub(super) fn read_iokit_battery() -> Option<BatteryMetrics> {
    unsafe {
        let blob = CfOwned::from_raw(IOPSCopyPowerSourcesInfo())?;
        let list = CfOwned::from_raw(IOPSCopyPowerSourcesList(blob.as_ptr()))?;
        let count = CFArrayGetCount(list.as_ptr());
        for i in 0..count {
            let ps = CFArrayGetValueAtIndex(list.as_ptr(), i);
            let desc = IOPSGetPowerSourceDescription(blob.as_ptr(), ps);
            if desc.is_null() {
                continue;
            }
            let cur = cf_dict_get(desc, "Current Capacity").and_then(|v| cf_to_i64(v));
            let max = cf_dict_get(desc, "Max Capacity").and_then(|v| cf_to_i64(v));
            if let (Some(c), Some(m)) = (cur, max)
                && m > 0
            {
                let is_charging = cf_dict_get(desc, "Is Charging")
                    .and_then(|v| cf_to_bool(v))
                    .unwrap_or(false);
                let source = cf_dict_get(desc, "Power Source State")
                    .and_then(|v| cf_to_string(v))
                    .unwrap_or_default();
                let on_ac = is_charging || source == "AC Power";
                return Some(BatteryMetrics {
                    pct: ((c as f64 / m as f64) * 100.0).clamp(0.0, 100.0) as f32,
                    is_charging,
                    on_ac,
                });
            }
        }
        None
    }
}

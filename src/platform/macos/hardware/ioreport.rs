use super::*;
use crate::model::PowerMetrics;
use std::time::Instant;

type FnCopyChannelsInGroup =
    unsafe extern "C" fn(CFStringRef, CFStringRef, u64, u64, u64) -> CFDictionaryRef;
type FnMergeChannels = unsafe extern "C" fn(CFMutableDictionaryRef, CFDictionaryRef, CFTypeRef);
type FnCreateSubscription = unsafe extern "C" fn(
    *const c_void,
    CFMutableDictionaryRef,
    *mut CFMutableDictionaryRef,
    u64,
    CFTypeRef,
) -> *const c_void;
type FnCreateSamples =
    unsafe extern "C" fn(*const c_void, CFMutableDictionaryRef, CFTypeRef) -> CFDictionaryRef;
type FnCreateSamplesDelta =
    unsafe extern "C" fn(CFDictionaryRef, CFDictionaryRef, CFTypeRef) -> CFDictionaryRef;
type FnChannelGetChannelName = unsafe extern "C" fn(CFDictionaryRef) -> CFStringRef;
type FnChannelGetUnitLabel = unsafe extern "C" fn(CFDictionaryRef) -> CFStringRef;
type FnSimpleGetInt = unsafe extern "C" fn(CFDictionaryRef, c_int) -> i64;
type FnStateGetCount = unsafe extern "C" fn(CFDictionaryRef) -> c_int;
type FnStateGetName = unsafe extern "C" fn(CFDictionaryRef, c_int) -> CFStringRef;
type FnStateGetResidency = unsafe extern "C" fn(CFDictionaryRef, c_int) -> i64;

pub(in crate::platform::macos) struct IoReportSampler {
    _dl_handle: *mut c_void,
    sub: *const c_void,
    sub_channels: CFMutableDictionaryRef,
    prev_sample: Option<CfOwned>,
    prev_time: Option<Instant>,
    fn_create_samples: FnCreateSamples,
    fn_create_delta: FnCreateSamplesDelta,
    fn_get_name: FnChannelGetChannelName,
    fn_get_unit: FnChannelGetUnitLabel,
    fn_simple_int: FnSimpleGetInt,
    fn_state_count: FnStateGetCount,
    fn_state_name: FnStateGetName,
    fn_state_residency: FnStateGetResidency,
}

// IOReport handles are exclusively owned by MacosBackend on the sampler thread.
unsafe impl Send for IoReportSampler {}

impl Drop for IoReportSampler {
    fn drop(&mut self) {
        self.prev_sample = None;
        if !self.sub_channels.is_null() {
            unsafe { CFRelease(self.sub_channels as CFTypeRef) };
        }
        if !self.sub.is_null() {
            unsafe { CFRelease(self.sub) };
        }
    }
}

impl IoReportSampler {
    pub(in crate::platform::macos) fn try_new() -> Option<Self> {
        unsafe {
            let path = CString::new("/usr/lib/libIOReport.dylib").ok()?;
            let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
            if handle.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let cname = CString::new($name).ok()?;
                    let p = libc::dlsym(handle, cname.as_ptr());
                    if p.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }

            let copy_channels: FnCopyChannelsInGroup =
                sym!("IOReportCopyChannelsInGroup", FnCopyChannelsInGroup);
            let merge_channels: FnMergeChannels = sym!("IOReportMergeChannels", FnMergeChannels);
            let create_sub: FnCreateSubscription =
                sym!("IOReportCreateSubscription", FnCreateSubscription);
            let fn_create_samples: FnCreateSamples = sym!("IOReportCreateSamples", FnCreateSamples);
            let fn_create_delta: FnCreateSamplesDelta =
                sym!("IOReportCreateSamplesDelta", FnCreateSamplesDelta);
            let fn_get_name: FnChannelGetChannelName =
                sym!("IOReportChannelGetChannelName", FnChannelGetChannelName);
            let fn_get_unit: FnChannelGetUnitLabel =
                sym!("IOReportChannelGetUnitLabel", FnChannelGetUnitLabel);
            let fn_simple_int: FnSimpleGetInt =
                sym!("IOReportSimpleGetIntegerValue", FnSimpleGetInt);
            let fn_state_count: FnStateGetCount = sym!("IOReportStateGetCount", FnStateGetCount);
            let fn_state_name: FnStateGetName =
                sym!("IOReportStateGetNameForIndex", FnStateGetName);
            let fn_state_residency: FnStateGetResidency =
                sym!("IOReportStateGetResidency", FnStateGetResidency);

            let energy_grp = cf_str("Energy Model")?;
            let gpu_grp = cf_str("GPU Stats")?;
            let gpu_subgrp = cf_str("GPU Performance States")?;

            let ch_energy = CfOwned::from_raw(copy_channels(energy_grp.as_ptr(), null(), 0, 0, 0));
            let ch_gpu = CfOwned::from_raw(copy_channels(
                gpu_grp.as_ptr(),
                gpu_subgrp.as_ptr(),
                0,
                0,
                0,
            ));

            let base = match (&ch_energy, &ch_gpu) {
                (Some(e), _) => e.as_ptr(),
                (None, Some(g)) => g.as_ptr(),
                (None, None) => return None,
            };

            let count = CFDictionaryGetCount(base);
            let merged = CFDictionaryCreateMutableCopy(null(), count + 16, base);
            if merged.is_null() {
                return None;
            }
            if let (Some(_), Some(g)) = (&ch_energy, &ch_gpu) {
                merge_channels(merged, g.as_ptr(), null());
            }

            let mut sub_channels: CFMutableDictionaryRef = null_mut();
            let sub = create_sub(null(), merged, &mut sub_channels, 0, null());
            CFRelease(merged as CFTypeRef);
            if sub.is_null() || sub_channels.is_null() {
                if !sub.is_null() {
                    CFRelease(sub);
                }
                if !sub_channels.is_null() {
                    CFRelease(sub_channels as CFTypeRef);
                }
                return None;
            }

            let initial = CfOwned::from_raw((fn_create_samples)(sub, sub_channels, null()));
            Some(Self {
                _dl_handle: handle,
                sub,
                sub_channels,
                prev_sample: initial,
                prev_time: Some(Instant::now()),
                fn_create_samples,
                fn_create_delta,
                fn_get_name,
                fn_get_unit,
                fn_simple_int,
                fn_state_count,
                fn_state_name,
                fn_state_residency,
            })
        }
    }

    pub(in crate::platform::macos) fn sample(&mut self) -> (Option<f32>, Option<PowerMetrics>) {
        let now = Instant::now();
        let curr = match CfOwned::from_raw(unsafe {
            (self.fn_create_samples)(self.sub, self.sub_channels, null())
        }) {
            Some(s) => s,
            None => return (None, None),
        };

        let (prev, prev_t) = match (self.prev_sample.take(), self.prev_time) {
            (Some(p), Some(t)) => (p, t),
            _ => {
                self.prev_sample = Some(curr);
                self.prev_time = Some(now);
                return (None, None);
            }
        };

        let dt = now.duration_since(prev_t).as_secs_f64();
        self.prev_sample = Some(curr);
        self.prev_time = Some(now);

        if dt < 0.05 || dt > 30.0 {
            return (None, None);
        }

        let curr_ptr = self.prev_sample.as_ref().unwrap().as_ptr();
        let delta = match CfOwned::from_raw(unsafe {
            (self.fn_create_delta)(prev.as_ptr(), curr_ptr, null())
        }) {
            Some(d) => d,
            None => return (None, None),
        };

        let mut gpu_util: Option<f32> = None;
        let mut cpu_w = 0.0f64;
        let mut gpu_w = 0.0f64;
        let mut ane_w = 0.0f64;
        let mut dram_w = 0.0f64;
        let mut seen_cpu_w = false;
        let mut seen_gpu_w = false;
        let mut seen_ane_w = false;
        let mut seen_dram_w = false;

        unsafe {
            if let Some(arr) = cf_dict_get(delta.as_ptr(), "IOReportChannels")
                && CFGetTypeID(arr) == CFArrayGetTypeID()
            {
                let count = CFArrayGetCount(arr);
                for i in 0..count {
                    let item = CFArrayGetValueAtIndex(arr, i);
                    if item.is_null() {
                        continue;
                    }
                    let name = match cf_to_string((self.fn_get_name)(item)) {
                        Some(n) => n,
                        None => continue,
                    };

                    if name == "GPUPH" {
                        let n = (self.fn_state_count)(item);
                        let mut total_res: i64 = 0;
                        let mut active_res: i64 = 0;
                        for idx in 0..n {
                            let res = (self.fn_state_residency)(item, idx).max(0);
                            let sname =
                                cf_to_string((self.fn_state_name)(item, idx)).unwrap_or_default();
                            total_res = total_res.saturating_add(res);
                            if sname != "OFF"
                                && sname != "IDLE"
                                && sname != "DOWN"
                                && !sname.is_empty()
                            {
                                active_res = active_res.saturating_add(res);
                            }
                        }
                        if total_res > 0 {
                            gpu_util = Some(
                                ((active_res as f64 / total_res as f64) * 100.0).clamp(0.0, 100.0)
                                    as f32,
                            );
                        }
                        continue;
                    }

                    let is_cpu = name.ends_with("CPU Energy") || name == "CPU Energy";
                    let is_gpu = name == "GPU Energy" || (name == "GPU" && !seen_gpu_w);
                    let is_ane = name.starts_with("ANE");
                    let is_dram = name.starts_with("DRAM");
                    if !(is_cpu || is_gpu || is_ane || is_dram) {
                        continue;
                    }

                    let raw = (self.fn_simple_int)(item, 0);
                    if raw <= 0 {
                        continue;
                    }
                    let unit = cf_to_string((self.fn_get_unit)(item)).unwrap_or_default();
                    let joules = match unit.trim() {
                        "nJ" => raw as f64 / 1e9,
                        "uJ" | "µJ" | "μJ" => raw as f64 / 1e6,
                        "mJ" => raw as f64 / 1e3,
                        "J" => raw as f64,
                        _ => raw as f64 / 1e3,
                    };
                    let watts = joules / dt;
                    if is_cpu {
                        cpu_w += watts;
                        seen_cpu_w = true;
                    } else if is_gpu {
                        gpu_w += watts;
                        seen_gpu_w = true;
                    } else if is_ane {
                        ane_w += watts;
                        seen_ane_w = true;
                    } else if is_dram {
                        dram_w += watts;
                        seen_dram_w = true;
                    }
                }
            }
        }

        let has_cpu = seen_cpu_w && cpu_w > 0.0005;
        let has_gpu = seen_gpu_w && gpu_w > 0.0005;
        let has_ane = seen_ane_w && ane_w > 0.0005;
        let has_dram = seen_dram_w && dram_w > 0.0005;

        let power = if has_cpu || has_gpu || has_ane || has_dram {
            let total = if has_cpu {
                Some((cpu_w + gpu_w + ane_w + dram_w) as f32)
            } else {
                None
            };
            Some(PowerMetrics {
                cpu_watts: has_cpu.then_some(cpu_w as f32),
                gpu_watts: has_gpu.then_some(gpu_w as f32),
                ane_watts: has_ane.then_some(ane_w as f32),
                dram_watts: has_dram.then_some(dram_w as f32),
                total_watts: total,
                source: "IOReport",
            })
        } else {
            None
        };

        (gpu_util, power)
    }
}

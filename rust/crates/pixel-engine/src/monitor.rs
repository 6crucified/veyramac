// SPDX-License-Identifier: GPL-3.0-only
//! Thermal state, memory footprint and GPU utilisation.

use std::ffi::{CString, c_char, c_void};

use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};

pub fn thermal_state() -> NSProcessInfoThermalState {
    NSProcessInfo::processInfo().thermalState()
}

/// 0 nominal, 1 fair, 2 serious, 3 critical.
pub fn thermal_level() -> i64 {
    thermal_state().0 as i64
}

pub fn thermal_label_of(level: i64) -> &'static str {
    match level {
        0 => "nominal",
        1 => "fair",
        2 => "serious",
        3 => "critical",
        _ => "unknown",
    }
}

pub fn thermal_label() -> String {
    match thermal_level() {
        2 => "serious (quality reduced)".into(),
        l => thermal_label_of(l).into(),
    }
}

/// Physical footprint (what Activity Monitor shows as Memory), MB.
pub fn memory_footprint_mb() -> f64 {
    // task_vm_info_data_t: phys_footprint is the 19th 64-bit-aligned field
    // (offset 144); TASK_VM_INFO = 22.
    #[repr(C)]
    struct VmInfo([u64; 64]);
    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(task: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    }
    let mut info = VmInfo([0; 64]);
    let mut count: u32 = (std::mem::size_of::<VmInfo>() / 4) as u32;
    let r = unsafe { task_info(mach_task_self(), 22, &mut info as *mut VmInfo as *mut i32, &mut count) };
    if r != 0 { 0.0 } else { info.0[18] as f64 / 1_048_576.0 }
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(port: u32, matching: *mut c_void, it: *mut u32) -> i32;
    fn IOIteratorNext(it: u32) -> u32;
    fn IOObjectRelease(o: u32) -> i32;
    fn IORegistryEntryCreateCFProperties(entry: u32, props: *mut *mut c_void, alloc: *const c_void, opts: u32) -> i32;
}

/// Whole-GPU utilisation from the AGX driver's PerformanceStatistics (all
/// processes). None when the driver does not publish it.
pub fn gpu_utilization() -> Option<f64> {
    unsafe {
        let name = CString::new("IOAccelerator").ok()?;
        let mut it = 0u32;
        if IOServiceGetMatchingServices(0, IOServiceMatching(name.as_ptr()), &mut it) != 0 {
            return None;
        }
        let mut result = None;
        loop {
            let svc = IOIteratorNext(it);
            if svc == 0 {
                break;
            }
            let mut props: *mut c_void = std::ptr::null_mut();
            if IORegistryEntryCreateCFProperties(svc, &mut props, std::ptr::null(), 0) == 0 && !props.is_null() {
                let dict: CFRetained<CFDictionary<CFString, CFType>> =
                    CFRetained::from_raw(std::ptr::NonNull::new_unchecked(props as *mut CFDictionary<CFString, CFType>));
                if let Some(perf) = dict.get(&CFString::from_static_str("PerformanceStatistics")) {
                    if let Some(perf) = perf.downcast_ref::<CFDictionary>() {
                        let perf: &CFDictionary<CFString, CFType> = perf.cast_unchecked();
                        for key in ["Device Utilization %", "GPU Activity(%)"] {
                            if let Some(n) = perf.get(&CFString::from_str(key)).and_then(|v| v.downcast::<CFNumber>().ok()) {
                                result = n.as_f64();
                                break;
                            }
                        }
                    }
                }
            }
            IOObjectRelease(svc);
        }
        IOObjectRelease(it);
        result
    }
}

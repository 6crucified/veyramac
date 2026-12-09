// SPDX-License-Identifier: GPL-3.0-only
//! Small Objective-C / CoreFoundation helpers.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFString;
use objc2_foundation::{NSDictionary, NSNumber, NSString};

/// CFString constant as NSString (toll-free bridged).
pub fn ns(s: &CFString) -> &NSString {
    unsafe { &*(s as *const CFString as *const NSString) }
}

pub fn num_u32(v: u32) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(NSNumber::new_u32(v))).into()
}

pub fn num_f64(v: f64) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(NSNumber::new_f64(v))).into()
}

pub fn num_bool(v: bool) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(NSNumber::new_bool(v))).into()
}

pub fn empty_dict() -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(NSDictionary::<NSString, AnyObject>::new())).into()
}

pub fn dict(entries: &[(&NSString, Retained<AnyObject>)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = entries.iter().map(|e| e.0).collect();
    let values: Vec<&AnyObject> = entries.iter().map(|e| &*e.1).collect();
    NSDictionary::from_slices(&keys, &values)
}

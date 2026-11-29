//! Automation (Apple Events) permission via `AEDeterminePermissionToAutomateTarget`.

use std::ffi::c_void;

use crate::permissions::PermissionState;

/// `AEDesc` from `<AE/AEDataModel.h>`, which is declared under `#pragma pack(push, 2)`: 12 bytes
/// with `dataHandle` at offset 4 on 64-bit, not the 16 bytes / offset 8 that `repr(C)` gives.
#[repr(C, packed(2))]
struct AEDesc {
    descriptor_type: u32,
    data_handle: *mut c_void,
}

const TYPE_APPLICATION_BUNDLE_ID: u32 = u32::from_be_bytes(*b"bund");
const TYPE_WILDCARD: u32 = u32::from_be_bytes(*b"****");
const NO_ERR: i32 = 0;
const ERR_AE_EVENT_NOT_PERMITTED: i32 = -1743;
const ERR_AE_EVENT_WOULD_REQUIRE_USER_CONSENT: i32 = -1744;
const PROC_NOT_FOUND: i32 = -600;

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn AECreateDesc(type_code: u32, data: *const c_void, size: isize, result: *mut AEDesc) -> i16;
    fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
    fn AEDeterminePermissionToAutomateTarget(target: *const AEDesc, class: u32, id: u32, ask: u8) -> i32;
}

/// Map an `AEDeterminePermissionToAutomateTarget` status to a state.
pub fn state_from_status(status: i32) -> PermissionState {
    match status {
        NO_ERR => PermissionState::Granted,
        ERR_AE_EVENT_NOT_PERMITTED => PermissionState::Denied,
        ERR_AE_EVENT_WOULD_REQUIRE_USER_CONSENT => PermissionState::NotDetermined,
        PROC_NOT_FOUND => PermissionState::Unknown,
        _ => PermissionState::Unknown,
    }
}

pub fn automation(bundle_id: &str, ask: bool) -> PermissionState {
    let mut desc = AEDesc { descriptor_type: 0, data_handle: std::ptr::null_mut() };
    // SAFETY: `bundle_id` bytes are valid for `len` bytes; AECreateDesc copies them.
    let err = unsafe {
        AECreateDesc(
            TYPE_APPLICATION_BUNDLE_ID,
            bundle_id.as_ptr().cast(),
            bundle_id.len() as isize,
            &mut desc,
        )
    };
    if err != 0 {
        return PermissionState::Unknown;
    }
    // SAFETY: `desc` was initialised by AECreateDesc and is disposed exactly once below.
    let status =
        unsafe { AEDeterminePermissionToAutomateTarget(&desc, TYPE_WILDCARD, TYPE_WILDCARD, u8::from(ask)) };
    // SAFETY: see above.
    unsafe { AEDisposeDesc(&mut desc) };
    state_from_status(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_status_codes() {
        assert_eq!(state_from_status(0), PermissionState::Granted);
        assert_eq!(state_from_status(-1743), PermissionState::Denied);
        assert_eq!(state_from_status(-1744), PermissionState::NotDetermined);
        assert_eq!(state_from_status(-600), PermissionState::Unknown);
        assert_eq!(TYPE_APPLICATION_BUNDLE_ID, 0x62756e64);
    }

    #[test]
    fn ae_desc_matches_the_packed_c_layout() {
        // Measured with clang against the macOS SDK: sizeof(AEDesc) == 12,
        // offsetof(AEDesc, dataHandle) == 4.
        assert_eq!(std::mem::size_of::<AEDesc>(), 12);
        assert_eq!(std::mem::offset_of!(AEDesc, data_handle), 4);
        assert_eq!(std::mem::align_of::<AEDesc>(), 2);
    }
}

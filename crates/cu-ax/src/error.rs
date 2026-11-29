//! `AXError` codes and their mapping onto [`cu_core::Error`]. Pure, so it compiles everywhere.

use std::time::Duration;

use cu_core::{Error, Permission};

/// Raw `AXError` values from `<HIServices/AXError.h>`.
pub mod code {
    pub const SUCCESS: i32 = 0;
    pub const FAILURE: i32 = -25200;
    pub const ILLEGAL_ARGUMENT: i32 = -25201;
    pub const INVALID_UI_ELEMENT: i32 = -25202;
    pub const INVALID_UI_ELEMENT_OBSERVER: i32 = -25203;
    pub const CANNOT_COMPLETE: i32 = -25204;
    pub const ATTRIBUTE_UNSUPPORTED: i32 = -25205;
    pub const ACTION_UNSUPPORTED: i32 = -25206;
    pub const NOTIFICATION_UNSUPPORTED: i32 = -25207;
    pub const NOT_IMPLEMENTED: i32 = -25208;
    pub const NOTIFICATION_ALREADY_REGISTERED: i32 = -25209;
    pub const NOTIFICATION_NOT_REGISTERED: i32 = -25210;
    pub const API_DISABLED: i32 = -25211;
    pub const NO_VALUE: i32 = -25212;
    pub const PARAMETERIZED_ATTRIBUTE_UNSUPPORTED: i32 = -25213;
    pub const NOT_ENOUGH_PRECISION: i32 = -25214;
}

/// The symbolic name of an `AXError` code, for messages.
pub fn ax_error_name(code: i32) -> &'static str {
    match code {
        code::SUCCESS => "kAXErrorSuccess",
        code::FAILURE => "kAXErrorFailure",
        code::ILLEGAL_ARGUMENT => "kAXErrorIllegalArgument",
        code::INVALID_UI_ELEMENT => "kAXErrorInvalidUIElement",
        code::INVALID_UI_ELEMENT_OBSERVER => "kAXErrorInvalidUIElementObserver",
        code::CANNOT_COMPLETE => "kAXErrorCannotComplete",
        code::ATTRIBUTE_UNSUPPORTED => "kAXErrorAttributeUnsupported",
        code::ACTION_UNSUPPORTED => "kAXErrorActionUnsupported",
        code::NOTIFICATION_UNSUPPORTED => "kAXErrorNotificationUnsupported",
        code::NOT_IMPLEMENTED => "kAXErrorNotImplemented",
        code::NOTIFICATION_ALREADY_REGISTERED => "kAXErrorNotificationAlreadyRegistered",
        code::NOTIFICATION_NOT_REGISTERED => "kAXErrorNotificationNotRegistered",
        code::API_DISABLED => "kAXErrorAPIDisabled",
        code::NO_VALUE => "kAXErrorNoValue",
        code::PARAMETERIZED_ATTRIBUTE_UNSUPPORTED => "kAXErrorParameterizedAttributeUnsupported",
        code::NOT_ENOUGH_PRECISION => "kAXErrorNotEnoughPrecision",
        _ => "unknown AXError",
    }
}

/// Map a failing `AXError` to a [`cu_core::Error`].
///
/// `what` describes the call (it ends up in the message); `timeout` is the messaging timeout in
/// force, reported when the target application did not answer (`kAXErrorCannotComplete`).
pub fn ax_error(code: i32, what: &str, timeout: Duration) -> Error {
    match code {
        code::API_DISABLED => Error::PermissionDenied(Permission::Accessibility),
        code::INVALID_UI_ELEMENT => Error::StaleElement(what.to_owned()),
        code::CANNOT_COMPLETE => Error::Timeout(timeout, format!("{what}: application did not respond")),
        code::ILLEGAL_ARGUMENT => Error::InvalidArgument(format!("{what}: {}", ax_error_name(code))),
        code::ATTRIBUTE_UNSUPPORTED
        | code::ACTION_UNSUPPORTED
        | code::NOTIFICATION_UNSUPPORTED
        | code::PARAMETERIZED_ATTRIBUTE_UNSUPPORTED
        | code::NOT_IMPLEMENTED => Error::Unsupported(format!("{what}: {}", ax_error_name(code))),
        code::NO_VALUE => Error::NotFound(format!("{what}: no value")),
        _ => Error::platform(code, format!("{what}: {}", ax_error_name(code))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_the_documented_codes() {
        let t = Duration::from_millis(250);
        assert!(matches!(
            ax_error(code::API_DISABLED, "x", t),
            Error::PermissionDenied(Permission::Accessibility)
        ));
        assert!(matches!(ax_error(code::INVALID_UI_ELEMENT, "x", t), Error::StaleElement(_)));
        match ax_error(code::CANNOT_COMPLETE, "read", t) {
            Error::Timeout(d, m) => {
                assert_eq!(d, t);
                assert!(m.starts_with("read"));
            }
            e => panic!("{e:?}"),
        }
        assert!(matches!(ax_error(code::ACTION_UNSUPPORTED, "x", t), Error::Unsupported(_)));
        assert!(matches!(ax_error(code::ATTRIBUTE_UNSUPPORTED, "x", t), Error::Unsupported(_)));
        assert!(matches!(ax_error(code::ILLEGAL_ARGUMENT, "x", t), Error::InvalidArgument(_)));
        assert!(matches!(ax_error(code::NO_VALUE, "x", t), Error::NotFound(_)));
        match ax_error(code::FAILURE, "x", t) {
            Error::Platform { code, message } => {
                assert_eq!(code, -25200);
                assert!(message.contains("kAXErrorFailure"));
            }
            e => panic!("{e:?}"),
        }
        assert!(matches!(ax_error(-1, "x", t), Error::Platform { code: -1, .. }));
    }
}

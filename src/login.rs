//! Launch at login (SMAppService.mainApp).
use objc2_service_management::{SMAppService, SMAppServiceStatus};

pub fn status() -> SMAppServiceStatus { unsafe { SMAppService::mainAppService().status() } }
pub fn enabled() -> bool { status() == SMAppServiceStatus::Enabled }
pub fn requires_approval() -> bool { status() == SMAppServiceStatus::RequiresApproval }
/// Register / unregister; Err carries a user-facing message.
pub fn set(on: bool) -> Result<(), String> {
    let s = unsafe { SMAppService::mainAppService() };
    let r = unsafe { if on { s.registerAndReturnError() } else { s.unregisterAndReturnError() } };
    r.map_err(|e| e.localizedDescription().to_string())
}

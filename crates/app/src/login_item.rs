use objc2_service_management::{SMAppService, SMAppServiceStatus};

/// Whether macOS opens the app when the user logs in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoginItem {
    Off,
    On,
    /// Turned on here, but not yet allowed in System Settings.
    NeedsApproval,
}

impl LoginItem {
    pub fn current() -> Self {
        // SAFETY: reads the state of this app's own login item.
        match unsafe { SMAppService::mainAppService().status() } {
            SMAppServiceStatus::Enabled => Self::On,
            SMAppServiceStatus::RequiresApproval => Self::NeedsApproval,
            _ => Self::Off,
        }
    }

    pub fn set(is_on: bool) -> Result<(), String> {
        // SAFETY: both only change this app's own login item.
        let result = unsafe {
            let service = SMAppService::mainAppService();
            if is_on { service.registerAndReturnError() } else { service.unregisterAndReturnError() }
        };
        result.map_err(|error| error.localizedDescription().to_string())
    }

    pub fn open_system_settings() {
        // SAFETY: only opens System Settings.
        unsafe { SMAppService::openSystemSettingsLoginItems() }
    }
}

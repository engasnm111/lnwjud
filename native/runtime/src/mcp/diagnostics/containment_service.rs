use std::ptr::null;
use windows_sys::Win32::{
    Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, GetLastError},
    System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
        SERVICE_CONTINUE_PENDING, SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_QUERY_STATUS,
        SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOP_PENDING,
        SERVICE_STOPPED,
    },
};

pub(super) fn query() -> Result<u32, u32> {
    let mut status = SERVICE_STATUS::default();
    // SAFETY: The local SCM and fixed service name need only query access.
    // Preserve each error before closing handles, which can change GetLastError.
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return Err(GetLastError());
        }
        let service = OpenServiceW(
            manager,
            windows_sys::w!("LnwjudContainment"),
            SERVICE_QUERY_STATUS,
        );
        let result = if service.is_null() {
            Err(GetLastError())
        } else {
            let result = if QueryServiceStatus(service, &mut status) == 0 {
                Err(GetLastError())
            } else {
                Ok(status.dwCurrentState)
            };
            CloseServiceHandle(service);
            result
        };
        CloseServiceHandle(manager);
        result
    }
}

pub(super) fn describe(state: Result<u32, u32>) -> (&'static str, Option<bool>) {
    match state {
        Ok(SERVICE_RUNNING) => ("running", Some(true)),
        Ok(SERVICE_STOPPED) => ("stopped", Some(false)),
        Ok(SERVICE_PAUSED) => ("paused", Some(false)),
        Ok(SERVICE_START_PENDING) => ("start_pending", None),
        Ok(SERVICE_STOP_PENDING) => ("stop_pending", None),
        Ok(SERVICE_CONTINUE_PENDING) => ("continue_pending", None),
        Ok(SERVICE_PAUSE_PENDING) => ("pause_pending", None),
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => ("not_installed", Some(false)),
        _ => ("unknown", None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    #[test]
    fn service_states_distinguish_absence_from_transition_or_denied_access() {
        assert_eq!(describe(Ok(SERVICE_RUNNING)), ("running", Some(true)));
        assert_eq!(describe(Ok(SERVICE_STOPPED)), ("stopped", Some(false)));
        assert_eq!(describe(Ok(SERVICE_PAUSED)), ("paused", Some(false)));
        assert_eq!(describe(Ok(SERVICE_START_PENDING)), ("start_pending", None));
        assert_eq!(describe(Ok(SERVICE_STOP_PENDING)), ("stop_pending", None));
        assert_eq!(
            describe(Err(ERROR_SERVICE_DOES_NOT_EXIST)),
            ("not_installed", Some(false))
        );
        assert_eq!(describe(Ok(0)), ("unknown", None));
        assert_eq!(describe(Err(ERROR_ACCESS_DENIED)), ("unknown", None));
    }
}

use super::lifecycle::{parse_internal_mode, InternalMode};
use std::ffi::OsString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessRole {
    Application,
    Supervisor,
    Lease,
}

pub(crate) fn process_role(
    arguments: impl IntoIterator<Item = OsString>,
) -> Result<ProcessRole, String> {
    Ok(match parse_internal_mode(arguments)? {
        Some(InternalMode::Supervisor(_)) => ProcessRole::Supervisor,
        Some(InternalMode::Lease(_)) => ProcessRole::Lease,
        None => ProcessRole::Application,
    })
}

pub(crate) fn validate_euid(role: ProcessRole, euid: u32) -> Result<(), String> {
    match role {
        ProcessRole::Supervisor if euid != 0 => {
            Err("TUN supervisor mode requires effective uid 0".into())
        }
        ProcessRole::Application | ProcessRole::Lease if euid == 0 => {
            Err("application and TUN lease modes refuse effective uid 0".into())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_role_specific_effective_uid() {
        assert!(validate_euid(ProcessRole::Supervisor, 0).is_ok());
        assert!(validate_euid(ProcessRole::Supervisor, 501).is_err());
        assert!(validate_euid(ProcessRole::Application, 501).is_ok());
        assert!(validate_euid(ProcessRole::Application, 0).is_err());
        assert!(validate_euid(ProcessRole::Lease, 501).is_ok());
        assert!(validate_euid(ProcessRole::Lease, 0).is_err());
    }
}

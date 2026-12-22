//! Shared error types for the optional privileged launcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseFailureKind {
    PermissionDenied,
    ValidationFailed,
    EarlyExit,
    SpawnFailed,
    LifecycleFailed,
    EndpointUnavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SupervisorReloadError {
    Rejected(String),
    Uncertain(String),
}

impl std::fmt::Display for SupervisorReloadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(message) | Self::Uncertain(message) => formatter.write_str(message),
        }
    }
}

//! The crate's public interface. Every name a client imports is listed here
//! and reached at the crate root; the `define_*_error!` macros and
//! `define_warning!` are exported there by `#[macro_export]`.

// The error type.
pub use crate::server_error::{
    ServerError, ServerErrorBehaviour, ServerErrorContext, ServerErrorTag, ServerErrorTrait,
};

// Messages a client is shown in place of an error's own.
pub use crate::constants::{CLIENT_ERROR_MSG, SENSITIVE_ERROR_MSG};

// General-purpose errors.
pub use crate::standard_errors::{
    CriticalError, DivisionByZeroError, InitError, MultithreadingError, NotImplementedError,
};

// The error sink and its record.
pub use crate::sink::{
    install_error_sink, ErrorKind, ErrorOrigin, ErrorRecord, ERROR_RECORD_VERSION,
    PANIC_FINGERPRINT,
};

// Called by the expansion of the defining macros.
#[doc(hidden)]
pub use crate::sink::__report;

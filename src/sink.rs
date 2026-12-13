//! A process-wide observer of every `ServerError` at the moment it is
//! constructed and of every warning at the moment it is reported, and the
//! record each turns into. Binaries install one sink at startup (a CLI
//! appends to a journal, a Lambda prints a JSON line); libraries never
//! install one. Without a sink, construction costs one atomic load.
//!
//! Capturing at construction rather than where an error is displayed is
//! deliberate: it also sees the errors a caller swallows or downgrades, which
//! are the ones no display hook can report.

use std::{
    cell::Cell,
    panic::{self, Location, PanicHookInfo},
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{ServerErrorBehaviour, ServerErrorTag, ServerErrorTrait};

// Definitions.
// ----------------------------------------------------------------------------

/// The kind of error a record holds, written in lowercase. A `ServerError`'s
/// kind follows from its tag and behaviour (`ErrorKind::of`); a record of a
/// `define_warning!` type is a `Warning`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ErrorKind {
    Critical,
    Internal,
    Client,
    Sensitive,
    User,
    /// Something the code noticed and handled that someone should know
    /// about: not a failure, so no `ServerError` exists for it.
    Warning,
}

impl ErrorKind {
    pub fn of(error: &dyn ServerErrorTrait) -> Self {
        match (error.tag(), error.behaviour()) {
            (ServerErrorTag::Critical, _) => Self::Critical,
            (ServerErrorTag::None, ServerErrorBehaviour::ReturnInternalServerError) => {
                Self::Internal
            }
            (ServerErrorTag::None, ServerErrorBehaviour::ReturnUnauthorized) => Self::Sensitive,
            (ServerErrorTag::None, ServerErrorBehaviour::SendFixedMsgToClient(_)) => Self::Client,
            (ServerErrorTag::None, ServerErrorBehaviour::ForwardToClient) => Self::User,
        }
    }
}

/// Where records come from: the same for every record of a process.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ErrorOrigin {
    /// The product and component (`my-cli`, `my-api`).
    pub source: String,
    /// `sandbox`, `staging` or `production`.
    pub env: Option<String>,
    /// The process's entry point (a binary's mode, a Lambda's function
    /// name).
    pub entry: Option<String>,
    pub version: Option<String>,
}

/// One tracked error or warning, as every source writes it: a JSON object per
/// line in a CloudWatch log group, with the same keys whether it came from a
/// Rust process, a Lambda or a client. `v` is the envelope version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorRecord {
    pub v: u8,
    /// RFC 3339, UTC, second precision.
    pub ts: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The request the error occurred in, such as a Lambda's request id. The
    /// sink of a process that serves requests sets it on each record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    pub kind: ErrorKind,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    pub message: String,
    /// The cause given to `with_debug` or `report_with_debug`. Dropped for
    /// sensitive errors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<String>,
    /// `file:line` of the call that built the error or reported the warning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// The captured backtrace, when the error's context is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrace: Option<String>,
}

pub const ERROR_RECORD_VERSION: u8 = 1;
/// The fingerprint of a panic record; its `message` is the panic payload.
pub const PANIC_FINGERPRINT: &str = "panic";

const MAX_MESSAGE_CHARS: usize = 2000;
const MAX_DEBUG_CHARS: usize = 4000;
const MAX_BACKTRACE_CHARS: usize = 4000;

// Public interface.
// ----------------------------------------------------------------------------

/// Installs the process-wide sink: from now on, every error constructed,
/// every warning reported and every panic reaches `write` as an `ErrorRecord`
/// stamped with `origin`. The panic hook it sets runs the hook it replaces
/// after writing. A second call changes nothing. An error or panic raised
/// inside `write` is dropped, not handed to `write` again.
pub fn install_error_sink(
    origin: ErrorOrigin,
    write: impl Fn(ErrorRecord) + Send + Sync + 'static,
) {
    if SINK
        .set(Sink {
            origin,
            write: Box::new(write),
        })
        .is_err()
    {
        return;
    }
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if let Some(sink) = SINK.get() {
            unless_recording(|| (sink.write)(ErrorRecord::from_panic(info, &sink.origin)));
        }
        previous(info);
    }));
}

/// Records an error being built or a warning being reported, when a sink is
/// installed. Called by the defining macros (`define_server_error!` and
/// `define_warning!` here, `define_cli_error!` in `fractic-cli-scaffolding`);
/// not for direct use. It takes the error's parts rather than the error, so
/// that what is not a `ServerError`, such as a warning or an error of
/// `define_cli_error!`, reports through the same sink.
///
/// `fingerprint` is `module_path!()::TypeName` of the defined type, the
/// grouping key across runs, versions and machines. `template` is the
/// unformatted message, for grouping and triage. `location` is where the
/// constructor or reporter was called, and `context` the error's captured
/// context: `file; line;`, a backtrace, or `OMITTED`.
#[doc(hidden)]
pub fn __report(
    fingerprint: &str,
    template: &str,
    kind: ErrorKind,
    location: &Location<'_>,
    message: &str,
    debug: Option<&str>,
    context: &str,
) {
    let Some(sink) = SINK.get() else {
        return;
    };
    unless_recording(|| {
        let plain_context = format!("{}; {};", location.file(), location.line());
        let backtrace = (context != "OMITTED" && context != plain_context)
            .then(|| truncate(context, MAX_BACKTRACE_CHARS));
        let debug = match kind {
            ErrorKind::Sensitive => None,
            _ => debug.map(|d| truncate(d, MAX_DEBUG_CHARS)),
        };
        let origin = &sink.origin;
        (sink.write)(ErrorRecord {
            v: ERROR_RECORD_VERSION,
            ts: now_rfc3339(),
            source: origin.source.clone(),
            env: origin.env.clone(),
            entry: origin.entry.clone(),
            version: origin.version.clone(),
            request: None,
            kind,
            fingerprint: fingerprint.to_owned(),
            template: Some(template.to_owned()),
            message: truncate(message, MAX_MESSAGE_CHARS),
            debug,
            location: Some(format!("{}:{}", location.file(), location.line())),
            backtrace,
        })
    });
}

impl ErrorRecord {
    fn from_panic(info: &PanicHookInfo<'_>, origin: &ErrorOrigin) -> Self {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic with a non-string payload".to_owned());
        Self {
            v: ERROR_RECORD_VERSION,
            ts: now_rfc3339(),
            source: origin.source.clone(),
            env: origin.env.clone(),
            entry: origin.entry.clone(),
            version: origin.version.clone(),
            request: None,
            kind: ErrorKind::Critical,
            fingerprint: PANIC_FINGERPRINT.to_owned(),
            template: None,
            message: truncate(&message, MAX_MESSAGE_CHARS),
            debug: None,
            location: info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line())),
            backtrace: None,
        }
    }

    /// The record as one JSON line (no trailing newline).
    pub fn to_json_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

// Internal.
// ----------------------------------------------------------------------------

struct Sink {
    origin: ErrorOrigin,
    write: Box<dyn Fn(ErrorRecord) + Send + Sync>,
}

static SINK: OnceLock<Sink> = OnceLock::new();

// Helpers.
// ----------------------------------------------------------------------------

thread_local! {
    static RECORDING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `record` unless this thread is already recording. An error or panic
/// raised while a record is written is dropped: recording it would call the
/// writer again, inside itself, and wait forever on a lock the writer holds.
/// A panic hook runs before unwinding, so the flag is still set there.
fn unless_recording(record: impl FnOnce()) {
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            RECORDING.set(false);
        }
    }
    if RECORDING.replace(true) {
        return;
    }
    let _done = Done;
    record();
}

fn truncate(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    rfc3339_from_unix(secs)
}

/// Civil date from days since the epoch (Howard Hinnant's algorithm), so the
/// crate needs no date dependency.
fn rfc3339_from_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

// Tests.
// ----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{
        define_client_error, define_critical_error, define_internal_error, define_sensitive_error,
        define_temporary_error, define_user_error, define_warning,
    };

    define_internal_error!(SinkInternal, "Sink failed: {what}.", { what: &str });
    define_user_error!(SinkUser, "Nothing to do.");
    define_sensitive_error!(SinkSensitive, "Not allowed.");

    type Seen = Arc<Mutex<Vec<ErrorRecord>>>;

    fn origin() -> ErrorOrigin {
        ErrorOrigin {
            source: "test".into(),
            env: Some("sandbox".into()),
            entry: Some("unit".into()),
            version: Some("0.0.0".into()),
        }
    }

    /// Other tests in the crate construct errors too; the one shared sink
    /// records everything and each test asserts only on its own fingerprints.
    fn seen() -> Seen {
        static SEEN: OnceLock<Seen> = OnceLock::new();
        SEEN.get_or_init(|| {
            let seen: Seen = Default::default();
            let sink_seen = seen.clone();
            install_error_sink(origin(), move |record| {
                sink_seen.lock().unwrap().push(record);
            });
            seen
        })
        .clone()
    }

    /// The newest record that matches. The lock is released before a miss
    /// panics: the panic hook writes to `seen` too.
    fn latest(seen: &Seen, matches: impl Fn(&ErrorRecord) -> bool) -> Option<ErrorRecord> {
        seen.lock()
            .unwrap()
            .iter()
            .rev()
            .find(|r| matches(r))
            .cloned()
    }

    fn find(seen: &Seen, suffix: &str) -> ErrorRecord {
        latest(seen, |r| r.fingerprint.ends_with(suffix))
            .unwrap_or_else(|| panic!("no record for {suffix}"))
    }

    #[test]
    fn sink_sees_every_constructed_error_with_fingerprint_kind_and_location() {
        let seen = seen();
        let _e1 = SinkInternal::with_debug("io", &"cause");
        let line = line!() - 1;
        let _e2 = SinkUser::new();

        let internal = find(&seen, "::SinkInternal");
        assert_eq!(
            internal.fingerprint,
            "fractic_server_error::sink::tests::SinkInternal"
        );
        assert_eq!(internal.template.as_deref(), Some("Sink failed: {what}."));
        assert_eq!(internal.kind, ErrorKind::Internal);
        assert_eq!(internal.message, "Sink failed: io.");
        assert_eq!(internal.debug.as_deref(), Some("\"cause\""));
        assert_eq!(
            internal.location.as_deref(),
            Some(&*format!("{}:{line}", file!()))
        );
        assert_eq!(internal.source, "test");
        assert_eq!(internal.env.as_deref(), Some("sandbox"));
        assert_eq!(find(&seen, "::SinkUser").kind, ErrorKind::User);
    }

    #[test]
    fn sensitive_records_drop_the_debug_cause() {
        let seen = seen();
        let _e = SinkSensitive::with_debug(&"token=abc");
        let sensitive = find(&seen, "::SinkSensitive");
        assert_eq!(sensitive.kind, ErrorKind::Sensitive);
        assert_eq!(sensitive.debug, None);
        assert_eq!(sensitive.backtrace, None);
        assert!(sensitive.location.is_some());
    }

    #[test]
    fn records_round_trip_as_one_json_line() {
        let seen = seen();
        let _e = SinkInternal::new("disk");
        let record = find(&seen, "::SinkInternal");
        let line = record.to_json_line();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<ErrorRecord>(&line).unwrap(), record);
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["v"], 1);
        assert_eq!(value["kind"], "internal");
    }

    #[test]
    fn each_macro_records_its_kind_in_lowercase() {
        define_critical_error!(KindCritical, "Impossible.");
        define_client_error!(KindClient, "Bad request.");
        define_temporary_error!(KindTemporary, "Try later.");
        let seen = seen();
        let _e = (
            KindCritical::new(),
            SinkInternal::new("disk"),
            KindClient::new(),
            SinkSensitive::new(),
            SinkUser::new(),
            KindTemporary::new(),
        );
        let kind_of = |suffix: &str| {
            let line = find(&seen, suffix).to_json_line();
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"].clone()
        };
        assert_eq!(kind_of("::KindCritical"), "critical");
        assert_eq!(kind_of("::SinkInternal"), "internal");
        assert_eq!(kind_of("::KindClient"), "client");
        assert_eq!(kind_of("::SinkSensitive"), "sensitive");
        assert_eq!(kind_of("::SinkUser"), "user");
        assert_eq!(kind_of("::KindTemporary"), "user");
    }

    #[test]
    fn panics_are_recorded() {
        let seen = seen();
        let result = std::panic::catch_unwind(|| panic!("boom {}", 42));
        assert!(result.is_err());
        let record = latest(&seen, |r| {
            r.fingerprint == PANIC_FINGERPRINT && r.message == "boom 42"
        })
        .expect("panic recorded");
        assert_eq!(record.kind, ErrorKind::Critical);
        assert_eq!(record.source, "test");
        assert!(record.location.as_deref().unwrap().starts_with(file!()));
    }

    #[test]
    fn a_second_installation_changes_nothing() {
        let seen = seen();
        let other: Seen = Default::default();
        let other_seen = other.clone();
        install_error_sink(origin(), move |record| {
            other_seen.lock().unwrap().push(record);
        });
        let _e = SinkUser::new();
        let _ = std::panic::catch_unwind(|| panic!("after a second installation"));
        assert!(other.lock().unwrap().is_empty());
        find(&seen, "::SinkUser");
    }

    #[test]
    fn what_a_writer_raises_is_not_recorded() {
        let seen = seen();
        let result = std::panic::catch_unwind(|| {
            unless_recording(|| {
                let _e = SinkInternal::new("inside a writer");
                panic!("inside a writer");
            })
        });
        assert!(result.is_err());
        assert!(latest(&seen, |r| r.message.contains("inside a writer")).is_none());
        let _e = SinkInternal::new("after a writer");
        assert!(latest(&seen, |r| r.message == "Sink failed: after a writer.").is_some());
    }

    #[test]
    fn a_reported_warning_is_a_warning_record_at_the_call() {
        define_warning!(StrayItems, "Found {count} stray items.", { count: usize });
        let seen = seen();
        StrayItems::report(3);
        let line = line!() - 1;
        StrayItems::report_with_debug(4, &["A", "B"]);
        let records: Vec<_> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.fingerprint.ends_with("::StrayItems"))
            .cloned()
            .collect();
        assert_eq!(records.len(), 2);
        let first = &records[0];
        assert_eq!(first.kind, ErrorKind::Warning);
        assert_eq!(
            first.template.as_deref(),
            Some("Found {count} stray items.")
        );
        assert_eq!(first.message, "Found 3 stray items.");
        assert_eq!(first.debug, None);
        assert_eq!(first.backtrace, None);
        assert_eq!(
            first.location.as_deref(),
            Some(&*format!("{}:{line}", file!()))
        );
        assert_eq!(records[1].debug.as_deref(), Some(r#"["A", "B"]"#));
        let json: serde_json::Value = serde_json::from_str(&first.to_json_line()).unwrap();
        assert_eq!(json["kind"], "warning");
    }

    #[test]
    fn timestamps_are_rfc3339_utc() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1_794_186_723), "2026-11-09T01:12:03Z");
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        assert_eq!(truncate("héllo", 10), "héllo");
        assert_eq!(truncate("héllo", 2), "hé…");
    }

    #[test]
    fn the_request_key_is_written_only_when_set() {
        let seen = seen();
        let _e = SinkUser::new();
        let mut record = find(&seen, "::SinkUser");
        assert!(!record.to_json_line().contains(r#""request""#));
        record.request = Some("req-1".into());
        assert!(record.to_json_line().contains(r#""request":"req-1""#));
    }
}

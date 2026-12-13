# fractic-server-error

An error type for servers and CLIs. Each kind of failure is a type of its
own, declared in one line with its message and with what the caller of an API
is told about it. Building an error records it, so that failures a caller
swallows are still seen.

## Use

```rust
use fractic_server_error::{define_internal_error, define_user_error, ServerError};

define_user_error!(NameTaken, "The name '{name}' is already taken.", { name: &str });
define_internal_error!(StorageError, "The storage call failed.");

fn rename(name: &str) -> Result<(), ServerError> {
    if name == "admin" {
        return Err(NameTaken::new(name));
    }
    std::fs::write("name", name).map_err(|e| StorageError::with_debug(&e))
}
```

`X::new(..)` takes the message's arguments and `X::with_debug(.., &cause)`
also keeps the cause. Both return a `ServerError`, a
`Box<dyn ServerErrorTrait>` that carries the message, the cause, where it was
built and its behaviour.

The macro chosen says who can act on the failure:

| Macro | For | An API answers with |
| --- | --- | --- |
| `define_user_error!` | a request the user can correct | the message |
| `define_temporary_error!` | a state that passes | the message |
| `define_client_error!` | a request the application should never send | `CLIENT_ERROR_MSG` |
| `define_sensitive_error!` | a failed authorisation or signature check | a 401 and `SENSITIVE_ERROR_MSG` |
| `define_internal_error!` | something broken | a 500 |
| `define_critical_error!` | what should be impossible | a 500, the error tagged `Critical` |

`CriticalError`, `InitError`, `MultithreadingError`, `DivisionByZeroError`
and `NotImplementedError` are declared here for general use.

### Recording errors

A binary installs one sink at startup. From then on every error built in the
process, and every panic, reaches the sink as an `ErrorRecord`:

```rust
use fractic_server_error::{install_error_sink, ErrorOrigin};

install_error_sink(
    ErrorOrigin { source: "my-api".into(), ..Default::default() },
    |record| println!("{}", record.to_json_line()),
);
```

An error is recorded when it is built, not when it is returned. Build a
fallback error in a closure (`ok_or_else(|| X::new())`), or it is recorded on
success as well. Libraries never install a sink.

### Warnings

A situation the code handles, but that someone should know about (data
repaired on the way, a fallback taken, a request that should not happen), is
a warning. It is declared like an error and reported where it is noticed:

```rust
use fractic_server_error::define_warning;

define_warning!(StaleEntriesDropped, "Dropped {count} stale cache entries.", { count: usize });

fn load_cache(stale: usize) {
    if stale > 0 {
        StaleEntriesDropped::report(stale);
    }
}
```

`X::report(..)` and `X::report_with_debug(.., &cause)` hand the sink a record
of kind `warning`, with the fingerprint, template and location an error's
record has. A warning type has no values, so it is never returned or
answered to a caller.

## Status

Beta. The interface is the crate root: every public name is imported as
`fractic_server_error::<Name>`. It can still change between versions.

# fractic-server-error

The error type every Fractic Rust crate returns: `ServerError = Box<dyn
ServerErrorTrait>`, the `define_*_error!` macros that declare an error struct
with `::new(..)` and `::with_debug(.., &cause)`, `define_warning!` for what
the code handles but someone should know about, and the process-wide sink
every constructor and warning reports to.

- `src/hdr/mod.rs` is the public interface: it names every export, and
  clients import them from the crate root. `README.md` is also the rustdoc
  front page, so `cargo test` compiles its examples.
- A change to the trait or macro signatures is breaking for every crate and
  usually needs follow-up PRs in `fractic-cli-scaffolding` (`CliError` wraps
  these) and the AWS wrappers.
- New entries in `standard_errors.rs` only when truly generic; domain errors
  belong in the crate that raises them.
- Binaries install the sink (`install_error_sink`), libraries never do. It
  records panics too, through a panic hook it chains.
- `ErrorRecord`'s keys are a wire format that readers and writers outside
  Rust share: add keys rather than rename them, and bump
  `ERROR_RECORD_VERSION` when a key changes meaning.

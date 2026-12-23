# finality-ash: the computer shell

`dash` (the Debian Almquist shell, BSD licensed, a direct descendant of ash), compiled from
unmodified upstream source to WebAssembly. Used by the `dev-computer-fixture` game feature.

## Building the shell

```sh
crates/finality-ash/build-wasm.sh    # Linux x86_64; needs a C compiler, autotools, git, curl
```

It downloads pinned wasi-sdk 35 and binaryen 134 (about 500 MB with the build) and writes
`.local/ash/ash.wasm`, which `build.rs` embeds. The file is not committed. Without it everything
still builds, and computers say that the shell is missing.

```sh
cargo run -p finality-ash --example session                  # a shell on an empty disk
cargo test -p finality-ash -- --nocapture --test-threads 1   # skips silently without ash.wasm
```

## How it works

- Each shell process is one Wasmtime instance with its own memory. It can call only the functions
  imported by `port/port.c` and `port/include/setjmp.h`, and five WASI ones (arguments,
  environment, exit). `src/lib.rs` implements all of them; none touches the host.
- Files are a `finality_vfs::Filesystem`, the disk format of computer volumes.
- WebAssembly has no `fork`, `setjmp` or blocking reads. Binaryen's asyncify pass lets the host
  unwind a process's call stack into its memory and rewind it later. `fork` copies that memory to a
  new instance and rewinds both. A shell waiting for input is just a suspended instance.
- `src/worker.rs` runs every computer of a server on one background thread.
- `cat cp grep head ls mkdir mv rm rmdir seq sort tail tee touch uniq wc` are small Rust stand-ins
  with common options. `grep` matches plain text, not patterns.

## Limits

Per typed line: 200 million WebAssembly instructions over all processes and 64 KiB of output.
After three quarters of the instructions the command is interrupted as if by Ctrl+C, keeping
variables; a program that ignores that restarts the shell. Per process: 2 MiB of memory and 64
descriptors. Per computer: 10 processes and the disk's quotas.

## Known gaps

- A command that computes cannot be paused, so one computer's slow line delays the others by up to
  its time limit, and Ctrl+C takes effect only while something waits. Background jobs advance only
  while a line runs.
- No other signals, job control, `ulimit`, `sleep`, `date`, `sed`, `awk`, editor, file times or permissions.
- Variables and running programs are lost when the computer is turned off or the world closes.
- The sandbox is Wasmtime's. Its bugs are the remaining risk, as for WebAssembly mods.

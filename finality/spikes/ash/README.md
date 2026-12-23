# Spike: a real ash in the computer

Question: can a port of `ash` run safely in the game? **Yes, as WebAssembly.** This is a
standalone prototype. Nothing in the game uses it and it is not in the workspace.

`dash` (the Debian Almquist shell, BSD licensed, a direct descendant of ash) is compiled from
unmodified upstream source. `port/` replaces the system calls; `src/lib.rs` implements them.

## How it works

- Each shell process is one Wasmtime instance with its own memory. It can call only the 16
  functions in `port/port.c` and five WASI ones (arguments, environment, exit), all implemented here.
- Files are a `finality_vfs::Filesystem`, the format computer volumes already use.
- WebAssembly has no `fork`, `setjmp` or blocking reads. Binaryen's asyncify pass lets the host
  unwind a process's call stack into its memory and rewind it later. `fork` copies that memory to a
  new instance and rewinds both. A shell waiting for input is just a suspended instance.
- External commands (`cat`, `ls`, `grep`, `head`, `rm`, `seq`, `sort`, `wc`) are small Rust
  stand-ins, not ports.

## Limits enforced

Per typed line: 200 million instructions over all processes, and 64 KiB of output. Always: 4 MiB per
process, 16 processes, 64 descriptors, the volume's own quotas. Running out kills everything and starts a new shell;
files stay, variables do not.

## Try it

```sh
WASI_SDK=... BINARYEN=... WORK=/tmp/ash ./build.sh       # wasi-sdk 35, binaryen 134
ASH_WASM=/tmp/ash/ash.wasm cargo run --release
ASH_WASM=/tmp/ash/ash.wasm cargo test --release -- --nocapture --test-threads 1
```

## Before the game could use it

- A runaway line takes about 60 ms here, longer than a tick. It must run on another thread or be
  sliced; a process busy computing cannot be paused yet, only one that waits. `Shell` is not `Send`.
- Ctrl+C restarts the shell instead of aborting the command. No signals, job control, `ulimit`,
  file times or permissions; `mkdir` needs empty directories, which the volume format lacks.
- Asyncify's stack buffer is 64 KiB per process. Deep nesting ends the process.
- `memory`, `processes` and instruction limits are per computer. A server also needs a total.
- The sandbox is Wasmtime's. Its bugs are the remaining risk, as for WebAssembly mods.
- Shell state is lost when the world closes.

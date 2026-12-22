# Player program execution: experimental worker foundation

**Current state:** execution is disabled at both the supervisor and binary entry points.
The historical implementation described below is retained only in test builds; see
[Fail-closed execution gate](#fail-closed-execution-gate).

This is **unwired and not a production security boundary**. Nothing in the game invokes it; do not route player programs to it. The separate `player-worker` executable runs one Luau source request per fresh process using `player_vm`, then exits. Its empty environment exposes no host callbacks, world, filesystem, shell, mod or computer APIs, input, output, or persistence. Return values and errors are discarded. The native shell remains a separate future component.

The internal supervisor accepts at most 64 KiB of source, sends it as stdin terminated by EOF, accepts exactly one response byte, and discards stderr. It starts a fresh trusted worker for every request, uses nonblocking Unix pipes and a wall-clock watchdog, kills on timeout, waits for the direct child, and has bounded IPC buffers. On non-Unix platforms the supervisor currently returns an error without starting a worker. The worker also has an 8 MiB mlua heap limit and cooperative interrupt limit. On Linux the supervisor sets a 256 MiB `RLIMIT_AS` before exec, covering the child's address space including startup and compilation. This can prevent allocation, not guarantee a graceful error; limits may need platform-specific tuning. The worker must be launched through the supervisor to receive this limit. Other platforms have **no OS memory limit** here. Neither this nor the VM heap limit is a total system memory or process-tree quota.

These are experimental defenses, not verified isolation: the worker runs with the server's OS identity, filesystem, network, working directory, and ambient privileges. The supervisor clears the environment and, on Linux, marks inherited descriptors close-on-exec; see the launch prerequisites below. No namespace, syscall filter, job object, privilege drop, process-tree kill, concurrency/admission limit, or hostile-native-code protection is implemented. A compromised worker or child process can escape the intended Lua API restrictions. `RLIMIT_AS` is not an OS sandbox. The acceptance deadline starts immediately before spawn: the supervisor must observe child exit and validate the response, then sample the monotonic clock strictly before the deadline. A result observed at or after it is timed out even if the child exited earlier. This is an acceptance rule, not a hard return-time guarantee: the supervisor may be descheduled after sampling, and the timeout cannot interrupt a blocked spawn, kill or wait. The supervisor does not wait for pipe EOF after the direct child exits, so descendants holding pipes cannot block IPC cleanup, but descendants can outlive the direct child. Kill/wait failures, OS scheduling and uninterruptible kernel operations can also defeat prompt cleanup. Do not call this synchronous supervisor on a latency-sensitive game thread. Cancellation beyond timeout, restart policy, deployment, and shutdown coordination are not implemented.

Compiler and VM bugs remain possible; VM creation precedes its heap limit, compilation is not covered by cooperative interrupts, and interrupt counts are not instructions or time. Before handling hostile players, establish a threat model and implement and adversarially validate OS isolation, process-tree lifecycle, resource quotas across all supported platforms, admission control and capability-scoped APIs. This foundation makes no production-security claim.

### Worker launch prerequisites (not isolation)

On Linux the unwired supervisor clears the worker environment, marks all descriptors
above stderr close-on-exec with `close_range(CLOSE_RANGE_CLOEXEC)`, and sets
`PR_SET_NO_NEW_PRIVS` before exec, in addition to the address-space limit. If any
operation fails, launch fails rather than silently dropping a control. This requires
Linux 5.11 or later and a kernel/seccomp policy permitting these operations. Other
Unix platforms clear the environment but do not implement the Linux controls; non-Unix
launch remains disabled. Supply a trusted executable path (prefer an absolute path).

These are only defense-in-depth prerequisites: the worker retains the server's user,
filesystem and network access, and its current directory. `no_new_privs` does not
remove existing privileges. There is no namespace, syscall or filesystem isolation,
process-count limit, or process-tree containment. The supervisor kills and reaps only
the direct worker, so descendants can survive even a successful request or timeout.
Do not expose it to untrusted programs until those boundaries and lifecycle controls
are designed and enforced; this change does not make the worker a sandbox.

### Fail-closed execution gate

The supervisor's normal `execute` entry point now unconditionally returns
`Unavailable` without starting a process, on every platform and for every request.
The `player-worker` binary also exits unsuccessfully without reading input or
executing code, including when directly invoked. There is no environment variable,
argument, feature or prerequisite probe that enables execution. The old supervisor
loop is compiled only into tests for trusted fixture coverage, not production.
This deliberately disables the formerly working trusted worker demonstration as
well; the shell portion remains available. Re-enabling execution requires replacing
this gate as part of a reviewed, complete OS boundary, not merely observing that a
host supports namespaces or cgroups. Other Luau mod APIs and the in-process VM
remain outside this gate and must not be used for hostile player code.

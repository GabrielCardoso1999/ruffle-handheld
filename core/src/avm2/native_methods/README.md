This module executes reviewed **verified instruction shapes**, without movie
names, ABC identities, fixed runtime class names or assumed physical slot IDs.
It is a bounded library acceleration mechanism, not a general JIT or a replacement
of a game's world, controls, callbacks or display code.

The shapes cover 17 legacy Box2D library methods: DistanceGeneric,
PolygonShape.Support, ProcessTwo, ProcessThree, DistancePC, TimeOfImpact,
Sweep.GetXForm, Mat22.Set, Body.SynchronizeTransform, BroadPhase.Query,
BinarySearch, IncrementOverlapCount, MoveProxy, contact velocity/position
constraints, Island.Solve and World.Solve. Local register numbers may change; receiver and
parameter ABI positions must remain fixed, and temporary mappings are injective.
Every constant, instruction kind, branch and switch destination must match.
Runtime classes, scripts, slot IDs, method dispatch IDs, native function pointers
and multinames are read from the current immutable verified code. The plan holds
only numeric bindings and an optional numeric scratch buffer, without copying
the instruction stream or adding fields to ScriptObjectData.

Generated basic blocks materialize reads in instruction order. Calls, coercions,
array fallbacks, slot writes, returns and timeout checkpoints retain their original
order. Methods with exception handlers, variadic arguments, debugger or Tracy AVM
instrumentation are excluded from plan construction. Native errors propagate
through the existing invocation cleanup and call stack. Execution never restarts
a method after side effects have occurred.

The Support fast call additionally validates the whole method's field roles,
parameter/return types, actual receiver classes, numeric values, array storage
and aliases. Source arrays must be ordinary Arrays with every requested own
element present; the vertex count is limited to 1..64. The output must not alias
a transform component or vertex. Unsupported inputs use ordinary invocation.
The kernel reuses a GC-free vertex buffer and retains no object across calls.
Timeout checks precede writes at the original method, jump and loop boundaries.

The exact two-field copy also has an invocation shortcut, with runtime source
and destination slot bindings. It preserves sequential reads and writes when
objects or fields alias. Other parameter values and return coercions fall back.

A pure slot getter may also skip its frame when arguments are unused and every
required coercion is known to succeed without running user code. This includes
point-shape Support. Wrong reference types and numeric/string object conversions
still use normal invocation, preserving cast errors and valueOf/toString effects.
Non-candidate methods are rejected by a cheap shape check before inspecting types.

Build the core with `avm2_native_methods`. The Trimui frontend enables that feature.
`TRIMUI_NATIVE_METHODS=0` disables native plan construction and invocation; the
ordinary, separately validated boolean-prologue optimizer remains enabled.
The default and `TRIMUI_NATIVE_METHODS=basic` keep the original four plans.
`TRIMUI_NATIVE_METHODS=extended` (or `1`) opts into all 17 for experimental
comparisons; the expansion has not demonstrated a reliable game speedup. These remain original
AS3 object algorithms lowered to native blocks; there is no separate physics
world or mirrored state. Constructors, virtual calls, array writes, coercions
and contact callbacks still execute the actual verified method bindings.
No profiling or logging is enabled by this module in normal builds. Test-only
execution counters are compiled out of release builds.

The separate `avm2_native_diagnostics` feature plus `TRIMUI_NATIVE_AUDIT_DIR`
can export actual verified hotspot shapes for development. It is not included in
the frontend's normal build and does not authorize native substitution by name.

Regenerate the Rust matcher, executor and Support field-role validator with:

```sh
python3 core/src/avm2/native_methods/generate.py
```

The `.ir` inputs contain instruction structure and numerical constants, without
movie resources or runtime GC references. The generator proves stack-depth
agreement across control-flow joins and rejects unsupported operations.

For differential testing, supply the four existing user-owned Box2D SWFs outside
the repository: `aot-test.swf`, `distance-kernel-test.swf`, `aot-physics.swf`, and
`distance-kernel-physics.swf`.

```sh
AVM2_NATIVE_FIXTURES=/path/to/fixtures cargo test -p ruffle_core --lib \
  --features avm2_native_methods supplied_library_traces -- --ignored --nocapture
```

The test compares every trace row, checks completed fixtures, equal timeout
checkpoint counts, execution of all 17 native method kinds, actual Support
kernel hits and rejection of changed arithmetic constants. Test inputs cover
floating-point bit patterns, aliases, virtual overrides, bad types, missing
array elements and 360-step mixed/full-polygon physics trajectories.

`swf/examples/native_method_variants.rs` creates a second control with renamed
namespaces, swapped vector slots, reordered method dispatch and permuted temporary
registers. Instruction byte lengths must remain unchanged to preserve branch
offsets. First compare the modified interpreter trace against the original, then
run the native differential test with the modified filenames selected through
`AVM2_NATIVE_CASES`. This demonstrates relocation support; it does not establish
support for arbitrary algorithms or every Box2D version.

The basic-block lowering and guarded numerical-call approach are adapted from
the user's `ruffle-ai` implementation. This port preserves the current typed-slot
and GC interfaces and does not import its Flipside world or game adapters.

Initial Trimui measurement
-------------------------

The same release executable was run in two fresh processes with
`TRIMUI_NATIVE_METHODS=0` and then the default enabled setting. Both runs used
Flipside's idle main menu, `-W 1024 -H 768 -Q medium`, frame profiling only, and
unchanged CPU settings. The mean update time between cumulative frame reports
180 and 660 was 167.155 ms disabled and 162.253 ms enabled (2.93% less update
time). Render time was 4.993 and 4.982 ms respectively. This is one sequential
comparison, not a statistical confidence interval; it isolates this module
from the common optimizer changes, which are active in both runs.

The remaining update time is still far above the SWF's 40 ms frame budget.
This first stage does not resolve Flipside's overall slowdown. A full native
physics world would need a separate design for object identity, mutation,
virtual calls, callbacks and synchronization with ActionScript; the game-specific
world/controller adapters from `ruffle-ai` are not enabled here.

Validation included 174 passing core unit tests with the feature enabled,
172 without it, and eight matching interpreter/native trace comparisons on
the ARM device (the four original fixtures and their relocated variants).
With profiling disabled, an actual game level also passed manual checks of
picture, audio, movement, jumping and collision behavior.

Two later Trimui pairs compared four and 17 methods in both launch orders
using the same release executable and settings. The mean sum of update, render
and swap times over frames 180–660 was 162.89 ms with four methods and
162.69 ms with 17. The 0.13% difference did not reproduce across both pairs, so
the default checks the four original shapes and skips the experimental matcher.
ARM traces still matched for all eight fixtures with the expanded path enabled.

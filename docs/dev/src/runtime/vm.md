# The VM

`runtime_libs/kagari-vm` interprets verified `.kagari` modules. It knows nothing about screens,
audio or UI: everything engine-specific reaches it through the `Host` trait. The engine
(`runtime_libs/kagari-engine`, see [The Engine](./engine.md)) owns the VM, runs `main` at boot,
drives the story fiber step by step and implements every import.

Where in the code:

- `src/program.rs`: `Program::load` (decode, verify, precompute), `LoadError`, and the code
  position helpers (`offset`, `file`, `location`, `instr_at_word`, `word_of_instr`).
- `src/vm.rs`: `Vm` (program, type table, call depth, fuel, instruction hook), `call`,
  `call_value`, `with_fresh_budget`, `set_hook`.
- `src/exec/mod.rs`: frames, the instruction loop, calls, STEP/RAND/REFSTAT, the hook check.
  `src/exec/data.rs`: data instructions.
- `src/value.rs`: `Value`, `Adt`, `AdtTy`, `Closure`, `Text`, `Ref`, `RefRoot`, `Proj`.
- `src/refs.rs`: reference resolution, reads, copy-on-write writes.
- `src/int.rs`, `src/ops.rs`: integer, Decimal, Rat, comparison and TOTEXT semantics.
- `src/story.rs`: `StoryFiber` (with its call snapshots), `StoryStatics`, `Suspend`.
  `src/rng.rs`: the PRNG.
- `src/remap.rs`: `Remap`, `RemapError`: values of one program rebuilt for another (scene hot
  swap, see [Moving to another program](#remap)).
- `src/hook.rs`: `FrameView`, `InstrHook`, `HookStop` (see [Debugger access](#debugger)).
- `src/host.rs`: `Host`, `HostObj`, `HostObject`, `HostFn`. `src/types.rs`: `TypeTable`.
- `src/trap.rs`: `Trap`, `TrapKind`.
- Tests: `src/tests.rs`, `tests/vm.rs`, `tests/story.rs`, `tests/introspection.rs` (frames,
  draws, the hook, code positions), with a `TestHost` in `tests/common/mod.rs`.

The byte format and the per-opcode semantics are in [The `.kagari` Format](../formats/kagari.md);
this chapter covers the machine around them.

## Design

**Decision.** A register machine over tagged values with value semantics, no raw memory and no
garbage collector: aggregates are `Rc` and copied on write; cells are `Rc<RefCell<Value>>`.

**Why.** Kagari has mutable value semantics with second-class references, so values never form
cycles except through a cell that stores a reference to itself (bounded, see below). Reference
counting is then exact and deterministic. Tagged values make every operation checkable, so a
malformed program can only panic, never corrupt memory; the verifier only has to guarantee what
the loop does not re-check (see [Relying on the verifier](#relying-on-the-verifier)). A register
VM matches the MIR the compiler lowers from (places and temporaries map to registers).

**Consequences.** The VM is single-threaded (`Rc`). Copying a value is O(1); the first write to
a shared aggregate clones one level (`Rc::make_mut`). `Value::Host` objects follow the same
rule through `HostObj::make_mut`.

## Loading

`Program::load(bytes)`:

1. `decode`, then `verify` (both from `kagari-bytecode`); failures are `LoadError::Decode` /
   `LoadError::Verify`.
2. Build every constant as a `Value` in index order (children are clones of earlier entries).
   A Rat with `den == 0` or a text constant with non-Text parts is `LoadError::BadConstant`.
3. Precompute: function and type indexes by path (`find_function`, `find_type`; the lowest id
   wins on duplicates), the `main` function, per function the `(instruction, byte offset)` debug
   pairs, and `std::Option`'s type id with a cached `None` (for VECGET). Unit, the empty array,
   the empty Vec and the empty path are shared values.

The engine boots by `Program::load`, checking the required features, binding every import to an
engine implementation and matching the std types (what it lacks fails the boot with
`BootError::Unsupported`, see [Compatibility](../std/builtins.md#compatibility)), then running
`main`.

## Values, cells and references

`Value` has one variant per run-time tag (`Uninit`, `Bool`, `Int`, `Decimal`, `Rat`, `Text`,
`String`, `Tuple`, `Array`, `Vec`, `Adt`, `Asset`, `Func`, `Closure`, `Handle`, `Ref`, `Host`,
`HostFn`). There is no separate heap object table: a "heap cell" is an
`Rc<RefCell<Value>>` created by CELL, and a story variable is a cell in `StoryStatics`.

`Ref { root, path }`: `root` is `RefRoot::Cell` or `RefRoot::Host` (a host part handed out by
an import); `path` is `Proj::Field(u16)` / `Proj::Index(u64)` projections.
`refs::resolve` turns a reference into an equivalent one with no reference along its path or at
its target, following stored references ("references to references collapse"). A self-referential
cell would loop forever; resolution stops after 65 536 hops with `FuelExhausted`. Writes go
through `refs::with_mut`, which unshares every aggregate along the path. A cell already
borrowed (a re-entrant write through an alias) is a host trap ("cell already borrowed").

`AdtTy` is either `Module(TypeId)` or `Synthetic(u32)`. The engine builds std values (an
`Option`, a `Duration`, …) even when the program never interned that type; `TypeTable::resolve`
returns the module's id when the path exists and otherwise registers a stable synthetic type
with the given variant names and enum flag. Equality compares `AdtTy`, so both sides must resolve
the same way; the engine resolves all std types once at boot (`StdTypes::resolve`).
`TypeTable::is_enum` tells an enum from a struct (the module's type table, or the synthetic
registration); the engine uses it to pass fieldless enum variants to shaders as their index.

## Frames and runs

A `Frame` is `{ func, pc, regs }`. Parameters arrive in `r0..params`; every other register
starts `Uninit`. `pc` is an instruction index and advances only once an instruction completes,
so a caller's `pc` stays on its CALL while the callee runs; RET pops the frame and writes the
value into the `dst` of the caller's CALL or CALLVAL.

Each *run* executes on its own `Vec<Frame>` until the bottom frame returns or a STEP suspends:

| Entry point | Used for | Kinds |
| ----------- | -------- | ----- |
| `Vm::call(host, func, args)` | `main`, renders, UI callbacks, any engine call into bytecode | any non-scene; arity checked (`KindMismatch`) |
| `Vm::call_value(host, callee, kind, args)` | calling a `Func`/`Closure`/`HostFn` value the engine holds (signals, `on_exit`) | CALLVAL rules |
| `StoryFiber::resume(vm, host, input)` | the story | the entry scene and everything it calls |

Runs nest: an import may call back into the VM (`Vm::call` is re-entrant). Nested runs share
the call depth and the fuel of the outermost run.

On a trap, every frame of the run is unwound into `Trap::backtrace` as
`(function, instruction index)`, innermost first, and the run's stack is cleared.

## The story fiber

The story state σ is *frames + story statics + PRNG* (`StoryFiber`). `StoryFiber::start(vm,
entry, args, statics, seed)` checks that `entry` is a scene and creates the first frame; nothing
runs yet. `StoryStatics::fresh(program)` makes one cell per story-variable static from its init
constant.

`resume(vm, host, input)` runs until the next STEP or the entry scene's return:

- On a STEP, the run returns `Suspend::Step { record, step }`: the step record (auto-deref'd)
  and a `StepId { func, id }`, the function containing the STEP and the STEP's step id operand
  (its source-order ordinal, see [MIR](../compiler/mir.md#step-ids)). The VM needs no STEP index
  table; `Program::step_path(step)` names it `{function path}#{id}`. The fiber remembers this
  last step. The top frame's `pc` stays on the STEP.
- The next `resume` writes `input` (the step's result: `()` for the first resume and for a
  `Say`, the chosen arm's `value` for a `Choice`) into the STEP's `dst` register and continues.
- `Suspend::Returned(value)` ends the fiber (the ending value). A fiber that returned or trapped
  refuses further resumes.

STEP, RAND and REFSTAT outside a story run are `KindMismatch` (the verifier already restricts
them to scenes and instant procedures; a plain `Vm::call` of an instant procedure has no story
context).

## Debugger access {#debugger}

The story debugger (`kagari-debugger`) reads the machine through these; none of them changes
what a run computes.

**Code positions.** `Program::offset(f, instr)` is the byte offset of the last Debug entry at or
before instruction `instr` (the Debug section maps code words to offsets; load converts them to
instruction indices), `Program::file(f)` the source file of `f`'s Debug entry, and
`Program::location` is `"{file}@{offset}"` from both. `instr_at_word(f, word)` /
`word_of_instr(f, instr)` convert between instruction indices (what `pc` and backtraces use)
and code word indices (what the Debug section and the disassembler use); `None` when no
instruction starts at that word. `kind(f)` and `params(f)` give the function's kind and
parameter count.

**Fiber introspection.** `StoryFiber::frames()` is the fiber's stack as `FrameView { func, pc,
regs }`, bottom (the entry scene) first: a fresh fiber shows the entry frame at `pc` 0, a
suspended one its top frame on the STEP and every caller on its CALL; empty once the fiber
returned or failed.

**Draw log.** Every RAND of a story run appends the produced value to the fiber's log;
`StoryFiber::draws()` is what the last `resume` drew, in order (`resume` clears it first). A
debugger replays the RNG-dependent part of the story graph in lockstep with it.

**Instruction hook.** `Vm::set_hook(Some(Box<dyn InstrHook>))` installs a hook (returning the
previous one). While installed, every run of the VM (story resumes, `call`, `call_value`,
nested runs) calls `InstrHook::check(func, pc, depth)` before each instruction, before its fuel
is charged; `depth` is the shared call depth. When it returns `true` the loop calls
`InstrHook::stop(&HookStop { program, types, frames, statics, depth })`: `frames` are the
current run's frames bottom first (for a story run, the fiber's), `statics` the story variables
when the run is the story fiber's (`None` for `call`/`call_value` runs). `stop` may block (a
debugger serving requests while paused); the hook is taken out of the VM for the call and put
back afterwards, so it is never re-entered. Then the instruction executes normally.

Detached, the hook costs one `Option` check per instruction: the check and stop live in a
`#[cold]`, non-inlined function. Measured with a tight `i128` loop of 10⁸ instructions (release,
median of 5 runs, repeated 4 times interleaved): 23.2 ns/instruction before the hook existed,
23.0 ns/instruction with it detached, −0.9 %, within run-to-run noise.

## Call snapshots {#call-snapshots}

Scene hot swap ([The Debugger](./debugger.md#hot-swap)) throws changed scene frames off the
stack and runs their call again. For that, a fiber can record a **call snapshot** at every scene
call: `StoryFiber::record_calls` turns it on (the engine does so only for a debugger). Recording
lives in the story run's `StoryCtx`: after CALL or CALLVAL pushes a scene frame, `CallLog::called`
records, under the new frame's stack index,

- the value of every story variable (an O(1) clone each: aggregates are copied on write);
- every reference argument of the call with the value behind it (`refs::read`); a reference into
  a host part cannot be read, and the snapshot is then marked incomplete;
- the PRNG state and the fiber's last step;
- the host's **mark**, an opaque `Rc<dyn Any>` the host set before the resume
  (`set_call_mark`); the engine stores where the resume started (trace position and screen).

RET drops the snapshots of the frames that returned (`CallLog::returned`), so the log always
matches the scene frames on the stack. The entry frame has none: it was not called. Memory grows
with the call depth only; this is a debugging aid and the engine never records for players.

`unwind_to_call(program, depth)` restores the snapshot of frame `depth`: it truncates the stack to
the caller (whose `pc` is still on its CALL), writes the story variables and the reference
targets back, restores the PRNG and the last step, drops the snapshots from there up, and leaves
the fiber `Fresh`, so the next `resume` executes the CALL again with the caller's registers (the
callee never writes them) and records a new snapshot. It returns the call's mark.
`has_call_snapshot`, `call_mark` and `step_record` (the record of the STEP a suspended fiber is
at) are what the engine's swap asks of a fiber.

## Moving to another program {#remap}

Function, type, asset and static indices differ between two builds, so `Remap` rebuilds values
for the new program **by path**, as saves store them: a function must exist with the same kind
and arity; a type must have the same definition (enum or struct, variant names, field names;
`TypeTable::shape`), and module and synthetic types map onto each other through
`TypeTable::resolve`; assets and statics must exist with the same kind. A closure moves only when
its function's code is unchanged (`same_code`, from the debug artifact's body hashes): closure
paths are positional. Cells keep their aliasing (one new cell per old cell, registered before its
value is rebuilt, so a self-referential cell terminates). Host objects move through
`HostObject::remap` (default: they cannot); the engine implements it for `Screen`.

`StoryFiber::transplant(remap, mark)` builds the fiber for the new program: the story variables
by path (one added or removed is `RemapError::StoryVariable`), every frame's function by path
(the new function must have the same code length, register count and opcodes, else
`RemapError::Frame`; the caller keeps only frames whose code is unchanged, so `pc` and registers
stay valid), every register value, and the call snapshots with their marks rebuilt by `mark`.

## Budgets {#budgets}

| Limit | Value | Where | On excess |
| ----- | ----- | ----- | --------- |
| Instruction budget (fuel) | `FUEL_PER_RUN` = 100 000 000 per top-level run, changeable with `Vm::set_fuel_per_run` | 1 per executed instruction; REPEAT additionally costs its count | `FuelExhausted` |
| Call depth | `Options::max_call_depth` (compiler option `recursion_depth`, default 2048) | every pushed frame, across nested runs and the fiber's suspended frames | `CallDepth` |
| Reference chain | 65 536 hops | `refs::resolve` | `FuelExhausted` |
| Registers per frame | 65 535 | the format (`u16`) | `E7002` at compile time |

The outermost run refills the fuel (`Vm::enter` at nesting 0). `with_fresh_budget` runs host
work, such as replaying a save inside an import, as if it were top-level: each run inside gets a
full budget, and the enclosing run's remaining fuel is restored afterwards.

A resumed fiber re-adds its suspended frames to the depth before running and subtracts them when
it suspends again, so story recursion counts against `max_call_depth` like any other.

There is no heap cap: memory is bounded only indirectly (fuel bounds how much a run can
allocate, REPEAT is charged per element). See [Open Questions](../process/open-questions.md).

### Scheduling

The VM does not preempt. The engine calls into it synchronously from its frame update: a story
run lasts from one STEP to the next, a render or UI callback runs to completion. Exhausting the
budget is a trap, not a yield; the budget exists so that a runaway loop in `fn` code stops the
game with a message instead of freezing the window or a browser tab. Story code cannot loop
without a step (the compiler's stepless-loop and stepless-recursion checks, `E5001`/`E5002`),
so normal story runs are short.

## The host interface {#host}

```rust
pub trait Host {
    fn import(&mut self, vm: &mut Vm, import: ImportId, args: Vec<Value>) -> Result<Value, Trap>;
    fn has_import(&self, import: ImportId) -> bool;
    fn call_host_fn(&mut self, vm: &mut Vm, f: &HostFn, args: Vec<Value>) -> Result<Value, Trap>;
}
```

- CALLIMP calls `Host::import` with the import id and the **raw** argument registers: a
  reference argument (`&self`, `&mut Screen`) arrives as a `Value::Ref`; the import reads it
  with `Vm::load` or edits through `Vm::with_mut`. The engine binds each `ImportId` to an
  implementation once at boot by the import's path and revision (see
  [Builtins and the Host ABI](../std/builtins.md)).
- HASIMP calls `Host::has_import`: `false` only for an optional import the engine lacks.
- `Value::Host(HostObj)` carries an engine object (`Screen`, `Element`, `Narrative`, …).
  `HostObject` provides `clone_object` (deep copy for copy-on-write), `type_name` (for traps),
  `eq_object` (structural equality for EQ; `None` means not comparable, which panics) and
  downcasting. Copies share the `Rc`; an import that mutates calls `HostObj::make_mut`.
- A host *part* is a `Ref` whose root is `RefRoot::Host`: an import returns `&mut Entity`
  or `&mut Prop<T>` this way. Bytecode can only pass it back to imports.
- `Value::HostFn { id, params }` is a callable the engine hands to bytecode (a signal getter or
  setter). CALLVAL with expected kind `fn` dispatches it to `Host::call_host_fn`; any other
  kind is `KindMismatch`. EQ on it panics like on closures.
- `Trap::host(message)` is how an import rejects arguments; it becomes `TrapKind::Host`.

## Traps {#traps}

`TrapKind` values and their causes are listed in
[The `.kagari` Format](../formats/kagari.md#panics). A `Trap` is `{ kind, backtrace, step }`;
`step: Option<StepId>` is the story's last step: a trap from `resume` gets the fiber's last step,
and the engine sets it for a trap while entering a step. `Trap::render(program)` produces
`vm panic: {kind} at {path} ({file}@{offset}), after step {step id}`, then one
`called from {path} ({loc})` line per outer frame; without debug info the location is
`instruction {i}`, and without a step the `, after step …` part is absent. Example:
`vm panic: index out of range at crate::story::FirstDate (story.kis@1234), after step
crate::story::FirstDate#28`. `Display` (no program) adds
`\n  after step {id} of function {n}`. The engine stops the game on the first trap and shows
the message on the crash screen; later traps are ignored.

## Relying on the verifier {#relying-on-the-verifier}

The interpreter never uses unchecked indexing (the crate denies `unwrap`, `panic` and
unchecked arithmetic), but it relies on `verify` for *meaning*:

- Register numbers, table indices and jump targets are in range, and code cannot fall off its
  end. If one were not, the loop reports `fault()`, an `Unreachable` trap that indicates a
  verifier bug, not a program error.
- Call arity of CALL and CALLIMP, the closure flag of CLOSURE, and the function kind rules are
  not re-checked in the loop; CALLVAL's are, because the callee is a run-time value.
- The `main` flag is unique and `main` takes no parameters; entry functions are scenes.
- Constants refer only to lower constants, so the one-pass constant build in `Program::load`
  is complete.

Everything about value *types* is checked at run time, so the verifier does not need a type
system. The engine trusts nothing more: imports re-check the tags and std types of their
arguments and trap with `Host` or `TagMismatch`.

## Invariants

- No `unsafe`, no panics: every failure is a `Trap` or a `LoadError`.
- Call snapshots never change what a run computes; a fiber without them runs identically.
- Values have value semantics: only `Ref` aliases. Any new aggregate or host object must
  copy on write.
- A STEP's step id and the function path are what the engine records about the story's
  position (read flags); the id comes from the compiler and the VM only reports it (see
  [Saves, Traces and Snapshots](./saves.md)).
- Determinism: identical program, seed and inputs give identical runs (no floats, no hash
  iteration order in semantics, the PRNG specified in the format chapter).

## When you change this

- New instruction or semantics change: [The `.kagari` Format](../formats/kagari.md) first, then
  `exec/`, tests in `tests/vm.rs`; load the `kagari-bytecode` skill.
- New budget or limit: document it here and in the Reference's runtime chapter if a studio can
  hit it.
- Host interface change: update every `Host` implementation (`kagari-engine/src/host/mod.rs`,
  `kagari-engine/src/test_support.rs`, `kagari-vm/tests/common/mod.rs`).

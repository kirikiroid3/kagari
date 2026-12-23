# The Engine

`kagari-engine` runs a compiled game. It owns the [VM](./vm.md), implements every std host
import, keeps the system machine (the mode stack and its UI) and the story machine (the running
game), models the screen, its timeline and the audio, persists settings, meta and saves, and
produces a platform-neutral draw list. It has no platform dependencies: a runtime such as the
[desktop runtime](./desktop.md) supplies storage, assets, time and thumbnails through the
`Platform` trait, draws the `Frame` with `kagari-render` and plays the `AudioCommand`s.

This chapter describes how the engine works. The user-visible behaviour is specified in the
Reference ([The Story Machine](https://kagari.suitsu31.club/en/reference/concepts/story/),
[The Game System](https://kagari.suitsu31.club/en/reference/concepts/system/)) and the STD Reference; the ABI
between std declarations and these imports is in [Builtins and the Host ABI](../std/builtins.md).

## Where in the code

| Path (`runtime_libs/kagari-engine/src/`) | Contents |
| ---------------------------------------- | -------- |
| `lib.rs` | `Engine` (`boot`, `input`, `update`, `frame`, `take_audio`, `quit`, …), `Platform`, `EngineState`, `HostCtx`, `BootError`, the `import_table!` macro |
| `host/mod.rs` | `Bindings` (every `ImportId` bound to a `StdImport` at boot) and `impl Host for HostCtx` |
| `system/` | `SystemConfig` (the decoded `System`), `SystemState`, the mode stack and `settle` (`modes.rs`), `std::system::nav` (`nav.rs`), settings and seen-set imports (`imports.rs`), the Crashed state (`crash.rs`) |
| `story/` | `GameFrame`, `Trace`, the backlog and `StoryClock` (`mod.rs`); the story driver (`driver.rs`); `std::narrative` imports (`narrative.rs`); reveal timing (`reveal.rs`) |
| `screen/` | the screen model (`model.rs`), the `&mut` parts handed to bytecode (`parts.rs`), the step runtime and timeline (`runtime.rs`), sampling (`sample.rs`), screen to `Frame` nodes (`draw.rs`), the `std::screen` imports (`mod.rs`) |
| `anim/` | easings, interpolation, motions and transition progress |
| `audio/` | `AudioCommand`, `Bus`, the channel imports (`mod.rs`) and `AudioModel` (`model.rs`) |
| `ui/` | the reactive graph (`reactive.rs`), the element arena (`element.rs`), `std::ui` imports (`imports.rs`), layout, focus and controls, styles, text styles and the layout cache (`text.rs`), drawing (`draw.rs`) |
| `input/` | `InputEvent`, `Key`, `MouseButton`, `PadButton`, dispatch (`mod.rs`) and `System::bindings` (`bindings.rs`) |
| `store/` | `settings.kisave` and `meta.kisave` (`mod.rs`), VM values as `.kisave` tables (`value.rs`) |
| `saves/` | slots, saving, autosave and loading (`mod.rs`), the file layout and choice IDs (`trace.rs`), replay, the drive loop and `Divergence` (`replay.rs`) |
| `debug.rs` | what a debugger needs: `GameView`, `Pilot`, `debug_probe`/`debug_jump`/`debug_step`, the hold, live step breakpoints, the instruction hook, call recording ([below](#debugger-access)) |
| `swap.rs` | scene hot swap: `Engine::debug_swap`, `SwapPlan`, `SwapOutcome` ([below](#hot-swap)) |
| `values/` | `STD_ADTS` (`table.rs`, the std types the engine reads or builds, in declaration order), `StdTypes`, typed decoders (`decode.rs`), shader arguments (`shader_args.rs`) |
| `assets.rs` | `AssetStore`: lazily loaded images (size and encoded bytes), fonts, shader sources, audio lengths, save thumbnails |
| `frame.rs` | the `Frame` draw list |
| `test_support.rs`, `tests/` | fixture compilation through `kagari-lang`, a fake platform, engine tests |

Related crates: `runtime_libs/kagari-vm` ([The VM](./vm.md)), `runtime_libs/kagari-text` and
`runtime_libs/kagari-render` ([Text and Rendering](./text-render.md)),
`runtime_libs/kagari-compat` ([below](#runtime-profiles-and-kagari-compat)).

## Structure

<!-- diagram: engine-components (mermaid-ish)
flowchart LR
  loop["Runtime loop (app.rs, headless/)"] ==>|"input, update, frame, quit"| engine
  subgraph engine["Engine"]
    vm["Vm (StoryFiber, fuel)"] ==>|CALLIMP| host["HostCtx (imports by std path)"]
    host ==>|call_value| vm
    host ==> state
    subgraph state["EngineState"]
      system["SystemState: modes, stores, saves"]
      ui["UiState: signals, mounts, focus"]
      game["GameFrame: fiber, screen, trace"]
      audio["AudioModel: channels, voice"]
      assets["AssetStore: images, fonts, thumbs"]
      text["TextSystem: styles, layout cache"]
      nav["pending_nav: NavOps applied by settle()"]
    end
  end
  engine ==>|calls| platform["Platform: stores, assets, time, seed, thumbnails"]
  engine ==> render["kagari-render: Frame to wgpu"]
  engine ==> kira["kira (desktop): AudioCommand"]
  engine ==> ktext["kagari-text: shaping, layout"]
-->
{{#include ../diagrams/engine-components.svg}}

`Engine` holds three things: the `Vm`, the `EngineState` and the time of the last call. The `Vm`
stays outside `EngineState` so that a host import can borrow both: every VM entry receives a
`HostCtx { state: &mut EngineState, platform: &mut dyn Platform, now_ms }` as its `Host`, and an
import that must run bytecode (a render, a component, a reactive closure) calls back into the
`Vm` it was given.

| `EngineState` field | Contents |
| ------------------- | -------- |
| `program` | the loaded `Program` (`Rc`) |
| `std` | `StdTypes`: the `AdtTy` of every std type in `values/table.rs` |
| `assets` | `AssetStore` |
| `text` | `TextSystem`: the system font and text style, the layout cache |
| `audio` | `AudioModel` |
| `system` | `SystemState`: bound imports, the decoded `System`, the stores, the mode stack, held inputs, the save index, the window state, the crash, the script hash |
| `ui` | `UiState`: the reactive graph, the element arena, the mounted modes |
| `game` | `Option<GameFrame>`: the running game; "a game is running" is exactly `game.is_some()` |
| `pending_nav` | navigation requested during a VM entry, applied by `settle` |

The `Platform` trait is everything the engine asks of the machine:

| Method | Used for |
| ------ | -------- |
| `read_store`, `write_store`, `delete_store` | `settings.kisave`, `meta.kisave`, `save-*.kisave` |
| `read_asset` | asset bytes by bytecode asset path |
| `audio_duration_ms` | voice and one-shot lengths (auto mode, `wait_for_voice`, timeline lengths) |
| `video_info` | a movie's `VideoInfo { width, height, duration_ms, has_audio }`; `None` when it is missing or cannot be decoded |
| `render_thumbnail` | the 320×180 save thumbnail of a `Frame` |
| `local_time` | the save timestamp |
| `random_seed` | the PRNG seed of a new story (`nav::start`) |
| `set_title` | called once after `main` returned, before the first store access (the desktop data directory depends on the title) |
| `program_changed` | a debugger swapped in a rebuilt program, before it boots: drop open archives and decoded assets (textures, sounds); nothing by default |

**Decision.** The engine has no platform code; a `Platform` implementation, a renderer for
`Frame` and a player for `AudioCommand` make a runtime.
**Why.** The windowed runtime, the headless runtime and the engine's own tests drive the same
engine, and a later web runtime needs no engine fork.
**Consequences.** Everything time-dependent takes `now_ms` from the caller; the engine never reads
a clock. Assets are decoded lazily through `read_asset`.

## Boot

`Engine::boot(bytes, platform, now_ms)`:

1. `Program::load` parses and verifies the bytecode ([The VM](./vm.md)); a failure is
   `BootError::Load`. The message names the Kagari version that built the game when it differs
   from this engine's.
2. The script hash, the lowercase hex SHA-256 of the whole `game.kagari`, is computed for saves.
3. `Bindings::new` checks the required features and resolves every import of the module by its std
   path and revision (below). What the engine lacks is `BootError::Unsupported`.
4. `EngineState::new` matches the std types by name (`StdTypes::resolve`, the same error) and
   initializes every `Setting` and `Meta` static to its init constant (`Stores::initial`).
5. `main` runs. Navigation requested during `main` is dropped with a warning.
6. `SystemConfig::decode` reads the returned `System` by field index (`title`, `resolution`,
   `start`, `game`, `save_slots`, `auto_slots`, `backlog`, `font`, `text`, `settings`,
   `bindings`). The 13 handles of `Settings` must be `Setting` statics. A malformed value is a
   `BootError::Trap` with the message `` `main` returned a malformed `System`: <field> ``; a zero
   resolution side is an error too.
7. `platform.set_title(title)`, then the stores are loaded (`settings.kisave`, `meta.kisave`).
8. Every font asset is loaded in asset order; the system font and the `System::text` style are
   decoded into the `TextSystem`. A failure is `BootError::Asset`.
9. The window state is set (title, design resolution), the volume and fullscreen settings are
   applied, and every in-range save slot's listing and thumbnail are read (`saves::load_all`).
10. `NavOp::Goto(System::start)` is pushed and `settle` runs. A trap from here on does not fail
    the boot: the engine starts in the Crashed state.

The desktop runtime maps `BootError::Trap` to exit status 3 and every other boot error to 2
([The Desktop Runtime](./desktop.md#exit-statuses)).

## The frame loop

The runtime calls the engine at three points. Each takes `now_ms`, the runtime's monotonic
millisecond clock (engine time).

<!-- diagram: engine-loop (mermaid-ish)
flowchart LR
  input["input()"] ==> dispatch["dispatch: UI, then bindings"] ==> s1["settle"] ==> h1["flush_played"]
  update["update()"] ==> tick["driver::tick: auto, skip"] ==> hud["HUD shown"] ==> s2["settle"] ==> flush["ui::flush"] ==> s3["settle"] ==> stick["screen.tick: fire audio"] ==> fl["flush: played, stores"]
  frame["frame()"] ==> layout["layout::run"] ==> draw["draw mounts: still, crash"] ==> f["Frame"] ==> renderer["Renderer (kagari-render)"]
-->
{{#include ../diagrams/engine-loop.svg}}

| Call | Steps |
| ---- | ----- |
| `input(event, platform, now)` | `input::dispatch` (the top mount's UI first, then the bindings), `settle`, record newly heard audio and watched movies (`audio::flush_played`) |
| `update(platform, now)` | `driver::tick` (auto and skip, only while the game is on top), recompute the HUD fade state, `settle`, `ui::flush` (re-run dirty reactive computations), `settle` again (effects may navigate), `screen.tick` (start and stop movies, fire the audio of timeline items that started), record newly heard audio and watched movies, write dirty stores |
| `frame(now) -> Frame` | the crash frame when crashed; else `ui::layout::run`, then the mounts are drawn bottom to top |
| `take_audio()` | the `AudioCommand`s queued since the last call |
| `window()` | the `WindowState` the game asks for: title, design resolution, fullscreen, quit |
| `quit(platform)` | autosave a game that is at a step, write the stores, set `WindowState::quit` |

Every call is a no-op once the game has crashed or quit. A trap from any step is caught by
`Engine::with_ctx` and turns into the Crashed state ([Errors](#errors-traps-and-the-crashed-state)).

## Host calls

The VM executes `CALLIMP` by calling `Host::import(vm, ImportId, args)`; `HostCtx` implements it
by indexing `Bindings` with `ImportId.0` and calling the bound `StdImport`.

- **Import tables.** Each std module area declares an enum with `import_table!`, one variant per
  std path and revision: `ScreenImport` (`std::screen::*`), `AudioImport`
  (`std::screen::audio::*`), `NarrativeImport`, `SystemImport`, `NavImport`, `SavesImport`,
  `UiImport`. `StdImport::find` asks them in that order; the first that knows the pair wins. Each
  enum has a `call(self, ctx, vm, args)` that matches on the variant.
- **Binding at boot.** `Bindings::new` maps every import of the module once. A path, revision,
  kind or parameter count no table has fails the boot with ``the game needs `<path>`, which this
  runtime does not provide``, unless the import is optional: then it stays unbound, HASIMP
  reports it missing and a call panics. So a program can only call what this engine implements,
  and a missing import is found before any code runs.
- **Arguments.** `values::arg(vm, path, args, i)` returns argument `i` by value, loading a
  cell-rooted `Value::Ref` through `vm.load`. `&mut self` receivers stay references: the screen
  imports resolve them to a screen part (`screen/parts.rs`).
- **Std values.** Std structs and enums are positional `Value::Adt`s. `values/table.rs` lists the
  path, variants and fields of every std type the engine reads or builds, in `.kis` declaration
  order; `StdTypes::resolve` maps each to the program's type, or a synthetic type when the program
  never mentions it. `StdTypes::variant` and `fields` return a value in the engine's layout and
  `make` builds it in the program's, so decoders read fields by index whatever version built the
  game ([Compatibility](../std/builtins.md#compatibility)). Never read the fields of a std value
  directly.
- **Host objects.** Opaque std types are `Value::Host(HostObj)`: `ScreenObj`, `NarrativeObj`,
  `ArmObj`, `DivergenceObj`, UI elements and placed elements, screen parts and pending changes.
  Signal getters and setters are `Value::HostFn`; the VM calls them through
  `Host::call_host_fn`, which `ui::reactive::call_host_fn` implements.
- **Re-entry.** An import that runs code calls `vm.call_value(ctx, f, kind, args)` with the kind
  the callee must have: renders run as `FnKind::Const`, components, handlers and reactive closures
  as `FnKind::Fn`. The VM checks the kind.
- **Errors.** An import reports misuse with `Trap::host(message)`; there is no recoverable error
  channel. Expected failures are std values instead (`nav::load` returns `Result`).
- **Static initializers.** `std::system::setting` and `std::narrative::meta` are imports only so
  that the compiler can type them; they are evaluated at compile time into static init
  constants. Calling them at run time traps.

**Decision.** Imports are resolved by std path string at boot, and every engine-side type
decoder reads std values positionally against a checked table.
**Why.** The bytecode is untrusted input ([Design Decisions](../foundations/decisions.md)): it
cannot load native code, only name imports the engine build provides. Binding once at boot keeps
dispatch an array index.
**Consequences.** Renaming a std item or reordering its fields is an ABI change: update the
import table or `values/table.rs`. `values/tests.rs` compiles
`tests/fixtures/std_types/main.kix` and checks `STD_ADTS` against the compiled program.

Each outermost VM entry gets a fresh instruction budget (`kagari_vm::FUEL_PER_RUN`, 10⁸); a
runaway handler traps instead of hanging the frame. Save replay runs under
`Vm::with_fresh_budget`, so each replayed step has its own budget.

## The mode stack and navigation

`SystemState::modes` is the system machine's stack, bottom to top. Each `Mode` has a kind and the
`ModeId` of its UI mount.

| `ModeKind` | Component | Pushed by | Narrative handle | Autofocus |
| ---------- | --------- | --------- | ---------------- | --------- |
| `Root` | `fn() -> RootPage` | `nav::goto`, boot, the end of a story | no | yes |
| `Game` | `System::game`, `fn(Narrative) -> Element` | `nav::start`, a load | yes | no |
| `Overlay` | `fn() -> Overlay` | `nav::call`, `Action::Open` | no | yes |
| `GameOverlay` | `fn(Narrative) -> GameOverlay` | `Narrative::call`, `Action::OpenInGame` | yes | yes |
| `Dialog` | `fn() -> Dialog` | `nav::dialog` | no | yes |

Navigation is deferred. `nav::*`, `Narrative::call` and the bindings push a `NavOp` onto
`pending_nav`; `settle` applies them after the VM returns. `settle` loops until nothing is left:
it pops the first `NavOp`; when there is none and the game mode is on top, it applies the game's
pending story input; it stops early once the game has crashed or quit.

| `NavOp` | Effect |
| ------- | ------ |
| `Call(f)`, `Dialog(f)` | push an `Overlay` / `Dialog` |
| `CallGame { component, generation }` | push a `GameOverlay` if the game of that generation is still the base; else ignored with a warning |
| `Back` | pop the top mode unless it is the base; resume the story clock and movie audio (`AudioModel::resume_movies`) when the game is on top again |
| `Goto(f)` | unmount everything, drop the game, push `Root` |
| `Start { entry, args, on_exit, seed }` | create a `StoryFiber`, unmount everything, install a new `GameFrame` with a fresh `Trace`, push `Game`, resume the fiber to its first step |
| `Restore(frame)` | unmount everything, install the replayed `GameFrame` with a fresh story clock, push `Game`, restart the current line's voice |
| `Quit` | `quit_now`: autosave, write stores, set `quit` |

Pushing any mode over the game pauses the story clock, completes every running animation of
the current step (`ScreenRuntime::complete_all`), so the screen below is still, and pauses movie
audio (`AudioModel::pause_movies`; the movie pictures follow the paused story clock). Clearing the
stack ends the game's audio and lets the system music return.

`nav::start` checks that its first argument is a pointer to an `#[entry]` function and that the
arguments are a tuple; the seed comes from `Platform::random_seed`. `nav::load` is the one
navigation that does work immediately, because it returns a `Result`: it replays the save at
once and queues a `Restore` only on success ([Saves](./saves.md)).

**Decision.** Navigation is queued and applied after the outermost VM entry returns.
**Why.** UI handlers run inside the reactive graph and inside a mounted mode. Unmounting that
mode, or the whole stack, while its code runs would free the computations and elements the VM is
using. Deferral also gives a deterministic order: operations apply in the order they were
requested.
**Consequences.** A handler that calls `nav::goto` and then reads state still sees the old stack.
Story input (`Narrative::advance`, `select`) is deferred the same way.

## The system UI: signals and reactivity

UI follows SolidJS semantics. A component runs once, untracked; reactive closures re-run when a
source they read changes. The implementation is `ui/reactive.rs`.

- **Graph.** Computations (`Comp`) live in generational slots (`CompId { index, generation }`).
  Each has a kind, an owner, the child computations, elements and signals its last run created,
  the sources it read, a creation sequence number and a dirty flag.
- **Kinds.** `Root` (a mount's scope) and `Row` (an `each` row or `show` branch) are scopes that
  never re-run. `Effect`, `Prop` (a reactive attribute writing one `PropSlot` of an element),
  `Child` (an element closure), `Each`, `Show` and `SelectOption` re-run.
- **Sources.** `SourceKey`: `Signal(n)`, `Setting(id)`, `Meta(id)`, `NarrativeLine`,
  `NarrativeMenu`, `NarrativeHud`, `NarrativeHistory`, `NarrativeMode`, `SaveInfo(slot)`,
  `SeenImage(id)`, `Heard(id)`, `Watched(id)`. A read import calls `ui.track(key)`; a write calls
  `ui.invalidate(key)`.
- **Tracking.** A stack of `Run { owner, tracking }` says who owns what is created and who records
  what is read. `run_comp` resets the computation (disposing what its last run made), pushes
  itself as owner and tracker, calls its closure, then applies the result to its element.
  `run_untracked` (components, handlers) pushes an owner without a tracker.
- **Signals.** `signal(init)` stores the value in the graph and returns a getter `HostFn` with an
  even id and a setter with the next odd id. The setter invalidates only when the new value is
  not equal (`value_eq`). A signal belongs to the computation that created it and dies with it;
  using it afterwards traps (`signal used after its mode was closed`).
- **Flush.** Invalidation queues dirty computations by creation sequence. `ui::flush` re-runs
  them in creation order, batch by batch, at most 100 rounds; a graph still dirty after that traps
  (`reactive update did not settle`). Flush runs only in `update`, so several invalidations in
  one frame cost one re-run.
- **Mounts.** `ui::mount` allocates a `ModeId` (never reused), runs the component under a new
  `Root` scope with the `Narrative` handle as argument for `Game` and `GameOverlay`, unwraps the
  mode newtype, and records the root element. Unmounting disposes the root scope and with it every
  computation, element and signal of the mode.
- **Layout, focus, drawing.** `ui/layout.rs` measures and arranges every mounted tree in design
  pixels when `layout_dirty` is set. `ui/focus.rs` handles keyboard, pad and mouse input for the
  top mount only: focus order (`focus_order` first, then document order), activation, sliders,
  selects, scrolling. Unconsumed input goes on to the bindings. `ui/draw.rs` turns each mount into
  `Frame` nodes ([Text and Rendering](./text-render.md#how-the-engine-builds-a-frame)).
- **Fragments.** `Kind::Each` and `Kind::Show` are fragments (`Kind::is_fragment`). When the
  parent is a `Column` or `Row`, `Layouter::flex_items` splices the fragment's children into the
  parent's flex items, recursively through nested fragments, so they take the parent's `gap` and
  `align`. The spliced fragment is never measured or arranged, and `Arena::is_spliced` tells
  `draw.rs` to skip its `background` and `opacity`: none of its `Mods` apply. Under any other
  parent (layer, scroll, button, toggle, an unspliced fragment, or as the root) a fragment is one
  item and lays out as a column (`Shape::Flex(Axis::Y)`) with its own `Mods`. The user-facing rule
  is [`each` and `show` in rows and columns](https://kagari.suitsu31.club/en/std/ui/#flattening).

Engine events invalidate the matching sources: entering a step invalidates `NarrativeLine`,
`NarrativeMenu` and `NarrativeHud`; a backlog push `NarrativeHistory`; a play-mode change
`NarrativeMode`; a save or delete `SaveInfo(slot)`; a new seen image `SeenImage(id)`.

## The story driver

A running game is a `GameFrame` (`story/mod.rs`):

| Field | Meaning |
| ----- | ------- |
| `generation` | the game's number; `Narrative` and `Arm` handles carry it, and a handle of an ended game traps or is ignored |
| `fiber` | the `StoryFiber`: the story's call stack, its story-variable cells and its PRNG ([The VM](./vm.md)) |
| `screen` | the `ScreenRuntime` of the current step |
| `current` | `None`, `Say(SayStep)` or `Choice(ChoiceStep)` |
| `step_serial`, `step_entered` | the step counter and the story time of the step's entry |
| `reveal` | the `RevealRun` of the current line |
| `trace` | what a save records ([Saves](./saves.md)) |
| `backlog` | `BacklogEntry`s with the trace position each was reached at, capped at `System::backlog` |
| `mode`, `hide_window`, `skip_ready_at` | play mode (`Normal`, `Auto`, `Skip`), hidden window, skip pacing |
| `clock` | `StoryClock`: engine time minus the time spent paused under overlays |
| `on_exit`, `pending_input`, `hud_shown` | the exit handler, the deferred story input, the HUD fade state |

The story variables, the call stack and the PRNG state exist only inside the fiber. System code
reaches the game only through the `Narrative` handle, so nothing outside the story can read or
write story state, and the engine never serializes it: a load rebuilds it by replay.

**Resuming.** `driver::resume` takes the fiber out of the frame, resumes it with an input value
(unit after a `Say`, the arm's value after a selection) and puts it back. The fiber runs until the
next `STEP` (`Suspend::Step { record, step }`, `step` a `StepId`) or until the entry scene returns
(`Suspend::Returned`).

**Entering a step.** `enter_step(ctx, vm, record, step)` receives the step record and its
`StepId`; a trap while entering it (render, malformed record) gets `trap.step` = that step if
unset:

1. The record must be a `std::narrative::Say` or `std::narrative::Choice`.
2. The previous voice stops, unless `voice_sustain` is on.
3. The render runs: `render(screen)` as `const fn` with the screen the next step receives
   (`render_input`), or the screen unchanged when the step has no render. The result becomes the
   new `ScreenRuntime` (below); the images it shows are loaded; new images enter the seen set.
4. A `Say` keeps its step ID (`SayStep.step`, named `<function path>#<id>`, the step's
   source-order ordinal in its function, see [Saves](./saves.md#choice-ids-and-positions)) for
   its read flag, pushes a backlog line (the `history` text when given),
   builds the reveal plan at the player's text speed, and starts the voice at the text start.
5. A `Choice` decodes its id (a text, flattened to plain characters), its arms (text, shown, value)
   and each arm's ID ([Saves](./saves.md#choice-ids-and-positions)); a choice with no shown arm
   traps. The disabled arms and the menu alignment come from the step's screen.
6. The backlog is trimmed, the timeline ticks once, the narrative sources are invalidated, and a
   choice is autosaved.

While a save is replayed (`SystemState::replaying`), steps are entered without read flags, seen
sets, meta writes, voices, timeline ticks, autosaves or logs.

**Advancing.** `Narrative::advance` and `Action::Advance` set `pending_input` (the first input of
a frame wins); `settle` applies it while the game is on top. The Advance chain is:

1. if the timeline or the reveal is still running, complete both (the current reveal segment);
2. else, if the reveal waits at a click pause, release it;
3. else go to the next step: mark the line read, count it in the trace
   (`steps_after_last_choice`), resume the fiber.

**Selecting.** `Narrative::select(arm)` checks that the `Arm` handle belongs to this game and to
the current step (`generation` and `step_serial`); a stale arm is ignored with a warning. The
selection pushes a `Chosen` backlog entry, appends the choice ID to the trace, resets the step
count and resumes the fiber with the arm's value.

**Finishing.** When the entry scene returns, the step becomes `None`, the exit handler runs as
`fn` with the returned value, and when it navigated nowhere the stack resets to `System::start`.

**Play modes.** `driver::tick` runs once per `update` while the game is on top. Hold-skip (a held
`HoldSkip` binding) makes the effective mode `Skip`.

| Mode | Behaviour |
| ---- | --------- |
| `Skip` | at an unread line without `skip_unread`, falls back to `Normal`; else completes the step at once and goes on 50 ms later; ends at a choice |
| `Auto` | at a click pause, releases it after `auto_delay`; at the end of a line, goes on after `auto_delay + auto_delay_per_char × units`, and after the voice ends when `wait_for_voice`; paused while the window is hidden |

Fallbacks when a setting has no value: text speed 30 ms, `auto_delay` 3000 ms, per-character
delay 0, `skip_unread` false, `wait_for_voice` true, `voice_sustain` false, window opacity 100 %,
animations on.

## Debugger access

`debug.rs` is the engine side of the story debugger ([The Debugger](./debugger.md)). It keeps the
debugger out of the engine's state: positions are traces, and every move goes through the replay
loop.

- **Drives.** `saves/replay.rs` has one loop, `run`: it follows a trace (exactly as a load
  replays it, with the same `Divergence`s) and then asks a `Pilot` what to do at each step
  (`Steer::Next`, `Select(index)`, `Stop`). The pilot also observes every step entered, with a
  `GameView`: the step record, its render value, the fiber (frames, story variables, the draws of
  the last resume), the trace and how the step was reached (`Arrival`). `replay` is this loop with
  a pilot that stops at once. Drives run with `replaying` set, so nothing persistent or audible
  happens.
- **Probe, jump, step.** `Engine::debug_probe` drives a scratch game and drops it (lookahead,
  seed search). `debug_jump` replays a trace, steers on and installs the result with
  `NavOp::Restore`, like a load, so the new step shows at once and the animations in between are
  skipped. `debug_step` steers the live game in place and installs it the same way; when the
  story returns it goes back to the last step reached, and when the drive fails (a trap, a pilot
  error) it replays the trace it started from.
- **The hold.** Every debugger move leaves the game held, and so does a live step entering a step
  breakpoint (`debug_set_breakpoints`) or a pause (`debug_pause`). While held, `settle` drops the
  player's story input and `driver::tick` does nothing (no auto, no skip); the system UI keeps
  running. The hold names the game's generation, so a load or a new game ends it.
  `debug_take_stop` reports a stop the live game made by itself; `debug_release` ends the hold
  (the debugger's live server calls it after a move of a game the player was playing,
  [The Debugger](./debugger.md#positions-and-moves)).
- **The instruction hook** (`set_instr_hook`) is the VM's ([The VM](./vm.md)); the engine only
  passes it through.
- **Call recording** (`debug_record_calls`): every story fiber the engine starts from then on
  (a new game, a load, a debugger's drive) and the running one record call snapshots
  ([The VM](./vm.md#call-snapshots)). Before each resume, `driver::resume` sets the fiber's call
  mark to a `CallMark`: the trace position and the screen the next step's render receives
  (`ScreenRuntime::render_input`). A runtime turns recording on only when a debugger channel is
  open on a debug build.

**Decision.** The debugger moves the story only by replaying traces through the save replay loop.
**Why.** What the debugger shows must be what play reaches: a trace is already the witness of a
position, and replay is already deterministic and free of side effects.
**Consequences.** A move costs a replay from the entry scene (`debug_step` avoids it by steering
the live game on). Snapshots would make moves cheaper ([Saves](./saves.md#snapshots-and-the-script-hash)).

### Hot swap {#hot-swap}

`Engine::debug_swap(bytes, platform, now, plan)` replaces the running program with a rebuild;
the debugger computes the `SwapPlan` from the two debug artifacts: `changed(old function)` (its
code, or a non-scene function it runs in its frame, changed), `same_code(old, new)` and a
`restart` reason (story variables added, removed or retyped).

1. The dirty stores are written, `Platform::program_changed` drops the old build's assets, and the
   new program boots like a fresh start (`main`, stores, fonts, `System::start`). A boot failure
   returns the `BootError` and keeps the running program. The instruction hook, the pause flag and
   call recording carry over; step breakpoints do not (the debugger sets them again).
2. Without a game at a step, the new program stays at `System::start` (`NoGame`).
3. Otherwise the outermost frame whose code changed is found, widened to the scene frame that runs
   it. The story **restarts** from its entry with the same arguments and seed (`drive_trace`,
   installed like a jump) when the plan says so, when that frame is the entry scene, or when its
   call has no snapshot (the game started before recording, or a reference argument into a host
   part).
4. Else the fiber is unwound to that call (`unwind_to_call`; with no changed frame, nothing is
   unwound and the current step is entered again) and moved to the new program with `Remap`:
   the fiber (`transplant`), the screen of the call's mark (`ScreenObj` implements
   `HostObject::remap`; only a screen at a step's entry moves), the entry and its arguments, the
   exit handler (dropped when it cannot move) and the backlog before the call (lines that cannot
   move are dropped). Any `RemapError` restarts from the entry, with its text as the reason: a
   type whose definition changed, an asset or static that is gone, a closure whose code changed.
5. A new `GameFrame` with the trace cut at the mark's position runs under `replaying`: the fiber
   resumes (executing the call again) or `driver::reenter` enters the current step again; the
   result is installed with `NavOp::Restore` and held, so the new state shows at once without
   animations. A trap or a return there restarts from the entry instead. When even the restart
   fails, the outcome is `Reset` and the game is at `System::start`.
6. The old engine's audio stops before anything the new one plays (`AudioModel::take_over`), and
   the new engine replaces the old one.

**Decision.** A swap boots the new program from scratch and moves only the story over; the mode
stack is not kept. **Why.** `main` decides the whole system (`System`, settings, bindings), and the
UI's reactive graph, signals and mounted components hold the old program's functions; rebuilding
them is a boot. **Consequences.** Menus open over the game are closed by a swap; the game is shown
held, like after a debugger move.

## Screen state and the timeline

`std::screen::Screen` is the host object `ScreenObj` (`screen/model.rs`), a port of the
compiler's `core/kagari-lang/src/eval/machine/screen.rs` with typed fields
([Constant Evaluation](../compiler/eval.md)). It has two parts:

- `LogicalScreen`, the persistent state after a render: entities (`BTreeMap<u32, Entity>` with
  plane, z, position, anchor, scale, rotation, opacity, filter, mix, mask, local motion, fill,
  parts (an image or a paint each), the parts' `Resize`s (`Entity::resize`, by part; a part
  without one is `Natural`), label, movie, flip and gate), the HUD (text window, quick menu, side
  image and its `Resize`), the camera, the screen filter, the music channel and four ambience
  channels. Screen equality compares only this part; the consistency analysis relies on that.
  `Screen::empty()` gives the `BACKGROUND` entity's `MAIN` layer `Resize::CoverScreen`: `Cover`
  of the design resolution, resolved when drawn, because the compiler's model (its
  `LayerResize::CoverScreen`) does not know the resolution.
- `StepState`, which belongs to one step: the timeline cursor, the text start cursor, the
  scheduled items, the choice menu's disabled arms and alignment, and despawning entities.

Imports never mutate a screen in place behind the VM's back: `&mut Entity`, `&mut Prop<T>` and
the other parts are host references into the screen value the render holds (`screen/parts.rs`). A
change such as `prop.change(v)` returns a pending change; `apply_animation` commits it with a
`Tween`, `Transition` or `AudioFade`, which updates the logical screen at once and schedules an
item on the timeline.

**The step runtime.** `ScreenRuntime` (`screen/runtime.rs`) holds the returned screen, the logical
screen of the step before (`base`), the entry time and one `ItemState { start, length_ms, fired }`
per scheduled item. Each item starts at a `Cursor`:

| Anchor | Start |
| ------ | ----- |
| `Entry` | step entry |
| `Mark(n)` | when the reveal reaches `Mark(n)` (unresolved while the reveal waits at an earlier click pause; a mark the text lacks resolves to the reveal end) |
| `Barrier(n)` | the end of the first `n` items (`barrier()`) |

plus the animation's delay. Item lengths are the tween or transition duration (plus the hold of
`ThroughColor`), the motion's last key times its repeat count, the travel's duration, the fade
lengths of an audio change, or the sound length; a `Despawn` (below) has length 0. A swap to a
non-looping movie lasts `max(transition length, movie length)` (the length from
`AssetStore::video_info`, 0 when the movie cannot be read), so the step waits for the movie like
it waits for `screen.play(sound)`; a looping movie counts only its transition. With the
`animations` setting off, delays and visual lengths are 0; audio and movie lengths are kept. The
text start (where the reveal and the voice begin) is computed from the `begin_text` cursor,
ignoring items that depend on a mark.

`tick(now, …, assets)` resolves the starts it can, then syncs movie audio
(`AudioModel::sync_movies` with `movies_at(now)`, the movie of every entity `sample` would draw),
then fires the audio of items that have started; a sound scheduled at the same instant as a movie
therefore still plays. `complete_all(now, …, assets)` (a click, skip, an overlay) ends every
resolved item now and drops one-shots that have not started. Items waiting on a mark stay pending.
`ScreenRuntime::from_step`, `tick` and `complete_all` take the `AssetStore` for the movie facts.

**Sampling.** `screen/sample.rs` computes the `VisualScreen` at a story time: per property and
layer target, the latest committed item that has started is active, and it starts from the value
of the latest earlier item on the same target (the cut-to-end rule), or from the base. Easing
applies to tweens; transitions give a layer pair with a progress; motions add their relative
path. Entities are sorted by `(plane, z, id)`. Drawing is described in
[Text and Rendering](./text-render.md#how-the-engine-builds-a-frame).

**Despawns.** `despawn(id)` moves the entity record from the logical screen to
`StepState::despawning` and schedules `ScheduledKind::Despawn` on `Target::Entity(id)` at the
cursor. Sampling draws a despawning entity while any item on its targets (the `Despawn`, its
props, layers, motions and travels) is unresolved or ends after `t`, so it disappears at the
later of the despawn cursor and the end of its animations; `barrier()` and `complete_all` cover
the `Despawn` like any other item. `entity(id)` before the step ends moves the record back; the
`Despawn` item stays (indices are `Barrier(n)` anchors) and only counts towards barriers and
`timeline_running`.

### Shader effects

A `Filter`, `Mix`, `Mask` or `LocalMotion` value, the texture and mask of a `Paint` and the shader
of a `TransitionalMotion` decode into an `EffectSpec` (`values/decode.rs`): the shader asset, the
argument value as the program built it, the argument converted for the shader (`ArgValue`,
`values/shader_args.rs`), its bytes in WGSL storage layout (`kagari_shader::pack`) and, for a
local motion, its `LocalMotionBehavior`. Conversion happens when the value is set, so a value a
shader cannot read traps in the import that received it (`` `<import path>`: shader arguments
contain a … value ``). Two effects are equal when their shader, behaviour and argument values
are, as in the compiler. Arguments over `kagari_shader::MAX_ARGS_BYTES` (16384) are logged and
the effect is not drawn.

| Argument value | `ArgValue` |
| -------------- | ---------- |
| `bool` | `U32` 0 or 1 |
| integer | `I32` when it fits, else `U32` when it fits, else a trap |
| `Decimal`, `Rat` | `F32` (nearest) |
| `Color` | `Vec4`, premultiplied linear |
| `Point`, `Offset`, `Size` | `Vec2` in px |
| `Anchor` | `Vec2` of fractions |
| `Angle` | `F32` in radians, clockwise |
| `Duration` | `F32` in seconds |
| a fieldless enum variant (`TypeTable::is_enum`) | `U32` of the variant index |
| another struct | `Struct` of its fields, in order |
| `[T; N]` | `Array` |
| `()` | `U32(0)` (`KgNoArgs`) |

**Sampling an effect.** `sample_effect` follows the property's chain like `sample_prop`. When the
active tween runs between two effects of the same shader and behaviour, the arguments interpolate
(`kagari_shader::lerp` at the eased progress: floats mix, integers switch to the new value);
otherwise the new effect shows from the tween's start. The result is a `frame::ShaderEffect`:
the shader, the packed arguments and the effect time.

**The effect clock.** Each effect has a slot (`EffectSlot`: the screen filter, an entity's
filter, mix, mask or local motion, the paint of an image layer, or an entity's movie layer) and a
key (`EffectKey`: the shader, the paint's mask shader, the local motion's behaviour; for a movie,
`EffectKey::of_movie` puts the video asset in `shader`); changing only the arguments
keeps the key. At time `t`, the clock's origin is the earliest start of the trailing run of
started items on the slot that all carry the current key. When that run is every started item
and the step's base has the same key, the origin is the one carried over from the previous step
(`ScreenRuntime::carried`, filled by `enter_step` from the previous runtime's `final_origins`);
if none was carried, or the run is empty, it is the step entry. The effect time is
`(t − origin) / 1000` seconds, 0 when animations are off. The `from` side of a layer
transition takes its origin just before the transition started; the mask of a `Masked`
transition runs on the seconds since the transition started.

**The movie clock** is this clock on the `LayerTarget::Movie` slot: it starts when the swap to
the movie starts, carries across steps while the same video stays on the entity
(`final_origins` pushes every entity's movie), and restarts on another video. Unlike shader time
it runs with animations off: sampling gives `VisualMovie::position_ms = t − origin` without
`effect_ms`. So `change(movie(V))` while `V` already plays keeps its position and its audio; a
restart needs a clear in one step and the movie again in a later one.

**Local motion.** `LocalMotionBehavior::map_ms` maps the clock before the shader sees it:
`Stall { after }` holds at `after`; `Periodic { after, period }` runs to `after`, then loops
`period` (a zero period holds at `after`).

**Travel.** `Entity::travel(to, motion)` reads the entity's pose as `from`, checks the motion's
easing, commits three tweens (position, scale, rotation to `to`, with the motion's duration,
easing and delay), so the logical pose is `to` at once, then schedules
`ScheduledKind::Travel { motion, from, to }` on `Target::Travel(id)` with the motion's delay.
While the latest started travel runs, the entity gets a `MotionStage::Transitional` with the
eased progress and the seconds since the travel started; afterwards the tweens have reached
`to`. A local motion adds a `MotionStage::Local` after it; the stage input is the pose the CPU
sampled (tweens and keyframed motions included).

**Assets.** `enter_step` loads the source of every shader the new and the base logical screen
use, and of the effects, paints, masked transitions and travels the step schedules
(`AssetStore::ensure_shader`; a source that is not UTF-8 is an asset error). The renderer reads
them with `AssetStore::shader_source`. It also asks the platform once per movie of the new and
the base logical screen and of the transition contents (`AssetStore::ensure_video`, cached for
the process); a movie the platform cannot read logs ``video `…`: cannot be read or decoded; not
drawn`` and adds nothing to the timeline.

## Audio model

`AudioModel` (`audio/model.rs`) turns screen and system audio into `AudioCommand`s; the platform
plays them. Every gain is linear amplitude.

| Source | Bus |
| ------ | --- |
| the game's music channel, the system music | `Music` |
| ambience channels, one-shot sounds, UI sounds | `Sound` |
| voices (`Say::voice`, `Narrative::replay_voice`) | `Voice` |

| Command | Meaning |
| ------- | ------- |
| `SetBusGain { bus, gain }` | master × bus volume (0 when either is muted), sent when it changes |
| `Play { id, path, bus, start_ms, end_ms, loop_region, gain, fade_in, delay_ms }` | start a sound under an engine id; the fade-in starts after the delay |
| `SetGain { id, gain, tween_ms }` | channel volume tween (linear in decibels; easing is ignored) |
| `Stop { id, fade_out }` | stop a sound |
| `Restart { id }` | `replay_bgm()`: restart the music channel's sound |
| `PlayMovie { id, path, looping, gain }` | start the audio track of the movie at `path` on `Music`, from its start; looping loops the whole file |
| `Pause { id }`, `Resume { id }` | freeze or continue a movie's audio |

A fade is a `Fade { ms, curve }`. `FadeCurve::gain(progress)` is the amplitude of a fade-in; a
fade-out runs the curve backwards. A platform backend must apply `gain`, not a curve of its own:

| `FadeCurve` | `gain(x)` | Crossfade |
| ----------- | --------- | --------- |
| `ConstantPower` | `sin(x·π/2)` | the squared amplitudes sum to 1 |
| `ConstantGain` | `x` | the amplitudes sum to 1 |
| `Exponential` | `10^(3(x − 1))`, 0 at `x = 0` | linear from −60 dB to 0 dB; both tracks at −30 dB halfway |

The curve comes from `AudioFade::curve`. A game built before that field existed gets its legacy
default ([Compatibility](../std/builtins.md#compatibility)), `Exponential`, which is how those
games sounded.
`stop_sounds` always fades with `Exponential`.

The game's channels follow the logical screen: a channel change on the timeline switches the
track with its `AudioFade` (overlapping or sequential). `begin_game` stops the system music with
its fade-out; `end_game` stops all game audio and restores the requested system music;
`sync_game` (after `Start` and `Restore`) makes every channel play its logical track without
fades. `stop_all` is the crash path. Every sound that starts records its asset in `heard`.

**Movies.** `sync_movies(movies, assets, now)` runs at every `tick`. A playing movie whose
`(entity, video)` left the screen is stopped (`Stop`, no fade). A new one whose `video_info` is
known is recorded in `watched` (with or without audio); if it has audio, it stops the one-shot
sounds and the voice, then sends `PlayMovie` (and `Pause` when movies are paused). A movie whose
facts are unknown is retried at the next tick. Movie ids join `GameAudio::ids`, so `stop_game`,
`stop_all` and `take_over` stop them. `pause_movies` / `resume_movies` send `Pause` / `Resume`
for every movie. Replay skips `tick`, so loading a save starts no movie and marks nothing until
the restored game ticks. `flush_played` moves new entries into the heard and watched sets
(`SystemState::mark_heard`, `mark_watched`) and invalidates `Heard(id)` / `Watched(id)`.

## Input and bindings

`InputEvent` is `Key`, `MouseButton`, `MouseMove` (design pixels; outside the view means no hover),
`Wheel` (notches, positive is up), `Pad` and `Focus`. `input::dispatch`:

- drops repeated presses and unmatched releases (`SystemState::held`);
- offers a press to the top mount's UI first; when the UI consumes it, its release is consumed too;
- fires every binding of an unconsumed press, in list order; the wheel fires `WheelUp`/`WheelDown`
  bindings;
- on the release of a `HoldSkip` input, ends hold-skip; `Focus(false)` releases everything held.

`Action::Back` and `Action::Open` work in every mode; the other actions only while the game mode is
on top. `Advance` first shows a hidden window; `ToggleSkip`/`ToggleAuto` toggle against `Normal`;
`QuickSave` and `QuickLoad` use `SaveSlot::Quick`; `OpenInGame` queues a `CallGame`. Focus
movement and activation are built in (`Enter`, `Tab`, arrows, pad D-pad and `South`) and not
bindable.

## Settings, meta and seen sets

`store/mod.rs` keeps two stores:

| Store | Contents |
| ----- | -------- |
| `settings.kisave` | every `Setting` static by static path |
| `meta.kisave` | `values` (every `Meta` static by path), `read` (read flags: per scene path, an array of `u64` step id segments), `seen_image`, `heard`, `watched` (asset paths), `auto_next` (the next autosave slot) |

Both start at the statics' init constants and are overlaid from disk at boot. A stored value
replaces the initial one only if it decodes against the current program and has the same shape
(`same_shape`: same ADT type and, for the same variant, recursively the same field shapes); else
it is dropped with a warning. Writes set a dirty flag; dirty stores are written at the end of every
`update` and on quit. Values must be storable: booleans, integers, `Decimal`, `Rat`, strings,
texts whose effect values are storable, assets, handles, tuples, arrays, vectors and ADTs of
those. `Setting::set` and `Meta::set` trap on anything else
(``a `Meta` value cannot be stored: it holds a <tag>``).

`Setting::set` invalidates `Setting(id)`; when the setting is a volume or `fullscreen` of
`System::settings`, the engine re-applies the bus gains and the window state. `Meta::write` (from
the story) is ignored while replaying, so replaying a save never writes meta twice.

Seen sets hold asset ids of this program plus the paths of stored assets the program no longer
has (`retained`), which are written back unchanged, so an update that drops an asset does not
erase its entry. An image is seen when it is on a step's logical screen; audio is heard when it
starts; a movie is watched when it starts on the screen. Read flags, seen sets and meta are never
reverted by a load or a rewind.

## Assets

`AssetStore` loads on first use and keeps everything for the process lifetime: images (the size
from the header, `image_dimensions`, and the encoded bytes; `ImageData::decode_rgba` decodes them
when the renderer uploads the texture, again after an eviction or with a new renderer, so no
decoded copy stays in memory: `decode_image` decodes JPEG XL by signature through
`jxl_oxide::integration::JxlDecoder` under `image::Limits::default()`, everything else through
`image::load_from_memory`; both to straight-alpha RGBA8, without colour management), fonts (all
loaded at boot, in asset order, into `kagari_text::Fonts`), shader sources (UTF-8 WGSL), audio
lengths (through `Platform::audio_duration_ms`, cached), movie facts (`VideoInfo` through
`Platform::video_info`, cached; `video_info`, `video_size`) and save thumbnails (with a generation
counter so the renderer can tell a replaced thumbnail). A step's images, shaders, transition
contents and rule masks are loaded at step entry, so a missing image or shader, or a file that is
not a supported image, traps there rather than mid-animation; pixel data that fails to decode at
upload is logged once and the image is not drawn (`kagari build` rejects assets a listed profile
cannot decode).

## Runtime profiles and `kagari-compat`

A runtime profile names the set of decoders a runtime provides. `kagari-compat` defines the
profiles (`RuntimeProfile`: `NativeV0` = `native_v0`, `NativeUnstable` = `native_unstable`),
content sniffing of asset bytes (`sniff`, rule order matters: the first matching rule wins, every
read is bounds-checked), and the table of which formats a profile decodes (`supports`,
`supports_kind`). Its only users are `kagari-project` (parsing `build.runtime-compatibility`) and
`kagari build` (rejecting assets a listed profile cannot decode;
[Projects and the CLI](../tooling/cli.md)). The runtime itself does not consult it.

`native_v0` is frozen ([decision](../foundations/decisions.md#runtime-profiles)): its table
(`format.rs`, `native_v0`) never gains or loses a format, and the desktop runtime keeps decoding
everything it lists. New formats and features go to `native_unstable` only. Today
`native_unstable` is exactly `native_v0` (`supports` delegates to `native_v0`); the first
addition gives it its own arm. The table below is therefore both profiles.

| Kind | Decodes | Implemented by |
| ---- | ------- | -------------- |
| Image | PNG, baseline and progressive JPEG, lossy, lossless and extended WebP, BMP, still RGB or greyscale JPEG XL | `image` with features `png`, `jpeg`, `webp`, `bmp`; `jxl-oxide` with feature `image`, no CMS (engine) |
| Audio, voice | Ogg Vorbis, Ogg FLAC, FLAC, WAV (PCM, IEEE float), MP3, mono/stereo AAC-LC (ADTS, MP4), mono/stereo ALAC (MP4) | `kira` with features `ogg`, `vorbis`, `flac`, `wav`, `pcm`, `mp3`, `aac`, `isomp4`, `alac` (desktop) |
| Font | TrueType, OpenType (CFF), collections (face 0) | `skrifa` (`kagari-text`) |
| Shader | WGSL of the six roles | `kagari-shader` (preludes, validation), `kagari-render` (pipelines) |
| Video | WebM (one VP9 or AV1 video track, at most one Opus or Vorbis track); MP4 (one H.264 `avc1`/`avc3` track, at most one AAC-LC track) | FFmpeg through `kagari-video` (desktop; [The Desktop Runtime](./desktop.md#kagari-video)), whose build in `packaging/ffmpeg/build.sh` enables the matching decoders and demuxers |

The table and the decoder features must agree: a format `supports` accepts must decode at run
time. Where a decoder refuses some files of a format, the sniffer splits the format so the build
refuses them too: `BmpUnsupported` mirrors the `image` BMP decoder (known DIB header size, one
plane, uncompressed/RLE/bitfields layouts; no embedded JPEG or PNG, no CMYK), and
`JxlUnsupported` comes from parsing the header with `jxl-oxide` itself (animation, which the
runtime would show as one frame; CMYK, which needs a CMS the build does not enable; or a header
that does not parse within the 1 MiB `kagari build` reads). For AAC and MP4 the sniffer mirrors
symphonia: an ADTS header must say profile LC, a sample rate index below 13, one or two channels
and one raw data block per frame (the ADTS reader decodes every stream as AAC-LC); in an MP4 it
reads the first sample description of the first `soun` track (the track kira's
`default_track(Audio)` picks), where `mp4a` needs an `esds` with object type 0x40, 0x66 or 0x67 and
an AudioSpecificConfig of object type 2 (LC; explicit SBR/PS is 5/29), one or two channels and
1024-sample frames, and `alac` needs a version 0 magic cookie with one or two channels (kira plays
only mono and stereo). Everything else is `AacUnsupported` or `Mp4Other`. Implicit SBR (HE-AAC
signalled only in the bitstream) is not detectable from headers; symphonia then decodes the AAC-LC
core. Symphonia applies neither the MP4 edit list nor gapless metadata, so decoded AAC keeps the
encoder priming (usually 1024 samples) and padding; the Reference says so for loop points.
Video is sniffed only for kind `Video` (other kinds sniff EBML as `Unknown`): `webm` walks the EBML
header (DocType `webm`, trailing NULs trimmed) and the Segment's top-level children up to Tracks
(a Cluster first, or the end of the 1 MiB read, rejects), and needs exactly one video track
(`V_VP9` → `WebmVp9`, `V_AV1` → `WebmAv1`), at most one audio track (`A_OPUS`, `A_VORBIS`) and no
other track; a track without TrackType or CodecID rejects. Everything else is `WebmOther`. In MP4
(`read_iso_bmff_head`), `mp4_video` needs exactly one `vide` track of entry `avc1`/`avc3` and at
most one `soun` track that `audio_entry` accepts as AAC (`Mp4Aac`); other handlers are ignored and
any unparseable `trak` rejects (`Mp4VideoOther`).

## Errors: traps and the Crashed state

There are three kinds of failure:

- **Rust panics.** Every runtime crate denies `unwrap`, `expect`, `panic!` and unchecked
  arithmetic (`#![deny(clippy::unwrap_used, clippy::panic, clippy::expect_used,
  clippy::arithmetic_side_effects)]`). Engine code must not panic on any input, including
  malformed bytecode, saves and stores.
- **Traps.** A VM panic ([The VM](./vm.md)) or a host trap. `system::crash::crash` stops the game:
  it logs the trap, drops pending navigation and story input, stops all audio, renders the trap
  message with `Trap::render(program)` and lays it out in the system font at 18 px. Later traps
  are ignored and every `Engine` call does nothing. `frame()` returns a black frame with the
  message at (32, 32); `Engine::crash()` returns the message for the runtime.
- **Expected failures.** A divergent save, an unreadable store or a missing archive are not
  traps: `nav::load` returns `Err(Divergence)`, and the others are logged and fall back (initial
  store values, an empty slot, a silent sound).

## Invariants

- The engine never reads a clock, the file system or a random source directly; only `now_ms` and
  `Platform`. Story-visible behaviour depends only on the bytecode, the trace, the seed and the
  inputs ([Saves](./saves.md#determinism)).
- Navigation and story input are applied only by `settle`, after the outermost VM entry.
- Nothing outside the fiber holds story state; the system sees the game only through
  `Narrative`, `Arm` and the `SourceKey`s.
- `values/table.rs` matches the std `.kis` declarations field for field; every std `#[builtin]`
  the compiler emits as an import has an `import_table!` entry.
- The engine's screen model and the compiler's `eval/machine/screen.rs` agree on every operation,
  default and equality rule; the consistency analysis is only sound if they do.
- `Layouter::flex_items` and `Arena::is_spliced` agree on which fragments are spliced (a fragment
  whose parent is a `Column`/`Row`, directly or through spliced fragments).
- `kagari_text::units` is the unit of both the reveal plan and the layout; a glyph's `unit` must
  index the same grapheme the reveal counts.
- While `replaying`, nothing persistent or audible happens.
- No Rust panic on any input.

## When you change this

- A new or changed std builtin: the `.kis` declaration in `core/kagari-std`, the import table
  entry, `values/table.rs` and decoders when a type changes, the fixture
  `tests/fixtures/std_types/main.kix`, the STD Reference page (en and ja), and
  [Builtins and the Host ABI](../std/builtins.md).
- A screen operation: also the compiler's `eval/machine/screen.rs` and
  [Constant Evaluation](../compiler/eval.md); the STD pages `screen.md`, `screen-anim.md`,
  `screen-audio.md`.
- Mode, navigation, play-mode or binding behaviour: the Reference
  [The Game System](https://kagari.suitsu31.club/en/reference/concepts/system/) (en and ja), the STD pages
  `system.md`, `system-nav.md`, `narrative.md`, and the system checks in the compiler when the mode
  graph changes.
- A new runtime profile or format: `kagari-compat` (`profile.rs`, `format.rs`, `sniff.rs`, tests),
  the decoder features in the workspace `Cargo.toml`, the STD appendix
  [Runtime Profiles](https://kagari.suitsu31.club/en/std/appendix/profiles/), the Reference
  [Projects](https://kagari.suitsu31.club/en/reference/tools/projects/) (en and ja).
- Engine tests live in `src/tests/` and next to each module; they compile fixtures with
  `kagari-lang` (`test_support::compile`). Run `cargo test -p kagari-engine`, then a headless smoke
  run ([The Desktop Runtime](./desktop.md#headless-mode)).
